import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { encodeStorageJson } from "../lib/storage-json.ts";
import "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary, startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";

const directory = mkdtempSync(join(tmpdir(), "timeline-http-parity-"));
Object.assign(process.env, {
  PROGRESSION_SQLITE_PATH: join(directory, "progression.db"),
  SQLITE_PATH: join(directory, "players.db"),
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
const updateStats = db.prepare("UPDATE progression_snapshots SET stats_json=?, level=? WHERE id=?");
const updateSeries = db.prepare("UPDATE progression_snapshots SET series_id=2 WHERE id=?");
const compressedStats = (pmcKilledPmc) => {
  const raw = encodeStorageJson(JSON.stringify({ pmcKilledPmc, pvpStatsKnown: true, padding: "a".repeat(2000) }));
  const envelope = JSON.parse(raw);
  assert.equal(envelope.__tarkovstats_storage?.codec, "gzip-base64");
  return envelope;
};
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
      if (aid === 1) {
        const exact = [2, 23, 45][version - 1];
        const stats = version === 1 ? { pmcKilledPmc: exact, pvpStatsKnown: true } : compressedStats(exact);
        updateStats.run(JSON.stringify(stats), version === 3 ? 42 : 12 + version, id);
      }
      if (aid === 3) {
        updateStats.run(JSON.stringify({pmcKilledPmc:version * 100,pmcKdRatio:version * 100,
          pvpStatsVersion:1,pvpStatsKnown:version !== 2}), 10, id);
      }
      if (aid === 4) {
        updateStats.run(JSON.stringify({pmcKilledPmc:-100+version*10,pmcKdRatio:[-10,-9,-1][version-1],
          pvpStatsVersion:1,pvpStatsKnown:true}), 10, id);
      }
      if (aid === 2 && version === 3) {
        const bad = compressedStats(200);
        bad.__tarkovstats_storage.sha256 = "0".repeat(64);
        updateStats.run(JSON.stringify(bad), 30, id);
        updateSeries.run(id);
      }
      if (previous != null) interval.run(mode, cycleId, aid, previous, id, version * DAY, date, 1000 + aid);
      previous = id;
    }
  }
  db.exec("UPDATE player_profiles SET confirmed_banned=1 WHERE aid=1");
  db.exec("COMMIT");
  materializeSqlitePopulationSnapshot(db, mode, cycleId, 100);
}
db.exec("INSERT INTO season_cycles VALUES ('seasonal', 's1', 1, NULL, 1, 'direct_profile') ON CONFLICT(mode, cycle_id) DO UPDATE SET starts_at=1");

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

function compare(actual, expected, label, contentEncoding = null) {
  assert.equal(actual.status, expected.status, label);
  assert.deepEqual(actual.body, expected.body, label);
  for (const header of ["content-type", "cache-control", "vary", "x-statistics-stale", "retry-after"]) {
    assert.equal(actual.headers.get(header), expected.headers.get(header), `${label}: ${header}`);
  }
  assert.equal(expected.headers.get("content-encoding"), null, `${label}: TS handler returns plain JSON`);
  assert.equal(actual.headers.get("content-encoding"), contentEncoding, `${label}: Rust content encoding`);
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
      assert.ok(Buffer.byteLength(JSON.stringify(full.body)) >= 8192, query);
      assert.equal(home.status, 200, query);
      assert.ok(full.body.metrics.xp.player.length >= 3, query);
      assert.ok(full.body.metrics.xp.overall.length > 0, query);
      assert.equal(full.body.metrics.pvp_kd.player.at(-1).value, 3, query);
      assert.equal(full.body.metrics.pmc_kills_per_day.player.at(-1).value, 22, query);
      assert.equal(full.body.longTerm.pmcKillsPerDay, 21.5, query);
      for (const aid of [3,4]) {
        const unknown = await referenceOnly(query.replace("aid=1","aid="+aid));
        assert.equal(unknown.body.metrics.pmc_kills_per_day.player.at(-1).value,5);
        assert.equal(unknown.body.longTerm.pmcKillsPerDay,5);
      }
      assert.ok(full.body.risk.markers.some((marker) => marker.reasons.includes("pmc_kills_per_raid")), query);
      assert.equal(home.body.metrics.xp.player.at(-1).level, 42, query);
      if (mode === "seasonal") assert.equal(full.body.cycleStartsAt, Date.parse(process.env.SEASONAL_STARTS_AT));
      assert.deepEqual(home.body.identity, full.body.identity);
      assert.ok(home.body.metrics.xp.player.length >= 3, query);
    }
    return;
  }
  assert.ok(existsSync(rustBackendBinary()), `build the Rust backend first: ${rustBackendBinary()}`);
  assert.ok(existsSync(rustCohortBinary()), `build the Rust worker first: ${rustCohortBinary()}`);
  reference = await startTsGetAdapter(GET, NextRequest);
  backend = await startRustBackend({ PROGRESSION_TIMELINE_API_UPSTREAM: "web:3001" });
  const canonical = "/api/progression/timeline";
  const raw = (path, method) => fetch(backend.base + path, { method, redirect: "manual", signal: AbortSignal.timeout(3000) });
  const options = await raw(canonical, "OPTIONS");
  assert.equal(options.status, 204);
  assert.equal(options.headers.get("allow"), "GET, HEAD, OPTIONS");
  const post = await raw(canonical, "POST");
  assert.equal(post.status, 405);
  assert.equal(post.headers.get("allow"), null);
  assert.equal(await post.text(), "");
  const location = canonical + "?mode=pve";
  for (const method of ["GET", "HEAD", "POST"]) {
    const redirect = await raw(canonical + "/?mode=pve", method);
    assert.equal(redirect.status, 308);
    assert.equal(redirect.headers.get("location"), location);
    assert.equal(redirect.headers.get("refresh"), "0;url=" + location);
    for (const name of ["content-security-policy", "x-frame-options", "x-content-type-options",
      "referrer-policy", "permissions-policy", "x-dns-prefetch-control", "strict-transport-security"]) {
      assert.equal(redirect.headers.get(name), null, `${method} redirect: ${name}`);
    }
    assert.equal(await redirect.text(), method === "HEAD" ? "" : location);
  }
  const head = await raw(canonical + "?mode=regular&cycle=persistent&aid=1&view=home", "HEAD");
  assert.equal(head.status, 200);
  assert.equal(await head.text(), "");
  for (const [mode, cycle] of [["seasonal", "s1"], ["regular", "persistent"], ["pve", "persistent"]]) {
    for (const view of ["", "&view=home"]) {
      const query = `mode=${mode}&cycle=${cycle}&aid=1${view}`;
      const actual = await request(backend.base, query);
      if (mode === "seasonal" && view === "") {
        assert.equal(db.prepare("SELECT starts_at FROM season_cycles WHERE cycle_id = 's1'").get().starts_at, 1);
        assert.equal(actual.body.cycleStartsAt, Date.parse(process.env.SEASONAL_STARTS_AT));
      }
      const expected = await request(reference.base, query);
      assert.equal(expected.status, 200, query);
      compare(actual, expected, query);
      const encoded = await request(backend.base, query, "br, gzip");
      compare(encoded, await request(reference.base, query, "br, gzip"), query + " br", view ? null : "br");
    }
  }
  for (const query of ["", "mode=regular&cycle=persistent&aid=0", "mode=regular&cycle=persistent&aid=1&aid=1",
    "mode=regular&cycle=persistent&aid=1&view=other", "mode=regular&cycle=persistent&aid=1&extra=1",
    "mode=seasonal&cycle=other&aid=1", "mode=pve&cycle=persistent&aid=999999"]) {
    compare(await request(backend.base, query), await request(reference.base, query), query);
  }

  await t.test("concurrent cold timelines from distinct profiles match the TypeScript response", async () => {
    const queries = Array.from({ length: 12 }, (_, i) =>
      `mode=pve&cycle=persistent&aid=${i + 10}${i % 2 ? "&view=home" : ""}`);
    const burst = await Promise.all(queries.map(query => request(backend.base, query)));
    for (const [i, query] of queries.entries()) {
      compare(burst[i], await request(reference.base, query), query);
    }
  });

  for (const aid of [3,4]) {
    const unknown = "mode=regular&cycle=persistent&aid="+aid;
    const unknownReply = await request(backend.base, unknown);
    compare(unknownReply, await request(reference.base, unknown), "unknown or negative exact interval endpoint");
    assert.equal(unknownReply.body.metrics.pmc_kills_per_day.player.at(-1).value,5);
    assert.equal(unknownReply.body.longTerm.pmcKillsPerDay,5);
  }

  const mixed = "mode=regular&cycle=persistent&aid=2";
  const corrupt = await request(backend.base, mixed);
  compare(corrupt, await request(reference.base, mixed), "corrupt gzip checksum");
  assert.equal(corrupt.body.metrics.pvp_kd.player.at(-1).value, 1);
  const compact = await request(backend.base, mixed + "&view=home");
  compare(compact, await request(reference.base, mixed + "&view=home"), "home reset series");
  assert.equal(compact.body.metrics.xp.player.length, 1);

  const varyQuery = "mode=pve&cycle=persistent&aid=1";
  for (const [encoding, expectedEncoding] of [["gzip", null], ["br;q=0.123, gzip;q=0.123", "br"],
    ["br;q=1.001", null], ["*;q=0.4", "br"], ["br;q=0, *", null]]) {
    compare(await request(backend.base, varyQuery, encoding),
      await request(reference.base, varyQuery, encoding), "Brotli " + encoding, expectedEncoding);
  }

  db.exec("DELETE FROM progression_population_current WHERE mode='regular'");
  db.exec("DELETE FROM progression_personal_revisions WHERE mode='regular' AND aid=5");
  const warming = "mode=regular&cycle=persistent&aid=5";
  const warmingResult = await request(backend.base, warming);
  compare(warmingResult, await request(reference.base, warming), "population warming");
  assert.equal(warmingResult.body.comparison.status, "warming");
  assert.equal(warmingResult.body.risk.progression, null);

  db.exec("DELETE FROM season_cycles WHERE mode='seasonal' AND cycle_id='s1'");
  const missingCycle = "mode=seasonal&cycle=s1&aid=3";
  const nativeCycle = await request(backend.base, missingCycle);
  assert.equal(db.prepare("SELECT starts_at FROM season_cycles WHERE cycle_id='s1'").get(), undefined);
  compare(nativeCycle, await request(reference.base, missingCycle), "unpersisted Seasonal config");

  await backend.stop();
  process.env.AVERAGE_PUBLICATIONS_ENABLED = "true";
  resetDynamicAverageCacheForTests();
  const cacheQuery = "mode=pve&cycle=persistent&aid=2";
  const savedByTs = await request(reference.base, cacheQuery);
  const identity = ["progression-timeline-v3", "pve", "persistent", 2];
  const cacheKey = "statistics-v1:" + JSON.stringify(identity);
  function revisionKey() {
    const revision = db.prepare("SELECT revision FROM progression_personal_revisions WHERE mode='pve' AND aid=2").get().revision;
    const generation = db.prepare("SELECT generation FROM progression_population_current WHERE mode='pve'").get().generation;
    return JSON.stringify([...identity, revision, generation]);
  }
  function saved() {
    const publication = new DatabaseSync(process.env.AVERAGE_PUBLICATION_SQLITE_PATH, { readOnly: true });
    try {
      return JSON.parse(publication.prepare("SELECT payload_json FROM statistics_response_cache WHERE cache_key=?").get(cacheKey).payload_json);
    } finally {
      publication.close();
    }
  }
  assert.equal(saved().key, revisionKey());
  backend = await startRustBackend({ PROGRESSION_TIMELINE_API_UPSTREAM: "web:3001" });
  let restored;
  // A test that can recompute the same JSON would not prove old-row restoration.
  db.exec("ALTER TABLE player_profiles RENAME TO inaccessible_player_profiles");
  try {
    restored = await request(backend.base, cacheQuery);
    compare(restored, savedByTs, "Rust restores fresh TypeScript row without the source");
    assert.equal(restored.headers.get("x-statistics-stale"), "0");
    assert.equal(restored.headers.get("x-statistics-generated-at"), String(saved().generatedAt));
    const getBytes = async (encoding) => {
      const response = await fetch(backend.base + canonical + "?" + cacheQuery,
        { headers: { "accept-encoding": encoding }, signal: AbortSignal.timeout(3000) });
      assert.equal(response.status, 200);
      assert.equal(response.headers.get("content-encoding"), encoding === "br" ? "br" : null);
      return Buffer.from(await response.arrayBuffer());
    };
    assert.deepEqual(await getBytes("br"), await getBytes("identity"));
  } finally {
    db.exec("ALTER TABLE inaccessible_player_profiles RENAME TO player_profiles");
  }

  db.exec("UPDATE progression_snapshots SET experience=experience+11 WHERE mode='pve' AND aid=2 AND pmc_raids=30");
  const stale = await request(backend.base, cacheQuery);
  assert.deepEqual(stale.body, restored.body);
  assert.equal(stale.headers.get("x-statistics-stale"), "1");
  assert.equal(stale.headers.get("retry-after"), "5");
  const nextKey = revisionKey();
  const deadline = Date.now() + 5000;
  while (saved().key !== nextKey && Date.now() < deadline) await delay(10);
  assert.equal(saved().key, nextKey);
  assert.equal(saved().value.timeline.identity.aid, 2, "durable cache must retain the old nested shape");
  const fresh = await request(backend.base, cacheQuery);
  assert.equal(fresh.headers.get("x-statistics-stale"), "0");
  assert.equal(fresh.body.metrics.xp.player.at(-1).value, restored.body.metrics.xp.player.at(-1).value + 11);
  resetDynamicAverageCacheForTests();
  const rolledBack = await request(reference.base, cacheQuery);
  compare(rolledBack, fresh, "TypeScript restores fresh Rust row");
  assert.equal(rolledBack.headers.get("x-statistics-generated-at"), String(saved().generatedAt));

  await t.test("compressed full bodies follow the immutable payload across revisions", async () => {
    const query = "mode=pve&cycle=persistent&aid=1";
    const first = await request(backend.base, query, "br");
    const repeated = await request(backend.base, query, "br");
    assert.equal(first.headers.get("content-encoding"), "br");
    assert.equal(repeated.headers.get("content-encoding"), "br");
    assert.equal(repeated.headers.get("x-statistics-generated-at"), first.headers.get("x-statistics-generated-at"));
    assert.deepEqual(repeated.body, first.body);
    const experience = first.body.metrics.xp.player.at(-1).value;
    db.exec("UPDATE progression_snapshots SET experience=experience+17 WHERE mode='pve' AND aid=1 AND pmc_raids=30");
    const limit = Date.now() + 5000;
    let result;
    do {
      result = await request(backend.base, query, "br");
      if (result.headers.get("x-statistics-stale") === "0") break;
      assert.deepEqual(result.body, first.body);
      await delay(10);
    } while (Date.now() < limit);
    assert.equal(result.headers.get("x-statistics-stale"), "0");
    assert.equal(result.headers.get("content-encoding"), "br");
    assert.equal(result.body.metrics.xp.player.at(-1).value, experience + 17);
  });

  await t.test("compact route reads snapshots independently of full interval storage", async () => {
    const query = "mode=regular&cycle=persistent&aid=25";
    const expected = await request(reference.base, `${query}&view=home`);
    assert.equal(expected.status, 200);
    db.exec("DROP TABLE progression_intervals");
    compare(await request(backend.base, `${query}&view=home`), expected, "compact route without intervals");
    assert.equal((await request(backend.base, query.replace("aid=25", "aid=26"))).status, 503);
  });

});
