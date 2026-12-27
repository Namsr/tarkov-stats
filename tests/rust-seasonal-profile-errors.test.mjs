import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import {
  createSeasonalPopulationFixture, SEASONAL_TEST_CYCLE,
} from "./fixtures/rust-seasonal-population-data.mjs";
import { startRustBackend, waitForCondition } from "./fixtures/rust-seasonal-http.mjs";

// Executed explicitly against the debug backend in native CI. The loopback
// origin override is unavailable in production binaries.
test("Seasonal HTTP distinguishes a missing requested cycle from real gateway failures", {
  timeout: 60_000,
  skip: process.env.PVE_SYNC_HTTP_FIXTURE !== "1" && "debug backend and controlled HTTP fixture required",
}, async (t) => {
  assert.ok(process.env.RUST_BACKEND_BIN, "supply the explicit debug binary path");
  const f = await createSeasonalPopulationFixture("rust-seasonal-errors-");
  const apps = [];
  const calls = [];
  const cycle = SEASONAL_TEST_CYCLE, previous = "archive-s0";
  const now = Date.now(), day = 86_400_000, starts = now - 20 * day;
  const cached = 6400, archiveOnly = 6401, wrong = 6402, malformed = 6403,
    badHours = 6404, upstreamFailure = 6405, badJson = 6406, missing = 6407,
    active = 6408, duringFetch = 6409, brokenStore = 6410;
  const base = JSON.parse(await readFile(new URL("./fixtures/seasonal-direct-profile.json", import.meta.url), "utf8"));
  f.seed([{ aid: cached, nickname: "Current cached" },
    { aid: archiveOnly, cycle_id: previous, nickname: "Old archive" }], now);
  f.seasonalDb.exec("PRAGMA busy_timeout=1000");
  f.seasonalDb.prepare("UPDATE season_cycles SET starts_at=? WHERE cycle_id=?").run(starts, cycle);
  f.seasonalDb.prepare("UPDATE player_profiles SET pvp_stats_parser_version=1,snapshot_count=1").run();
  // Ensure the successful path does not need a public achievement catalog.
  await writeFile(join(f.directory, "achievements-seasonal.json"), JSON.stringify(
    { version: 2, mode: "seasonal", savedAt: now, entries: [] },
  ));
  const source = createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    assert.match(url.pathname, /^\/pvp-season\/\d+\.json$/);
    const aid = Number(url.pathname.split("/").at(-1).split(".")[0]);
    calls.push(aid);
    if (aid === missing) { res.writeHead(404).end(); return; }
    if (aid === upstreamFailure) { res.writeHead(503).end(); return; }
    if (aid === badJson) { res.writeHead(200).end("{"); return; }
    const payload = structuredClone(base);
    payload.aid = aid === wrong ? aid + 500 : aid;
    const updated = aid === active ? now - day : starts - day;
    payload.updated = updated;
    for (const skill of payload.skills.Common) skill.LastAccess = Math.floor(updated / 1000);
    for (const id of Object.keys(payload.achievements)) payload.achievements[id] = Math.floor(updated / 1000);
    payload.info.nickname = "Synthetic upstream";
    if (aid === malformed) delete payload.info.nickname;
    if (aid === badHours) payload.pmcStats.eft.totalInGameTime = "not-a-number";
    if (aid === duringFetch) {
      f.seed([{ aid, nickname: "Current captured concurrently" }], now);
      f.seasonalDb.prepare("UPDATE player_profiles SET pvp_stats_parser_version=1,snapshot_count=1 WHERE aid=?").run(aid);
    }
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify(payload));
  });
  t.after(async () => {
    for (const app of apps) await app.stop();
    source.closeAllConnections();
    source.close();
    await f.cleanup(t);
  });
  await new Promise(resolve => source.listen(0, "127.0.0.1", resolve));
  async function start(extra = {}) {
    const app = await startRustBackend({
      NODE_ENV: "test", PATH: "", SEASONAL_ENABLED: "true",
      SEASONAL_CYCLE_ID: cycle, SEASONAL_STARTS_AT: new Date(starts).toISOString(),
      SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_COLLECTION_SOURCE: "operator",
      SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
      RUST_PVE_SYNC_TEST_ORIGIN: "http://127.0.0.1:" + source.address().port,
      RUST_SEASONAL_PROFILE_API_ENABLED: "true", RUST_REGULAR_PROFILE_API_ENABLED: "false",
      RUST_PVE_PROFILE_API_ENABLED: "false", RUST_ARENA_PROFILE_API_ENABLED: "false",
      ACHIEVEMENTS_CACHE_DIR: f.directory, AVERAGE_PUBLICATIONS_ENABLED: "false",
      // If the wrong (release) binary is supplied, even its production HTTP
      // client cannot reach the public origin. The test will fail locally.
      HTTP_PROXY: "http://127.0.0.1:1", HTTPS_PROXY: "http://127.0.0.1:1",
      ALL_PROXY: "http://127.0.0.1:1", NO_PROXY: "127.0.0.1,localhost",
      http_proxy: "http://127.0.0.1:1", https_proxy: "http://127.0.0.1:1",
      all_proxy: "http://127.0.0.1:1", no_proxy: "127.0.0.1,localhost",
      ...extra,
    });
    apps.push(app);
    return app;
  }
  const native = await start();
  let n = 0;
  async function request(aid, { app = native, requestedCycle = cycle, force = false } = {}) {
    const requestId = "12345678-1234-5678-9abc-" + String(++n).padStart(12, "0");
    const response = await fetch(app.base + "/api/player/profile?mode=seasonal&aid=" + aid
      + "&cycle=" + requestedCycle + (force ? "&refresh=1&wait=1" : ""), {
      headers: { "x-request-id": requestId }, signal: AbortSignal.timeout(10000),
    });
    return { status: response.status, headers: response.headers, body: await response.json(), requestId };
  }
  const analyticsPath = process.env.ADMIN_ANALYTICS_SQLITE_PATH;
  async function verifyEvent(result, code, stage = "upstream") {
    let row;
    await waitForCondition(() => {
      let db;
      try {
        db = new DatabaseSync(analyticsPath, { readOnly: true });
        row = db.prepare("SELECT status, cycle_id, failure_stage, error_code FROM request_events WHERE request_id=?")
          .get(result.requestId);
        return !!row;
      } catch { return false; }
      finally { db?.close(); }
    }, "expected correlated Seasonal HTTP diagnostic");
    assert.deepEqual({ ...row }, { status: result.status, cycle_id: cycle, failure_stage: stage, error_code: code });
  }
  const archived = await request(archiveOnly, { requestedCycle: previous, force: true });
  assert.equal(archived.status, 200);
  assert.equal(archived.body.profile.nickname, "Old archive");
  assert.deepEqual(calls, [], "archive stays read-only and local");

  const absentCurrent = await request(archiveOnly);
  assert.equal(absentCurrent.status, 404);
  assert.equal(absentCurrent.body.code, "mode_profile_unavailable");
  assert.equal(absentCurrent.body.identity.cycleId, cycle);
  assert.equal(absentCurrent.body.profile, undefined);
  assert.equal(absentCurrent.headers.get("cache-control"), "no-store");
  await verifyEvent(absentCurrent, "seasonal_outside_season");

  for (const [aid, code] of [[wrong, "seasonal_account_mismatch"], [malformed, "seasonal_invalid_payload"],
    [badHours, "seasonal_invalid_payload"], [upstreamFailure, "seasonal_upstream_http_status"], [badJson, "seasonal_invalid_json"]]) {
    const error = await request(aid);
    assert.equal(error.status, 502, JSON.stringify(error.body));
    assert.equal(error.body.profile, undefined);
    await verifyEvent(error, code);
  }
  const noUpstream = await request(missing);
  assert.equal(noUpstream.status, 404);
  assert.equal(noUpstream.body.code, "mode_profile_unavailable");
  await verifyEvent(noUpstream, "seasonal_upstream_missing");
  assert.equal(f.seasonalDb.prepare("SELECT COUNT(*) AS n FROM player_profiles WHERE cycle_id=? AND aid<>?").get(cycle, cached).n, 0,
    "no invalid, missing, wrong-account or archived document became a current snapshot");

  const saved = await request(cached, { force: true });
  assert.equal(saved.status, 200);
  assert.equal(saved.body.profile.nickname, "Current cached");
  assert.equal(saved.body.profile.cycleId, cycle);
  assert.equal(saved.body.refreshFailed, true);
  await verifyEvent(saved, "seasonal_outside_season");
  const concurrent = await request(duringFetch);
  assert.equal(concurrent.status, 200);
  assert.equal(concurrent.body.profile.nickname, "Current captured concurrently");
  await verifyEvent(concurrent, "seasonal_outside_season");

  const good = await request(active);
  assert.equal(good.status, 200, JSON.stringify(good.body));
  assert.equal(good.body.profile.cycleId, cycle);
  assert.equal(good.body.profile.nickname, "Synthetic upstream");

  // A database read failure is not proof of absence. Use a disposable invalid
  // SQLite file and a valid older document: the endpoint must not return 404.
  const unreadable = join(f.directory, "unreadable-progression.db");
  await writeFile(unreadable, "not a SQLite database");
  const unavailable = await start({ PROGRESSION_SQLITE_PATH: unreadable });
  const uncertain = await request(brokenStore, { app: unavailable });
  assert.equal(uncertain.status, 503, JSON.stringify(uncertain.body));
  await verifyEvent(uncertain, "seasonal_storage_read", "storage");
});

