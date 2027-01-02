import assert from "node:assert/strict";
import { existsSync, mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { createCohortFixture, rustCohortBinary, seedRouteOwners } from "./fixtures/rust-cohort-data.mjs";
import { sendProfile, startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";
import { isUncachedRegularProfile } from "../lib/client-profile-request.ts";

registerHooks({ resolve(specifier, context, nextResolve) {
  if (specifier === "next/server") return { shortCircuit: true,
    url: pathToFileURL(resolve("tests/fixtures/favorite-stats-next-shim.mjs")).href };
  return nextResolve(specifier, context);
} });

const route = "/api/player/profile";
async function request(app, aid, query = "", options = {}) {
  const response = await fetch(app.base + route + "?aid=" + aid + query,
    { signal: AbortSignal.timeout(6000), ...options });
  return { status: response.status, headers: response.headers, data: await response.json() };
}

async function until(check, label) {
  const stop = Date.now() + 4500;
  while (Date.now() < stop) {
    if (check()) return;
    await sleep(20);
  }
  assert.fail(label);
}

const sample = (aid, updated, nickname) => ({
  aid, updated,
  info: { nickname, side: "Usec", experience: 30400 },
  skills: { Common: [] },
  achievements: { zed: 1710000000, alpha: 0 },
  pmcStats: { eft: { totalInGameTime: 540000, overAllCounters: { Items: [
    { Key: ["Sessions", "Pmc"], Value: 500 }, { Key: ["Deaths"], Value: 100 },
    { Key: ["KilledPmc"], Value: 80 }, { Key: ["Kills"], Value: 120 },
    { Key: ["ExitStatus", "Survived", "Pmc"], Value: 350 },
  ] } } },
  scavStats: { eft: { overAllCounters: { Items: [] } } },
});

test("native full Regular profile HTTP preserves saved contract, capture and standalone rollout", { timeout: 45000 }, async (t) => {
  const f = await createCohortFixture("rust-regular-profile-http-");
  await seedRouteOwners(2100, 1, "regular");
  process.env.ACHIEVEMENTS_CACHE_DIR = f.directory;
  process.env.STORED_PVP_PROFILE_BACKEND = "typescript";

  const progress = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  progress.exec("PRAGMA busy_timeout=1000");
  const recent = Date.now();
  progress.prepare(`UPDATE progression_snapshots SET captured_at=?1,stats_json=json_set(stats_json,'$.pvpStatsParserVersion',2)
    WHERE aid=2100 AND mode='regular'`).run(recent);
  const version = progress.prepare("SELECT upstream_updated_at FROM progression_snapshots WHERE aid=2100").get().upstream_updated_at;
  const { getModerationStore } = await import("../lib/admin/moderation-db.ts");
  const moderation = await getModerationStore();
  moderation.saveRisk({ aid: 2100, mode: "regular", cycleId: "persistent", score: 12, tier: "low",
    evaluatedAt: recent, profileUpdatedAt: version, scoreVersion: 4, profileParserVersion: 2,
    sampleN: 48, confidence: 1, availability: "available", factors: [{ key: "pmc_kd_ratio", value: 0, points: 2, z: 1 }] });
  const seed = { id: "zed", name: "Zed", nameEn: "Zed", nameRu: "Зед", rarity: "common", side: "pmc",
    playersCompletedPercent: 0, adjustedPlayersCompletedPercent: 0, descriptionEn: null, descriptionRu: null, imageUrl: null };
  writeFileSync(join(f.directory, "achievements-regular.json"),
    JSON.stringify({ version: 2, mode: "regular", savedAt: recent, entries: [seed] }));

  let restricted = "";
  if (process.platform !== "win32") {
    const nice = ["/usr/bin/nice", "/bin/nice"].find(existsSync);
    assert.ok(nice);
    restricted = join(f.directory, "only-nice");
    mkdirSync(restricted);
    symlinkSync(nice, join(restricted, "nice"));
  }
  const opts = { RUST_COHORT_BIN: rustCohortBinary(), PATH: restricted,
    RUST_REGULAR_PROFILE_API_ENABLED: "true", RUST_ARENA_PROFILE_API_ENABLED: "false",
    AVERAGE_PUBLICATIONS_ENABLED: "false" };
  const servers = [];
  async function start(extra = {}) {
    const native = await startRustBackend({ ...opts, ...extra });
    servers.push(native);
    return native;
  }
  t.after(async () => {
    for (const app of servers) await app.stop();
    progress.close();
    f.db.close();
    try { rmSync(f.directory, { recursive: true, force: true }); } catch { /* Windows TS handles */ }
  });
  const native = await start();
  // Read the same seeded risk before other requests can enqueue analytics
  // writes in the shared admin database. A missing risk schedules a refresh.
  assert.equal(moderation.riskFor({ aid: 2100, mode: "regular", cycleId: "persistent" }).score, 12);
  const actual = await request(native, 2100);
  assert.equal(actual.status, 200, native.logs());
  assert.equal(actual.headers.get("cache-control"), "public, max-age=60, stale-while-revalidate=300");
  assert.match(actual.headers.get("server-timing"), /total;dur=\d+/);
  for (const phase of ["storeread", "storequeue", "storeworker", "risk", "enrichment"]) {
    assert.match(actual.headers.get("server-timing"), new RegExp(`${phase};dur=\\d+`));
  }
  const { GET } = await import("../app/api/player/profile/route.ts");
  const { NextRequest } = await import("next/server");
  const fetchLoopback = globalThis.fetch;
  t.mock.method(globalThis, "fetch", (input, init) => {
    const target = new URL(input instanceof Request ? input.url : input);
    assert.equal(target.hostname, "127.0.0.1", "fixture must not call external sources");
    return fetchLoopback(input, init);
  });
  const legacy = await startTsGetAdapter(GET, NextRequest);
  servers.push(legacy);
  const expected = await request(legacy, 2100);
  assert.equal(expected.status, 200, legacy.logs ? legacy.logs() : JSON.stringify(expected));
  assert.deepEqual(actual.data, expected.data);
  assert.equal(actual.data.risk.score, 12);
  assert.equal(actual.data.capture.status, "stored");

  const off = await start({ RUST_REGULAR_PROFILE_API_ENABLED: "false" });
  assert.equal((await fetch(off.base + route + "?aid=2100")).status, 404);
  assert.equal((await request(native, "x")).status, 400);
  assert.equal((await request(native, 2100, "&cycle=x")).status, 400);
  assert.equal((await request(native, 2100, "&mode=arena")).status, 503);
  assert.equal((await request(native, 2100, "&mode=pve")).status, 503);
  await off.stop();
  const deadWorker = await start({ RUST_COHORT_BIN: join(f.directory, "missing-worker") });
  assert.equal((await request(deadWorker, 2100)).status, 503);
  const events = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH, { readOnly: true });
  try {
    // The analytics writer can still be committing when the HTTP response arrives.
    events.exec("PRAGMA busy_timeout=1000");
    await until(() => events.prepare(`SELECT 1 FROM request_events WHERE operation='player_profile'
      AND mode='regular' AND aid=2100 AND status=200 AND source='stored'
      AND store_read_ms>=0 AND queue_ms>=0 AND worker_ms>=0 AND risk_ms>=0
      AND profile_ms IS NULL AND metadata_ms IS NULL AND baseline_ms IS NULL AND mastery_ms IS NULL`).get(), "stored profile timings survive analytics persistence");
    await until(() => events.prepare(`SELECT 1 FROM request_events WHERE operation='player_profile'
      AND mode='regular' AND aid=2100 AND status=503 AND error_code='regular_snapshot_unavailable'`).get(),
      "failed stored profile reads retain the failure code");
  } finally { events.close(); }
  await deadWorker.stop();

  await t.test("large valid stored worker response preserves the profile", async () => {
    const stored = progress.prepare("SELECT stats_json FROM progression_snapshots WHERE aid=2100 AND mode='regular'").get().stats_json;
    const save = progress.prepare("UPDATE progression_snapshots SET stats_json=? WHERE aid=2100 AND mode='regular'");
    const { decodeStorageJson } = await import("../lib/storage-json.ts");
    const padding = "x".repeat(1_100_000);
    save.run(JSON.stringify({ ...decodeStorageJson(stored), auditPadding: padding }));
    try {
      const app = await start();
      const reply = await request(app, 2100);
      assert.equal(reply.status, 200, app.logs());
      assert.equal(reply.data.capture.status, "stored");
      assert.equal(reply.data.stats.auditPadding?.length, padding.length);
    } finally { save.run(stored); }
  });

  await t.test("stored profile with empty collections does not fetch a cold achievements catalogue", async (st) => {
    // The cohort fixture already contains a second account (2101).
    progress.prepare(`UPDATE progression_snapshots SET captured_at=?,achievements='["first_raid"]',
      stats_json=json_set(stats_json,'$.pvpStatsParserVersion',2) WHERE aid=2101 AND mode='regular'`).run(recent);
    const coldDir = join(f.directory, "empty-catalogue");
    mkdirSync(coldDir);
    const calls = [];
    // Count CONNECT attempts without contacting the external catalogue.
    const proxy = createServer();
    proxy.on("connect", (req, socket) => {
      calls.push(req.url);
      socket.end("HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\n\r\n");
    });
    await new Promise(resolve => proxy.listen(0, "127.0.0.1", resolve));
    st.after(() => proxy.close());
    const address = "http://127.0.0.1:" + proxy.address().port;
    const app = await start({ ACHIEVEMENTS_CACHE_DIR: coldDir, HTTPS_PROXY: address, https_proxy: address,
      NO_PROXY: "127.0.0.1,localhost", no_proxy: "127.0.0.1,localhost" });
    const empty = await request(app, 2100);
    assert.equal(empty.status, 200);
    assert.deepEqual(empty.data, actual.data);
    assert.deepEqual(empty.data.viewModel.achievements.items, []);
    assert.deepEqual(empty.data.viewModel.skills.achievements, []);
    assert.deepEqual(empty.data.viewModel.mastering.items, []);
    assert.ok(!calls.includes("json.tarkov.dev:443"));

    // Mastery-only also needs no achievement catalogue (or baseline).
    writeFileSync(join(coldDir, "weapon-mastery.json"), JSON.stringify({
      version: 1, savedAt: recent, entries: [{ id: "training-synthetic", weapons: ["weapon-id"], level2: 10, level3: 50 }],
    }));
    const stored = progress.prepare("SELECT stats_json FROM progression_snapshots WHERE aid=2100 AND mode='regular'").get().stats_json;
    const update = progress.prepare("UPDATE progression_snapshots SET stats_json=? WHERE aid=2100 AND mode='regular'");
    const { decodeStorageJson } = await import("../lib/storage-json.ts");
    update.run(JSON.stringify({ ...decodeStorageJson(stored), weaponMastery: [{ id: "training-synthetic", progress: 20 }] }));
    try {
      const masteryOnly = await request(app, 2100);
      assert.equal(masteryOnly.status, 200);
      assert.deepEqual(masteryOnly.data.viewModel.achievements.items, []);
      assert.deepEqual(masteryOnly.data.viewModel.skills.achievements, []);
      assert.deepEqual(masteryOnly.data.viewModel.mastering.items,
        [{ id: "training-synthetic", progress: 20, weapon: "training-synthetic", level: 2 }]);
      assert.ok(!calls.includes("json.tarkov.dev:443"));
      assert.match(masteryOnly.headers.get("server-timing"), /mastery;dur=\d+/);
      assert.doesNotMatch(masteryOnly.headers.get("server-timing"), /(?:baseline|metadata);dur=/);
      const eventDb = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH, { readOnly: true });
      try {
        eventDb.exec("PRAGMA busy_timeout=1000");
        await until(() => eventDb.prepare(`SELECT 1 FROM request_events WHERE operation='player_profile'
          AND mode='regular' AND aid=2100 AND status=200 AND source='stored'
          AND mastery_ms>=0 AND metadata_ms IS NULL AND baseline_ms IS NULL`).get(), "mastery-only telemetry records only actual work");
      } finally { eventDb.close(); }
    } finally { update.run(stored); }

    const nonempty = await request(app, 2101);
    assert.equal(nonempty.status, 200);
    assert.equal(nonempty.data.viewModel.achievements.items[0].id, "first_raid");
    assert.ok(calls.includes("json.tarkov.dev:443"));
    assert.match(nonempty.headers.get("server-timing"), /baseline;dur=\d+/);
    assert.match(nonempty.headers.get("server-timing"), /metadata;dur=\d+/);
  });

  await t.test("cold profile and comparison share only concurrent canonical Regular reads", async (st) => {
    const calls = [];
    const releaseSlow = Promise.withResolvers();
    const releaseForced = Promise.withResolvers();
    const origin = createServer(async (req, res) => {
      const url = new URL(req.url, "http://127.0.0.1");
      calls.push(req.url);
      const aid = Number(url.pathname.split("/").at(-1).split(".")[0]);
      if (url.search) await releaseForced.promise;
      if (aid === 9203) await releaseSlow.promise;
      await sleep(250);
      if (aid === 9204) return res.writeHead(503).end();
      // No version means no capture: a later request must go back to the origin.
      res.end(JSON.stringify(sample(aid, 0, url.search ? "forced" : url.pathname)));
    });
    await new Promise(resolve => origin.listen(0, "127.0.0.1", resolve));
    st.after(() => {
      releaseSlow.resolve();
      releaseForced.resolve();
      origin.closeAllConnections();
      origin.close();
    });
    const base = "http://127.0.0.1:" + origin.address().port;
    const debug = resolve("rust/backend/target/debug", process.platform === "win32" ? "tarkov-backend.exe" : "tarkov-backend");
    const app = await startRustBackend({ ...opts, NODE_ENV: "test", RUST_PVE_SYNC_TEST_ORIGIN: base,
      RUST_TEST_COHORT_PUBLIC_PROFILE_BASE: base, RUST_PERSISTENT_COHORT_API_ENABLED: "true",
      RUST_PVE_PROFILE_API_ENABLED: "true" }, debug);
    servers.push(app);
    const cohort = async aid => {
      const response = await fetch(app.base + "/api/average/cohort?aid=" + aid, { signal: AbortSignal.timeout(6000) });
      return { status: response.status, data: await response.json() };
    };
    const [regular, comparison, pve, other] = await Promise.all([
      request(app, 9200), cohort(9200), request(app, 9200, "&mode=pve"), cohort(9201),
    ]);
    for (const result of [regular, comparison, pve, other]) assert.equal(result.status, 200, app.logs());
    assert.equal(regular.data.stats.nickname, "/profile/9200.json");
    assert.equal(pve.data.stats.nickname, "/pve/9200.json");
    assert.equal(comparison.data.identity.aid, 9200);
    assert.equal(other.data.identity.aid, 9201);
    assert.deepEqual([...calls].sort(), ["/profile/9200.json", "/profile/9201.json", "/pve/9200.json"]);
    assert.equal((await request(app, 9200)).status, 200);
    assert.equal(calls.filter(path => path === "/profile/9200.json").length, 2);

    const forced = request(app, 9202, "&refresh=1&wait=1");
    await until(() => calls.some(path => /^\/profile\/9202\.json\?v=\d+$/.test(path)), "forced fetch started");
    assert.equal((await cohort(9202)).status, 200, "canonical read must not wait for force");
    releaseForced.resolve();
    assert.equal((await forced).data.stats.nickname, "forced");

    const slowComparison = cohort(9203);
    await until(() => calls.includes("/profile/9203.json"), "comparison started first");
    const slowProfile = request(app, 9203);
    assert.equal((await slowComparison).status, 503, "debug cohort retains its shorter deadline");
    releaseSlow.resolve();
    assert.equal((await slowProfile).status, 200, "the profile still owns the pending request");
    assert.equal(calls.filter(path => path === "/profile/9203.json").length, 1);

    const failed = await Promise.all([request(app, 9204), cohort(9204)]);
    assert.deepEqual(failed.map(result => result.status), [502, 503]);
    assert.equal(calls.filter(path => path === "/profile/9204.json").length, 1);
    assert.equal((await request(app, 9204)).status, 502);
    assert.equal(calls.filter(path => path === "/profile/9204.json").length, 2);
  });

  await t.test("cold source, refresh timing, invalid identity and fallback to saved result", {
    skip: process.env.PVE_SYNC_HTTP_FIXTURE !== "1" && "debug backend and controlled HTTP fixture required",
  }, async () => {
    const calls = [];
    let status = "good";
    let name = "Cold player";
    let updated = recent;
    let pending = null;
    let paused = null;
    const source = createServer(async (req, res) => {
      const url = new URL(req.url, "http://127.0.0.1");
      calls.push({ path: url.pathname, search: url.search, auth: req.headers.authorization, cookie: req.headers.cookie });
      if (pending) await pending;
      await sleep(35);
      if (status === "missing") return res.writeHead(404).end();
      if (status === "bad") return res.writeHead(503).end();
      const id = Number(url.pathname.split("/").at(-1).split(".")[0]);
      const raw = sample(status === "wrong-id" ? id + 1 : id, updated, name);
      res.setHeader("Content-Type", "application/json");
      sendProfile(req, res, raw);
    });
    try {
      await new Promise(resolve => source.listen(0, "127.0.0.1", resolve));
      const pilot = await start({ NODE_ENV: "test", RUST_PVE_SYNC_TEST_ORIGIN: "http://127.0.0.1:" + source.address().port });
      const coldAid = 9900;
      const cold = await Promise.all(Array.from({ length: 6 }, () => request(pilot, coldAid, "", {
        headers: { authorization: "Bearer not-forwarded", cookie: "test=not-forwarded" },
      })));
      for (const reply of cold) {
        assert.equal(reply.status, 200, JSON.stringify(reply.data) + pilot.logs());
        assert.equal(reply.data.stats.nickname, name);
        assert.deepEqual(reply.data.profile, sample(coldAid, updated, name));
        assert.deepEqual(reply.data.viewModel.achievements.items.map(item => item.id), ["zed", "alpha"]);
        assert.equal(reply.data.viewModel.achievements.items[0].name, "Zed");
        assert.deepEqual(reply.data.achievementIds, ["zed", "alpha"]);
      }
      assert.equal(calls.length, 1);
      assert.deepEqual(calls[0], { path: "/profile/9900.json", search: "", auth: undefined, cookie: undefined });
      const versioned = (v) => !!progress.prepare("SELECT 1 FROM progression_snapshots WHERE aid=9900 AND upstream_updated_at=?").get(v);
      await until(() => versioned(updated), "cold capture published natively");
      const admin = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH, { readOnly: true });
      try {
        admin.exec("PRAGMA busy_timeout=1000");
        await until(() => admin.prepare("SELECT 1 FROM risk_evaluations WHERE aid=9900 AND profile_updated_at=?").get(updated),
          "native Regular risk published for saved capture");
      } finally { admin.close(); }

      const old = name;
      name = "Background revision"; updated += 3000;
      pending = new Promise(resolve => { paused = resolve; });
      const detached = await request(pilot, coldAid, "&refresh=1");
      assert.equal(detached.status, 200);
      assert.equal(detached.headers.get("cache-control"), "no-store");
      assert.equal(detached.data.stats.nickname, old);
      await until(() => calls.length >= 2, "background refresh requested upstream");
      paused(); pending = null;
      await until(() => versioned(updated), "background capture published");
      assert.equal((await request(pilot, coldAid)).data.stats.nickname, name);

      name = "Synchronous revision"; updated += 3000;
      pending = new Promise(resolve => { paused = resolve; });
      let returned = false;
      const wait = request(pilot, coldAid, "&refresh=1&wait=1").then(result => { returned = true; return result; });
      await until(() => calls.length >= 3, "waiting refresh contacted upstream");
      assert.equal(returned, false);
      paused(); pending = null;
      assert.equal((await wait).data.stats.nickname, name);
      await until(() => versioned(updated), "waiting capture published");
      assert.match(calls[1].search, /^\?v=\d+$/);
      assert.match(calls[2].search, /^\?v=\d+$/);
      assert.notEqual(calls[1].search, calls[2].search);

      status = "missing";
      const missing = await request(pilot, 9910);
      assert.equal(missing.status, 404);
      assert.deepEqual(missing.data.identity, { aid: 9910, mode: "regular", cycleId: "persistent" });
      assert.equal(missing.data.code, undefined, "the native wire contract identifies this 404 without a mode error code");
      assert.equal(isUncachedRegularProfile(missing.status, missing.data.identity, 9910, "regular"), true);
      assert.equal(isUncachedRegularProfile(missing.status, missing.data.identity, 9911, "regular"), false);
      assert.equal(missing.headers.get("cache-control"), "no-store");
      const missingFallback = await request(pilot, coldAid, "&refresh=1&wait=1");
      assert.equal(missingFallback.data.stats.nickname, name);
      assert.equal(missingFallback.data.capture.status, "refresh_failed");
      assert.equal(missingFallback.headers.get("cache-control"), "no-store");
      status = "wrong-id";
      assert.equal((await request(pilot, 9911)).status, 502);
      assert.equal(progress.prepare("SELECT 1 FROM progression_snapshots WHERE aid=9911").get(), undefined);
      status = "bad";
      const failed = await request(pilot, 9912);
      assert.equal(failed.status, 502);
      assert.equal(isUncachedRegularProfile(failed.status, failed.data.identity, 9912, "regular"), false);
      const errorFallback = await request(pilot, coldAid, "&refresh=1&wait=1");
      assert.equal(errorFallback.data.stats.nickname, name);
      assert.equal(errorFallback.data.capture.status, "refresh_failed");
      assert.equal(errorFallback.headers.get("cache-control"), "no-store");
      status = "good";
      const recovered = await request(pilot, 9910, "&refresh=1&wait=1");
      assert.equal(recovered.status, 200);
      assert.equal(recovered.data.stats.nickname, name);
      assert.equal(isUncachedRegularProfile(recovered.status, recovered.data.identity, 9910, "regular"), false);
    } finally { source.closeAllConnections(); source.close(); }
  });
});
