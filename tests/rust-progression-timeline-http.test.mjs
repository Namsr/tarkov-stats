import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary, startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";

const directory = mkdtempSync(join(tmpdir(), "timeline-http-parity-"));
Object.assign(process.env, {
  PROGRESSION_SQLITE_PATH: join(directory, "progression.db"),
  AVERAGE_PUBLICATION_SQLITE_PATH: join(directory, "averages.db"),
  ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "analytics.db"),
  NODE_ENV: "test", AVERAGE_PUBLICATIONS_ENABLED: "false",
  RUST_COHORT_BIN: rustCohortBinary(), SEASONAL_ENABLED: "true",
  SEASONAL_CYCLE_ID: "s1", SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
  SEASONAL_COLLECTION_SOURCE: "operator", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
  SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
});
const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
const { materializeSqlitePopulationSnapshot } = await import("../lib/seasonal/progression-db.ts");
const { GET } = await import("../app/api/progression/timeline/route.ts");
const { NextRequest } = await import("next/server");
const { resetDynamicAverageCacheForTests } = await import("../lib/average-dynamic-cache.ts");
const db = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
initializeSeasonalSchema(db);
const profile = db.prepare(`INSERT INTO player_profiles
  (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,experience,
   pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at)
  VALUES (?,?,?, ?,?,?,100, ?,30,3,15,15,60,15,1,?)`);
const snapshot = db.prepare(`INSERT INTO progression_snapshots
  (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,nickname,
   experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,longest_win_streak,prestige)
  VALUES (?,?,?,?,?,?,?, ?,?,?,?,?,?,?,?,2,0)`);
const interval = db.prepare(`INSERT INTO progression_intervals
  (mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,
   experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence)
  VALUES (?,?,?,?,?,?,?,1,'valid',?,10,1,5,5,20,5,1)`);
const DAY = 86_400_000;
for (const [mode, cycleId] of [["regular", "persistent"], ["pve", "persistent"], ["seasonal", "s1"]]) {
  db.exec("BEGIN");
  for (let aid = 1; aid <= 102; aid++) {
    profile.run(mode, cycleId, aid, `p${aid}`, 3 * DAY, 3 * DAY, 3 * (1000 + aid), 3 * DAY);
    let previous;
    for (let version = 1; version <= 3; version++) {
      const date = `2026-08-1${version}`;
      const id = Number(snapshot.run(mode, cycleId, aid, version * DAY, version * DAY, version * DAY,
        date, `p${aid}`, version * (1000 + aid), version * 10, version, version * 5, version * 5,
        version * 20, version * 5).lastInsertRowid);
      if (previous != null) interval.run(mode, cycleId, aid, previous, id, version * DAY, date, 1000 + aid);
      previous = id;
    }
  }
  db.exec("COMMIT");
  materializeSqlitePopulationSnapshot(db, mode, cycleId, 100);
}
db.exec("UPDATE player_profiles SET confirmed_banned=1 WHERE aid=1");

async function request(base, query, encoding = "identity") {
  const response = await fetch(`${base}/api/progression/timeline?${query}`, {
    headers: { "accept-encoding": encoding }, signal: AbortSignal.timeout(15000),
  });
  return { status: response.status, headers: response.headers, body: await response.json() };
}
async function referenceOnly(query) {
  const response = await GET(new NextRequest("http://127.0.0.1/api/progression/timeline?" + query));
  return { status: response.status, headers: response.headers, body: await response.json() };
}

function compare(actual, expected, label) {
  assert.equal(actual.status, expected.status, label);
  assert.deepEqual(actual.body, expected.body, label);
  for (const header of ["content-type", "cache-control", "vary", "content-encoding", "x-statistics-stale", "retry-after"]) {
    assert.equal(actual.headers.get(header), expected.headers.get(header), `${label}: ${header}`);
  }
  const generated = expected.headers.get("x-statistics-generated-at");
  if (generated === null) assert.equal(actual.headers.get("x-statistics-generated-at"), null, label);
  else assert.match(actual.headers.get("x-statistics-generated-at") ?? "", /^\d+$/, label);
}

test("timeline Rust HTTP matches the TypeScript GET over private SQLite data", async (t) => {
  let backend;
  let reference;
  t.after(async () => {
    if (backend) await backend.stop();
    if (reference) await reference.stop();
    resetDynamicAverageCacheForTests();
    db.close();
    try {
      rmSync(directory, { recursive: true, force: true });
    } catch (error) {
      // The TypeScript route keeps its database open for the process lifetime.
      if (process.platform !== "win32" || !["EPERM", "EBUSY"].includes(error.code)) throw error;
    }
  });
  if (process.env.TIMELINE_REFERENCE_ONLY === "1") {
    for (const [mode, cycle] of [["regular", "persistent"], ["pve", "persistent"], ["seasonal", "s1"]]) {
      const query = `mode=${mode}&cycle=${cycle}&aid=1`;
      const full = await referenceOnly(query);
      const home = await referenceOnly(`${query}&view=home`);
      assert.equal(full.status, 200, query);
      assert.equal(home.status, 200, query);
      assert.ok(full.body.metrics.xp.player.length >= 3, query);
      assert.ok(full.body.metrics.xp.overall.length > 0, query);
      assert.ok(full.body.risk && full.body.longTerm, query);
      assert.deepEqual(home.body.identity, full.body.identity);
      assert.ok(home.body.metrics.xp.player.length >= 3, query);
    }
    return;
  }
  assert.ok(existsSync(rustBackendBinary()), `build the Rust backend first: ${rustBackendBinary()}`);
  assert.ok(existsSync(rustCohortBinary()), `build the Rust worker first: ${rustCohortBinary()}`);
  reference = await startTsGetAdapter(GET, NextRequest);
  backend = await startRustBackend();
  for (const [mode, cycle] of [["regular", "persistent"], ["pve", "persistent"], ["seasonal", "s1"]]) {
    for (const view of ["", "&view=home"]) {
      const query = `mode=${mode}&cycle=${cycle}&aid=1${view}`;
      const expected = await request(reference.base, query);
      assert.equal(expected.status, 200, query);
      compare(await request(backend.base, query), expected, query);
      compare(await request(backend.base, query, "br, gzip"), await request(reference.base, query, "br, gzip"), `${query} br`);
    }
  }
  for (const query of ["", "mode=regular&cycle=persistent&aid=0", "mode=regular&cycle=persistent&aid=1&aid=1",
    "mode=regular&cycle=persistent&aid=1&view=other", "mode=regular&cycle=persistent&aid=1&extra=1",
    "mode=seasonal&cycle=other&aid=1", "mode=pve&cycle=persistent&aid=999999"]) {
    compare(await request(backend.base, query), await request(reference.base, query), query);
  }
});
