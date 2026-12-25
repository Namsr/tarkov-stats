import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary, startRustBackend } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const day = 86_400_000;
const sixHours = 6 * 60 * 60_000;
const active = [["regular", "persistent"], ["pve", "persistent"], ["seasonal", "live-season"]];
const archived = ["seasonal", "closed-season"];
const changedRates = {
  pmc_kills_per_day: [5, 12], non_pmc_kills_per_day: [15, 8],
  pmc_kills_per_raid: [0.5, 1.2], non_pmc_kills_per_raid: [1.5, 0.8],
};
const latestValue = points => points.at(-1)?.value;
const scopeQuery = ([mode, cycle], aid = 1) => new URLSearchParams({ mode, cycle, aid: String(aid) });
const statuses = result => result.scopes.map(item => [item.mode, item.cycleId, item.status]);
const expectedStatuses = (scopes, status) => scopes.map(scope => [...scope, status]);

test("progression recipe rollout fences old references and republishes only active scopes", { timeout: 90_000 }, async t => {
  const directory = mkdtempSync(join(tmpdir(), "progression-recipe-rollout-"));
  const file = join(directory, "progression.db");
  const current = rustBackendBinary();
  // Optional exact old executable, built from the known pre-recipe revision.
  // Normal CI exercises the same fence using a markerless payload fixture.
  const previous = process.env.RUST_PROGRESSION_V1_BIN;
  const previousWorker = process.env.RUST_PROGRESSION_V1_WORKER || rustCohortBinary();
  const env = {
    PATH: "", NODE_ENV: "test", PROGRESSION_SQLITE_PATH: file,
    SQLITE_PATH: join(directory, "players.db"), ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "analytics.db"),
    AVERAGE_PUBLICATION_SQLITE_PATH: join(directory, "averages.db"),
    AVERAGE_PUBLICATIONS_ENABLED: "false", RUST_COHORT_BIN: rustCohortBinary(),
    RUST_PROGRESSION_TIMELINE_ENABLED: "true",
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "live-season",
    SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
    SEASONAL_COLLECTION_SOURCE: "operator", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
  };
  Object.assign(process.env, { ...env, PATH: process.env.PATH });
  const { initializeSeasonalSchema, upsertSqliteSeasonCycle } = await import("../lib/seasonal/storage.ts");
  const { materializePersistentProgression } = await import("../lib/regular-progression.ts");
  const { resetDynamicAverageCacheForTests } = await import("../lib/average-dynamic-cache.ts");
  const { GET } = await import("../app/api/progression/timeline/route.ts");
  const { NextRequest } = await import("next/server");
  const db = new DatabaseSync(file);
  const servers = [];
  t.after(async () => {
    for (const app of servers) await app.stop();
    resetDynamicAverageCacheForTests();
    db.close();
    removeClosedFixture(t, directory);
  });

  initializeSeasonalSchema(db);
  const startsAt = Date.parse("2020-01-01T00:00:00Z");
  const snapshotAt = Date.parse("2026-02-01T00:00:00Z");
  for (const [cycleId, enabled] of [["live-season", true], ["closed-season", false]]) {
    upsertSqliteSeasonCycle(db, {
      cycleId, enabled, startsAt, endsAt: enabled ? null : snapshotAt + 5 * day, upstreamContract: "direct_profile",
    });
  }
  db.prepare("INSERT INTO seasonal_player_index VALUES (?,?,?,?,?)")
    .run(archived[1], 1, "ArchivedName", "archivedname", snapshotAt);
  // Some archived Seasons have a distinct, immutable observations table.
  db.exec(`CREATE TABLE seasonal_profile_observations(cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,
    observed_at INTEGER,nickname TEXT,personal_perk_ids TEXT,PRIMARY KEY(cycle_id,aid,profile_updated_at))`);
  db.prepare("INSERT INTO seasonal_profile_observations VALUES (?,?,?,?,?,?)")
    .run(archived[1], 1, snapshotAt, snapshotAt + 1, "ArchivedName", '["perk"]');
  const insertProfile = db.prepare(`INSERT INTO player_profiles
    (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
     experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at)
    VALUES (?,?,?,?,?,?,100,4000,40,4,20,20,80,20,?,?)`);
  const insertSnapshot = db.prepare(`INSERT INTO progression_snapshots
    (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,nickname,
     experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,
     longest_win_streak,prestige,level,stats_json)
    VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,2,0,20,?)`);
  const insertInterval = db.prepare(`INSERT INTO progression_intervals
    (mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,
     experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence)
    VALUES (?,?,?,?,?,?,?,1,'valid',1000,10,1,5,5,20,5,1)`);
  for (const [mode, cycle] of [...active, archived]) {
    db.exec("BEGIN");
    for (let aid = 1; aid <= 105; aid++) {
      const nickname = "Synthetic_" + aid;
      insertProfile.run(mode, cycle, aid, nickname, snapshotAt + 4 * day, snapshotAt + 4 * day,
        snapshotAt + day, snapshotAt + 4 * day);
      let before;
      for (let version = 1; version <= 4; version++) {
        const at = snapshotAt + version * day;
        const date = new Date(at).toISOString().slice(0, 10);
        const stats = { nickname, hoursPlayed: 100, experience: version * 1000, pmcRaids: version * 10,
          scavRaids: version, pmcSurvived: version * 5, pmcDeaths: version * 5, pmcKills: version * 20,
          killedPmc: version * 5, pmcKilledPmc: version * 12, pmcKdRatio: 2.4,
          pvpStatsVersion: 1, pvpStatsKnown: true, pvpStatsParserVersion: 2, level: 20,
          prestige: 0, longestWinStreak: 2 };
        const id = Number(insertSnapshot.run(mode, cycle, aid, at, at, at,
          date, nickname, stats.experience, stats.pmcRaids, stats.scavRaids, stats.pmcSurvived,
          stats.pmcDeaths, stats.pmcKills, stats.killedPmc, JSON.stringify(stats)).lastInsertRowid);
        if (mode === "seasonal" && before) insertInterval.run(mode, cycle, aid, before, id, at, date);
        before = id;
      }
    }
    db.exec("COMMIT");
    if (mode !== "seasonal") materializePersistentProgression(db, mode, undefined, { refreshAggregates: false });
  }
  function cli(binary, args, over = {}) {
    return JSON.parse(execFileSync(binary, args, { timeout: 40_000, encoding: "utf8", env: { ...env, ...over } }));
  }
  const due = (binary = current, over) => cli(binary, ["materialize-progression-due", file], over);
  function publication(scope) {
    const row = db.prepare(`SELECT c.generation,c.generated_at,g.payload
      FROM progression_population_current c JOIN progression_population_generations g USING(mode,cycle_id,generation)
      WHERE c.mode=? AND c.cycle_id=?`).get(...scope);
    return { generation: row.generation, generatedAt: row.generated_at, payload: JSON.parse(row.payload) };
  }
  const expire = scope => db.prepare("UPDATE progression_population_current SET generated_at=? WHERE mode=? AND cycle_id=?")
    .run(Date.now() - sixHours - day, ...scope);
  function archiveRows() {
    // All tables with an archived scope, including the checkpoint, payload,
    // aggregates, history, revisions, and potential chunks (WAL bytes may
    // change legitimately for unrelated active scopes).
    const result = {};
    for (const { name } of db.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").all()) {
      const identifier = '"' + name.replaceAll('"', '""') + '"';
      const columns = db.prepare(`PRAGMA table_info(${identifier})`).all().map(row => row.name);
      if (columns.includes("cycle_id")) {
        const modeScoped = columns.includes("mode");
        result[name] = db.prepare(`SELECT * FROM ${identifier} WHERE ${modeScoped ? "mode=? AND " : ""}cycle_id=?`)
          .all(...(modeScoped ? archived : [archived[1]])).map(row => JSON.stringify(row)).sort();
      }
    }
    return result;
  }
  const oldPublisher = previous || current;
  assert.deepEqual(statuses(due(oldPublisher)), expectedStatuses(active, "published"));
  cli(oldPublisher, ["materialize-progression-population", file, ...archived, String(Date.now())]);
  if (!previous) {
    // This is a markerless storage compatibility fixture, not an actual old
    // executable. The optional old-binary run below proves the formula mismatch.
    db.exec("UPDATE progression_population_generations SET payload=json_remove(payload,'$.intervalMetricVersion')");
    t.diagnostic("No RUST_PROGRESSION_V1_BIN: using markerless stored recipe fixture for the forward fence");
  }
  expire(archived);
  const archiveBefore = archiveRows();
  assert.ok(archiveBefore.progression_population_generations.length > 0);
  assert.equal(archiveBefore.seasonal_player_index.length, 1);
  assert.equal(archiveBefore.seasonal_profile_observations.length, 1);
  const old = active.map(publication);
  for (const pub of old) {
    assert.equal(pub.payload.intervalMetricVersion, undefined);
    assert.ok(Date.now() - pub.generatedAt < sixHours, "old active recipe is recent, not naturally due");
    for (const [key, values] of Object.entries(changedRates)) {
      assert.ok(pub.payload.metrics[key].overall.length > 0);
      if (previous) assert.equal(latestValue(pub.payload.metrics[key].overall), values[0]);
    }
  }
  if (previous) assert.deepEqual(statuses(due(previous)), expectedStatuses(active, "skipped"));

  async function web(binary = current, worker = rustCohortBinary()) {
    const app = await startRustBackend({ ...env, RUST_COHORT_BIN: worker }, binary);
    servers.push(app);
    return app;
  }
  async function get(app, scope, view = "") {
    const query = scopeQuery(scope);
    if (view) query.set("view", view);
    const response = await fetch(app.base + "/api/progression/timeline?" + query, {
      headers: { "accept-encoding": "identity" }, signal: AbortSignal.timeout(6000),
    });
    const body = await response.text();
    assert.ok(body, `missing timeline response ${scope.join("/")} ${response.status}: ${app.logs()}`);
    return { status: response.status, stale: response.headers.get("x-statistics-stale"), body: JSON.parse(body) };
  }
  async function readBoth(app, scope, view = "", generation = undefined) {
    // Following promotion a cache may return the previous complete response
    // with an explicit stale header. A rollout gate must wait for the fresh
    // generation instead of treating its first 200 as proof of publication.
    const deadline = Date.now() + 8_000;
    const query = scopeQuery(scope);
    if (view) query.set("view", view);
    let native, reference;
    do {
      native = await get(app, scope, view);
      const response = await GET(new NextRequest("http://127.0.0.1/api/progression/timeline?" + query));
      reference = { status: response.status, stale: response.headers.get("x-statistics-stale"), body: await response.json() };
      const acceptable = result => result.status !== 200 || (result.stale === "0" &&
        (generation === undefined || result.body.comparison?.generation === generation));
      if (acceptable(native) && acceptable(reference)) break;
      await delay(20);
    } while (Date.now() < deadline);
    assert.equal(native.status, reference.status, scope.join("/"));
    if (native.status === 200) {
      assert.equal(native.stale, "0", "native fresh rollout response");
      assert.equal(reference.stale, "0", "TS fresh rollout response");
      if (generation !== undefined) assert.equal(native.body.comparison.generation, generation);
    }
    assert.deepEqual(native.body, reference.body, scope.join("/"));
    return native;
  }
  function assertWarming(body) {
    assert.deepEqual(body.comparison, { status: "warming", generation: null, generatedAt: null });
    assert.equal(body.risk.progression, null);
    assert.equal(body.longTerm.pmcKillsPerDay, 12);
    for (const [key, values] of Object.entries(changedRates)) {
      assert.equal(latestValue(body.metrics[key].player), values[1], key);
      assert.deepEqual(body.metrics[key].overall, [], key);
      assert.deepEqual(body.metrics[key].nearby, [], key);
    }
    for (const key of ["xp", "pvp_kd", "xp_per_day", "pmc_raids_per_day"]) {
      assert.ok(body.metrics[key].overall.length > 0, key + " must keep unaffected references");
    }
  }

  if (previous) {
    const legacy = await web(previous, previousWorker);
    for (const [i, scope] of active.entries()) {
      const result = await get(legacy, scope);
      assert.equal(result.status, 200);
      assert.equal(result.stale, "0");
      assert.equal(result.body.comparison.status, "ready");
      assert.equal(result.body.comparison.generation, old[i].generation);
      for (const [key, values] of Object.entries(changedRates)) {
        assert.equal(latestValue(result.body.metrics[key].player), values[0], key);
        assert.equal(latestValue(result.body.metrics[key].overall), values[0], key);
      }
    }
    await legacy.stop();
  }
  const forward = await web();
  const warming = [];
  const homes = [];
  for (const scope of active) {
    const result = await readBoth(forward, scope, "", null);
    assert.equal(result.status, 200);
    assert.equal(result.stale, "0");
    assertWarming(result.body);
    warming.push(result.body);
    const home = await readBoth(forward, scope, "home");
    assert.equal(home.status, 200);
    assert.ok(home.body.metrics.xp.overall.length > 0);
    homes.push(home.body);
  }
  assert.equal((await readBoth(forward, archived)).status, 404, "closed-cycle route is unavailable, not silently rewritten");
  // Version incompatibility alone is due despite the recent generated_at.
  assert.deepEqual(statuses(due()), expectedStatuses(active, "published"));
  const upgraded = active.map(publication);
  upgraded.forEach((pub, i) => {
    assert.equal(pub.payload.intervalMetricVersion, 2);
    assert.ok(pub.generation > old[i].generation);
  });
  assert.deepEqual(statuses(due()), expectedStatuses(active, "skipped"));
  assert.deepEqual(active.map(publication), upgraded);
  assert.deepEqual(archiveRows(), archiveBefore);

  for (const [i, scope] of active.entries()) {
    const ready = await readBoth(forward, scope, "", upgraded[i].generation);
    assert.equal(ready.status, 200);
    assert.equal(ready.body.comparison.status, "ready");
    assert.equal(ready.body.comparison.generation, upgraded[i].generation);
    for (const [key, values] of Object.entries(changedRates)) {
      assert.equal(latestValue(ready.body.metrics[key].player), values[1], key);
      assert.equal(latestValue(ready.body.metrics[key].overall), values[1], key);
      assert.ok(ready.body.metrics[key].nearby.length > 0, key);
    }
    for (const key of ["xp", "pvp_kd", "xp_per_day", "pmc_raids_per_day"]) {
      assert.deepEqual(ready.body.metrics[key], warming[i].metrics[key]);
    }
    assert.equal(ready.body.risk.static, warming[i].risk.static);
    assert.deepEqual(ready.body.risk.staticReasons, warming[i].risk.staticReasons);
    assert.deepEqual((await readBoth(forward, scope, "home")).body, homes[i]);
  }
  if (previous) {
    // Old web has no read fence; its green "ready" is not compatibility.
    const rollback = await web(previous, previousWorker);
    for (const scope of active) {
      const result = await get(rollback, scope);
      assert.equal(result.status, 200);
      assert.equal(result.stale, "0");
      assert.equal(result.body.comparison.status, "ready");
      for (const [key, values] of Object.entries(changedRates)) {
        assert.equal(latestValue(result.body.metrics[key].player), values[0], key);
        assert.equal(latestValue(result.body.metrics[key].overall), values[1], key);
      }
    }
    await rollback.stop();

    // A previous Night binary does not fence v2 writes. It skips a recent v2
    // generation, then writes legacy results when due. Do not leave it active.
    assert.deepEqual(statuses(due(previous)), expectedStatuses(active, "skipped"));
    for (const scope of active) expire(scope);
    assert.deepEqual(statuses(due(previous)), expectedStatuses(active, "published"));
    for (const scope of active) assert.equal(publication(scope).payload.intervalMetricVersion, undefined);
    for (const scope of active) assertWarming((await readBoth(forward, scope, "", null)).body);
    assert.deepEqual(statuses(due()), expectedStatuses(active, "published"));
    for (const scope of active) {
      const pub = publication(scope);
      assert.equal(pub.payload.intervalMetricVersion, 2);
      const result = await readBoth(forward, scope, "", pub.generation);
      assert.equal(result.body.comparison.status, "ready");
      assert.equal(latestValue(result.body.metrics.pmc_kills_per_day.overall), 12);
    }
  }
  await forward.stop();
  assert.deepEqual(archiveRows(), archiveBefore);
  // Offseason scope is precisely PvP/PvE. The enabled Season also remains
  // untouched then, even when its publication would otherwise be due.
  expire(active[2]);
  const seasonBefore = publication(active[2]);
  for (const scope of active.slice(0, 2)) expire(scope);
  const offseason = { TARKOVSTATS_NIGHT_SCOPE: "offseason", SEASONAL_ENABLED: "false",
    TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY: "disabled" };
  delete env.SEASONAL_CYCLE_ID;
  assert.deepEqual(statuses(due(current, offseason)), expectedStatuses(active.slice(0, 2), "published"));
  assert.deepEqual(publication(active[2]), seasonBefore);
  assert.deepEqual(archiveRows(), archiveBefore);
});
