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
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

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
  const off = await start({ RUST_REGULAR_PROFILE_API_ENABLED: "false" });
  assert.equal((await fetch(off.base + route + "?aid=2100")).status, 404);
  assert.equal((await request(native, "x")).status, 400);
  assert.equal((await request(native, 2100, "&cycle=x")).status, 400);
  assert.equal((await request(native, 2100, "&mode=arena")).status, 503);
  assert.equal((await request(native, 2100, "&mode=pve")).status, 503);
  const deadWorker = await start({ RUST_COHORT_BIN: join(f.directory, "missing-worker") });
  assert.equal((await request(deadWorker, 2100)).status, 503);

  const actual = await request(native, 2100);
  assert.equal(actual.status, 200, native.logs());
  assert.equal(actual.headers.get("cache-control"), "public, max-age=60, stale-while-revalidate=300");
  assert.match(actual.headers.get("server-timing"), /total;dur=\d+/);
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
      res.end(JSON.stringify(raw));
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
      assert.equal((await request(pilot, 9910)).status, 404);
      assert.equal((await request(pilot, coldAid, "&refresh=1&wait=1")).data.stats.nickname, name);
      status = "wrong-id";
      assert.equal((await request(pilot, 9911)).status, 502);
      assert.equal(progress.prepare("SELECT 1 FROM progression_snapshots WHERE aid=9911").get(), undefined);
      status = "bad";
      assert.equal((await request(pilot, 9912)).status, 502);
      assert.equal((await request(pilot, coldAid, "&refresh=1&wait=1")).data.stats.nickname, name);
    } finally { source.closeAllConnections(); source.close(); }
  });
});
