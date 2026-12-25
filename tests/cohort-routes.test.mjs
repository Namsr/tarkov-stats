import assert from "node:assert/strict";
import { mkdtempSync, readFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";

const regularRoute = readFileSync(new URL("../app/api/average/cohort/route.ts", import.meta.url), "utf8");
const averageRoute = readFileSync(new URL("../app/api/average/route.ts", import.meta.url), "utf8");
const batchRoute = readFileSync(new URL("../app/api/average/cohort/batch/route.ts", import.meta.url), "utf8");
const seasonalRoute = readFileSync(new URL("../app/api/seasonal/cohort/route.ts", import.meta.url), "utf8");
const seasonalAverageRoute = readFileSync(new URL("../app/api/seasonal/average/route.ts", import.meta.url), "utf8");
const seasonalHelper = readFileSync(new URL("../lib/seasonal/comparison-cohort.ts", import.meta.url), "utf8");

// The Arena route handlers are driven for real below, so the App Router aliases
// and the two `next/*` entry points Node cannot resolve on its own are mapped
// here, the same way tests/arena-routes.test.ts maps them.
// `@/lib/average-dynamic-cache` resolves to the recording wrapper instead: the
// routes keep the real LRU, and the test can see which key each one asked for.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "next/cache") {
      return { shortCircuit: true, url: pathToFileURL(resolve("tests/fixtures/next-cache-shim.mjs")).href };
    }
    if (specifier === "@/lib/average-dynamic-cache") {
      return { shortCircuit: true, url: pathToFileURL(resolve("tests/fixtures/average-lru-recorder.mjs")).href };
    }
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

// lib/db reads this at call time, so a private file keeps the driven routes off
// any real database.
const sqliteDirectory = mkdtempSync(join(tmpdir(), "tarkov-cohort-routes-"));
process.env.SQLITE_PATH = join(sqliteDirectory, "players.db");
process.env.PROGRESSION_SQLITE_PATH = join(sqliteDirectory, "seasonal.db");
process.env.ADMIN_ANALYTICS_SQLITE_PATH = ":memory:";

test("persistent cohort route derives both centers from a stored snapshot before upstream fallback", () => {
  const regularBranch = regularRoute.slice(
    regularRoute.indexOf('if (rawMode === "regular" || rawMode === "pve")'),
    regularRoute.indexOf("  const centerValue", regularRoute.indexOf('if (rawMode === "regular" || rawMode === "pve")')),
  );
  assert.match(regularBranch, /getProgressionStore\(mode\)/);
  assert.match(regularBranch, /progressionStore\.latest\(aid\)/);
  assert.match(regularBranch, /if \(stats\) \{[\s\S]*?source = "stored"/);
  assert.match(regularBranch, /getPublicProfile\(aid, \{ mode \}\)/);
  assert.match(regularBranch, /const centerHours = Number\(stats\.hoursPlayed\)/);
  assert.match(regularBranch, /const centerPmcRaids = Number\(stats\.pmcRaids\)/);
  assert.match(regularBranch, /const playerMetrics = \{[\s\S]*?kd_ratio: stats\.kdRatio[\s\S]*?pmc_kd_ratio: stats\.pvpStatsKnown === true \? stats\.pmcKdRatio : null[\s\S]*?kills_per_raid: stats\.killsPerRaid[\s\S]*?pmc_survival_rate: stats\.pmcSurvivalRate[\s\S]*?longest_win_streak: stats\.longestWinStreak[\s\S]*?level: stats\.level[\s\S]*?\};/);
  assert.match(regularBranch, /computeCohortInBackground\(\{\s*kind: "persistent", mode,\s*args: \[centerHours, centerPmcRaids, aid, "hours", statistic, period, playerMetrics\]/);
  assert.doesNotMatch(regularBranch, /store\.cohort2d\(/);
  assert.match(regularBranch, /loadDynamicAverage\(/);
  assert.match(regularBranch, /JSON\.stringify\(\["cohort", "persistent-v2", mode, aid, statistic, period\]\)/);
  assert.doesNotMatch(regularBranch, /params\.get\("center"\)/);
  assert.doesNotMatch(regularBranch, /centerValue/);
});

test("persistent cohort SQL combines range counts and all metric distributions", () => {
  const db = readFileSync(new URL("../lib/db.ts", import.meta.url), "utf8");
  const compute = db.slice(db.indexOf("async function computePersistentTwoDimensionalCohort"), db.indexOf("async function computePersistentRiskBaseline"));
  assert.match(compute, /SUM\(CASE WHEN hours >= \?/);
  assert.equal((compute.match(/input\.readFirst\(/g) ?? []).length, 1);
  // One aggregate statement, read once. The window is chosen before it runs, so
  // a too-small matched window is never aggregated and thrown away.
  assert.equal((compute.match(/input\.readAll\(/g) ?? []).length, 1);
  // The window is chosen before the aggregate runs, so a matched cohort the
  // counts already rejected is never aggregated and thrown away.
  assert.match(compute, /const selected = !matched && \(mode === "regular" \|\| mode === "pve"\)\s*\?\s*twoDimensionalPopulationWhere\(/);
  assert.match(compute, /:\s*twoDimensionalRangeWhere\(/);
  // Each metric sorts just its exact selected slice, with shared counts and
  // percentile comparisons. There is no per-row window-function bookkeeping.
  const metricsSql = db.slice(db.indexOf("function persistentComparisonMetricsSql"), db.indexOf("async function computePersistentTwoDimensionalCohort"));
  assert.match(metricsSql, /ORDER BY \$\{metric\} LIMIT/);
  assert.doesNotMatch(metricsSql, /ROW_NUMBER\(\)/);
  assert.match(metricsSql, /summary AS MATERIALIZED/);
  assert.match(metricsSql, /COUNT\(CASE WHEN \$\{metricWhere\(metric\)\} THEN 1 END\)/);
  assert.doesNotMatch(metricsSql, /COUNT\(\*\) OVER \(\)/);
  assert.doesNotMatch(db, /metric_values AS/);
  assert.doesNotMatch(db, /PARTITION BY metric/);
  assert.match(metricsSql, /SUM\(CASE WHEN \$\{metricWhere\(metric\)\} AND \$\{metric\} < player_\$\{index\}/);
  assert.match(metricsSql, /SUM\(CASE WHEN \$\{metricWhere\(metric\)\} AND \$\{metric\} = player_\$\{index\}/);
});


test("seasonal route delegates center lookup to the identity-scoped helper", () => {
  assert.match(seasonalRoute, /querySeasonalComparisonCohort\(\{/);
  assert.match(seasonalRoute, /aid,\s*cycleId,/);
  assert.match(seasonalHelper, /SELECT lifetime_pvp_hours AS hours, pmc_raids FROM player_profiles\s+WHERE mode = 'seasonal' AND cycle_id = \? AND aid = \? LIMIT 1/);
  assert.match(seasonalHelper, /WHERE mode = 'seasonal' AND cycle_id = \?/);
  assert.doesNotMatch(seasonalHelper, /progression_snapshots/);
  assert.doesNotMatch(seasonalHelper, /WITH latest AS/);
  assert.match(seasonalHelper, /COHORT_CACHE_TTL_MS = 5 \* 60_000/);
  assert.match(seasonalHelper, /fallbackKey: `seasonal-cohort:/);
  assert.doesNotMatch(seasonalHelper, /metric_values AS/);
  assert.doesNotMatch(seasonalHelper, /PARTITION BY metric/);
  assert.match(seasonalHelper, /ROW_NUMBER\(\) OVER \(ORDER BY \$\{metric\}\) AS rn,\s*\n\s*COUNT\(\*\) OVER \(\) AS n FROM cohort WHERE \$\{metric\} IS NOT NULL/);
  assert.match(seasonalHelper, /actualRanges/);
});

test("arena cohort caches repeated identical requests with a hit on the second", async () => {
  const dynamic = await import("../lib/average-dynamic-cache.ts");
  const { arenaCohortCacheKey } = await import("../lib/average-cache.ts");
  dynamic.resetDynamicAverageCacheForTests();
  const aid = 987654321;
  const arenaMode = "teamFight";
  const statistic = "median";
  const key = arenaCohortCacheKey(aid, arenaMode, statistic, 1);
  let calls = 0;
  const cohortBody = { aid, mode: arenaMode, statistic, sampleN: 21, quality: "sufficient" };
  const loader = async () => {
    calls += 1;
    return cohortBody;
  };
  const first = await dynamic.loadDynamicAverage(key, loader);
  const second = await dynamic.loadDynamicAverage(key, loader);
  assert.equal(first.cache, "miss");
  assert.equal(second.cache, "hit");
  assert.deepEqual(second.value, first.value);
  assert.deepEqual(second.value, cohortBody);
  assert.equal(calls, 1);

  const arenaBranch = regularRoute.slice(
    regularRoute.indexOf("async function arenaCohortResponse"),
    regularRoute.indexOf("export async function GET"),
  );
  assert.match(arenaBranch, /loadDynamicAverage\(\s*arenaCohortCacheKey\(aid, arenaMode, statistic, cacheVersion\),/);
  assert.match(arenaBranch, /const cacheVersion = await arenaAverageCacheVersion\(\)/);
  assert.match(arenaBranch, /loadDynamicAverage\(/);
  assert.match(arenaBranch, /timing\.setRequestContext\(\{\s*aid\s*\}\)/);
  assert.match(arenaBranch, /cohortMs/);
  assert.match(arenaBranch, /storage:\s*"sqlite"/);
  dynamic.resetDynamicAverageCacheForTests();
});

test("the Arena average and batch cohort routes share one LRU key, and a version bump retires it", async () => {
  // Both routes are driven for real. What is asserted is the key each handler
  // hands to the shared LRU, not a key this test built for itself: the batch
  // copy used to inline a key without the trailing population version, so the
  // two never shared an entry and a pre-sync cohort stayed readable for the
  // whole 15-minute TTL.
  const recorder = await import("./fixtures/average-lru-recorder.mjs");
  const dynamic = await import("../lib/average-dynamic-cache.ts");
  const { getArenaBackend } = await import("../lib/db.ts");
  const { ARENA_PARSER_VERSION } = await import("../lib/arena/storage.ts");
  const { GET: getAverage } = await import("../app/api/average/route.ts");
  const { GET: getBaselinesBatch } = await import("../app/api/average/cohort/batch/route.ts");
  const { NextRequest } = await import("next/server");
  const backend = await getArenaBackend();
  assert.ok(backend, "the driven routes need the local SQLite store");
  const db = backend.db;
  // Six peers is under the 20-player cohort floor, so the batch route falls
  // back to the population average and takes the LRU branch under test.
  const peers = 6;
  for (let aid = 1; aid <= peers; aid += 1) {
    db.prepare(`INSERT INTO arena_mode_stats (
      aid, arena_mode, hours, games_count, kd_ratio, win_rate, headshot_rate,
      kills_per_match, damage_per_match, upstream_version, parser_version, raw_json, fetched_at
    ) VALUES (?, 'lastHero', 100, 100, 1.5, 50, 25, 20, 500, 1, ?, '{}', 1)`).run(aid, ARENA_PARSER_VERSION);
  }
  db.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
  const setVersion = (value) => db.prepare(
    "INSERT INTO arena_profile_sync_meta (key, value) VALUES ('dynamic_cache_version', ?) "
    + "ON CONFLICT(key) DO UPDATE SET value = excluded.value",
  ).run(String(value));
  const averageUrl = "http://local/api/average?mode=arena&arenaMode=lastHero&statistic=trimmed_mean&dimension=matches&metric=players";
  const batchUrl = "http://local/api/average/cohort/batch?mode=arena&aid=1&statistic=trimmed_mean&purpose=matches&arenaModes=lastHero";
  const drive = async (handler, url) => {
    const start = recorder.requestedKeys.length;
    const response = await handler(new NextRequest(url));
    return { response, keys: recorder.requestedKeys.slice(start) };
  };
  const previousEnabled = process.env.AVERAGE_PUBLICATIONS_ENABLED;
  // The publication is the default production path and never reaches the LRU;
  // disabling it forces both routes through the fallback under test.
  process.env.AVERAGE_PUBLICATIONS_ENABLED = "false";
  // How often the LRU actually ran its loader for one key, i.e. how often the
  // population was recomputed instead of served from the entry.
  const computesFor = (key) => recorder.computedKeys.filter((computed) => computed === key).length;
  try {
    setVersion(1);
    dynamic.resetDynamicAverageCacheForTests();
    recorder.resetAverageLruRecorder();

    const average = await drive(getAverage, averageUrl);
    assert.equal(average.response.status, 200);
    const batch = await drive(getBaselinesBatch, batchUrl);
    assert.equal(batch.response.status, 200);
    const body = await batch.response.json();
    assert.deepEqual(body.unavailable, []);
    assert.equal(body.cohorts.lastHero.strategy, "population");
    assert.equal(body.cohorts.lastHero.sampleN, peers);

    // The average route asked for one entry; the batch route asked for its
    // per-aid cohort and then for that same population entry.
    assert.equal(average.keys.length, 1);
    assert.equal(batch.keys.length, 2);
    const populationKey = average.keys[0];
    assert.equal(batch.keys[1], populationKey);
    assert.deepEqual(
      JSON.parse(populationKey),
      ["arena", "lastHero", "trimmed_mean", "matches", "players", null, null, null, null, 1],
    );
    // One compute across both requests: the batch served the population cohort
    // out of the entry the average route had already warmed.
    assert.equal(computesFor(populationKey), 1);

    // The sync bumps the version it writes. Both routes have to move off the
    // retired entry, so the batch recomputes against the post-sync population
    // instead of reading a pre-sync one.
    setVersion(2);
    const averageAfterBump = await drive(getAverage, averageUrl);
    assert.equal(averageAfterBump.response.status, 200);
    const batchAfterBump = await drive(getBaselinesBatch, batchUrl);
    assert.equal(batchAfterBump.response.status, 200);
    assert.notEqual(averageAfterBump.keys[0], populationKey);
    assert.equal(batchAfterBump.keys[1], averageAfterBump.keys[0]);
    assert.notEqual(batchAfterBump.keys[1], populationKey);
    // Refresh is asynchronous: the first answer after a version bump is the
    // retained publication, followed by one shared compute for the new version.
    const deadline = Date.now() + 20_000;
    let refreshed = averageAfterBump.response;
    while (refreshed.headers.get("X-Statistics-Stale") !== "0" && Date.now() < deadline) {
      await refreshed.body?.cancel();
      refreshed = await getAverage(new NextRequest(averageUrl));
      if (refreshed.headers.get("X-Statistics-Stale") !== "0")
        await new Promise((resolve) => setTimeout(resolve, 100));
    }
    assert.equal(refreshed.status, 200);
    assert.equal(refreshed.headers.get("X-Statistics-Stale"), "0", "the new publication must actually become fresh");
    await refreshed.body?.cancel();
    // The retired entry is not recomputed: both routes recomputed once, into
    // the new version, and nothing read the old key a second time.
    assert.equal(computesFor(populationKey), 1);
    assert.equal(computesFor(averageAfterBump.keys[0]), 1);
  } finally {
    db.exec("DROP TABLE IF EXISTS arena_profile_sync_meta");
    db.prepare("DELETE FROM arena_mode_stats WHERE arena_mode = 'lastHero'").run();
    dynamic.resetDynamicAverageCacheForTests();
    recorder.resetAverageLruRecorder();
    if (previousEnabled === undefined) delete process.env.AVERAGE_PUBLICATIONS_ENABLED;
    else process.env.AVERAGE_PUBLICATIONS_ENABLED = previousEnabled;
  }
});

test("both Arena cohort routes pass the same key arguments to the shared builder", async () => {
  // Pinned on the sources, not on behaviour. The drift behind #273 was a
  // hand-built copy of the key in the batch route: both routes agreed on the
  // payload, so no response-level test could see the split, and the batch copy
  // simply had no version in it. A behaviour test can only prove the two share
  // an entry, which is exactly what the copy already did, so what each route
  // feeds the builder is asserted here instead.
  //
  // The routes name the mode differently (`arenaMode` vs the loop's `mode`),
  // so the argument text cannot be compared literally. What must match is the
  // key those arguments produce, and the strongest source-level statement of
  // that is that each route builds the key from the exact variables it hands
  // its loader, in the same order: same inputs in, same string out.
  const keyCall = (source) => {
    const call = /arenaCohortCacheKey\(([^)]*)\)/.exec(source);
    assert.ok(call, "the route must build the key through arenaCohortCacheKey");
    return call[1].split(",").map((argument) => argument.trim());
  };
  for (const [name, source] of [["cohort", regularRoute], ["batch", batchRoute]]) {
    // aid, mode, statistic, version: one builder call, no inlined copy. A second
    // spelling of the key is free to drift, and did.
    assert.equal((source.match(/arenaCohortCacheKey\(/g) ?? []).length, 2,
      `the ${name} route must build its key once, through the builder`);
    assert.doesNotMatch(source, /\["cohort",\s*"arena"/,
      `the ${name} route must not inline the cohort key`);

    // The key is a function of exactly what the loader computes, in the same
    // order, so swapping mode and statistic cannot quietly fork the key.
    assert.deepEqual(keyCall(source), /kind: "arena", args: \[([^\]]*)\]/.exec(source)[1]
      .split(",").map((argument) => argument.trim()).concat("cacheVersion"),
    `the ${name} route must key the cohort on the same values it loads`);

    // The version is read once per request and threaded down, not re-read per
    // cohort, so one response cannot mix two population versions.
    assert.equal((source.match(/arenaAverageCacheVersion\(\)/g) ?? []).length, 1,
      `the ${name} route must read the population version once`);
    assert.match(source, /const cacheVersion = await arenaAverageCacheVersion\(\)/);
  }

  // The builder itself carries the version, which is what retires the entry.
  const { arenaCohortCacheKey } = await import("../lib/average-cache.ts");
  assert.equal(arenaCohortCacheKey(1, "lastHero", "trimmed_mean", 7),
    "cohort:arena:1:lastHero:trimmed_mean:7");
  assert.notEqual(
    arenaCohortCacheKey(1, "lastHero", "trimmed_mean", 7),
    arenaCohortCacheKey(1, "lastHero", "trimmed_mean", 8),
  );
  // "overall" is a stored mode the cohort routes serve too, so it keys as well.
  assert.equal(arenaCohortCacheKey(1, "overall", "median", 0), "cohort:arena:1:overall:median:0");
});

test("the Arena cohort routes share one LRU entry, and a version bump retires it", async () => {
  // Both handlers are driven for real, and what is asserted is the key each one
  // hands to the shared LRU plus the cohort it answers with. Before the version
  // joined the key, the entry below survived the sync: the second request read
  // the pre-sync cohort out of it for the rest of the 15-minute TTL.
  const recorder = await import("./fixtures/average-lru-recorder.mjs");
  const dynamic = await import("../lib/average-dynamic-cache.ts");
  const { getArenaBackend } = await import("../lib/db.ts");
  const { ARENA_PARSER_VERSION } = await import("../lib/arena/storage.ts");
  const { GET: getCohort } = await import("../app/api/average/cohort/route.ts");
  const { GET: getBaselinesBatch } = await import("../app/api/average/cohort/batch/route.ts");
  const { NextRequest } = await import("next/server");
  const backend = await getArenaBackend();
  assert.ok(backend, "the driven routes need the local SQLite store");
  const db = backend.db;
  const mode = "lastHero";
  const insertPeer = (aid) => db.prepare(`INSERT INTO arena_mode_stats (
      aid, arena_mode, hours, games_count, kd_ratio, win_rate, headshot_rate,
      kills_per_match, damage_per_match, upstream_version, parser_version, raw_json, fetched_at
    ) VALUES (?, ?, 100, 100, 1.5, 50, 25, 20, 500, 1, ?, '{}', 1)`).run(aid, mode, ARENA_PARSER_VERSION);
  db.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
  const setVersion = (value) => db.prepare(
    "INSERT INTO arena_profile_sync_meta (key, value) VALUES ('dynamic_cache_version', ?) "
    + "ON CONFLICT(key) DO UPDATE SET value = excluded.value",
  ).run(String(value));
  const cohortUrl = `http://local/api/average/cohort?mode=arena&aid=1&arenaMode=${mode}&statistic=trimmed_mean`;
  const batchUrl = `http://local/api/average/cohort/batch?mode=arena&aid=1&statistic=trimmed_mean&arenaModes=${mode}`;
  const drive = async (handler, url) => {
    const start = recorder.requestedKeys.length;
    const response = await handler(new NextRequest(url));
    return { response, body: await response.json(), keys: recorder.requestedKeys.slice(start) };
  };
  // How often the LRU actually ran its loader for one key, i.e. how often the
  // cohort was recomputed instead of served from the entry.
  const computesFor = (key) => recorder.computedKeys.filter((computed) => computed === key).length;
  const cohortKey = (version) => `cohort:arena:1:${mode}:trimmed_mean:${version}`;
  try {
    setVersion(1);
    // Six peers is under the 20-player cohort floor, so the cohort is short.
    for (let aid = 1; aid <= 6; aid += 1) insertPeer(aid);
    dynamic.resetDynamicAverageCacheForTests();
    recorder.resetAverageLruRecorder();

    const single = await drive(getCohort, cohortUrl);
    assert.equal(single.response.status, 200);
    const batch = await drive(getBaselinesBatch, batchUrl);
    assert.equal(batch.response.status, 200);
    // The same entry, byte for byte: the batch served its cohort out of the
    // one the single route had just warmed.
    assert.deepEqual(single.keys, [cohortKey(1)]);
    assert.ok(batch.keys.includes(cohortKey(1)), `the batch asked for ${JSON.stringify(batch.keys)}`);
    assert.equal(computesFor(cohortKey(1)), 1);
    assert.equal(single.body.sampleN, 5);

    // The sync bumps the version it writes and lands 40 more peers, so the
    // cohort crosses the floor. Serving the entry above would keep reporting
    // the short pre-sync cohort; recomputing answers with the post-sync one.
    setVersion(2);
    for (let aid = 7; aid <= 46; aid += 1) insertPeer(aid);

    let singleAfterBump = await drive(getCohort, cohortUrl);
    assert.equal(singleAfterBump.response.status, 200);
    const batchAfterBump = await drive(getBaselinesBatch, batchUrl);
    assert.equal(batchAfterBump.response.status, 200);
    // Both routes moved onto the new version, and onto the same one.
    assert.deepEqual(singleAfterBump.keys, [cohortKey(2)]);
    assert.ok(batchAfterBump.keys.includes(cohortKey(2)));
    assert.equal(singleAfterBump.response.headers.get("X-Statistics-Stale"), "1");
    assert.equal(singleAfterBump.body.sampleN, 5);
    const deadline = Date.now() + 20_000;
    while (singleAfterBump.response.headers.get("X-Statistics-Stale") === "1" && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 100));
      singleAfterBump = await drive(getCohort, cohortUrl);
    }
    assert.equal(singleAfterBump.body.sampleN, 45);
    assert.equal(singleAfterBump.body.quality, "sufficient");
    // The retired entry is not recomputed, and the new one is computed once
    // across both requests.
    assert.equal(computesFor(cohortKey(1)), 1);
    assert.equal(computesFor(cohortKey(2)), 1);
  } finally {
    db.exec("DROP TABLE IF EXISTS arena_profile_sync_meta");
    db.prepare("DELETE FROM arena_mode_stats WHERE arena_mode = ?").run(mode);
    dynamic.resetDynamicAverageCacheForTests();
    recorder.resetAverageLruRecorder();
  }
});

test("both Arena average routes build the population key through the shared builder", () => {
  // Inlining the key in either route is what let the batch copy drift: it
  // dropped the trailing version, so the two never shared an entry and the
  // batch cohort outlived a sync.
  for (const route of [averageRoute, batchRoute]) {
    assert.match(route, /arenaAverageCacheKey\(/);
    assert.match(route, /arenaAverageCacheVersion\(\)/);
    assert.doesNotMatch(route, /JSON\.stringify\(\["arena"/);
    assert.doesNotMatch(route, /getArenaAverage\(/);
  }
  // Same mode, statistic, dimension, metric and unbounded range on both sides.
  assert.match(averageRoute, /arenaAverageCacheKey\(arenaMode, statistic, dimension, metric, ranges\.map\(\(range\) => range\.value\), cacheVersion\)/);
  assert.match(batchRoute, /arenaAverageCacheKey\(mode, statistic, "matches", "players", \[null, null, null, null\], cacheVersion\)/);
});

test("arena cohort invalid query stays 400 without cache interaction", async () => {
  const dynamic = await import("../lib/average-dynamic-cache.ts");
  dynamic.resetDynamicAverageCacheForTests();
  const arenaBranch = regularRoute.slice(
    regularRoute.indexOf("async function arenaCohortResponse"),
    regularRoute.indexOf("export async function GET"),
  );
  const invalidAt = arenaBranch.indexOf("Invalid Arena cohort query");
  const loadAt = arenaBranch.indexOf("loadDynamicAverage(");
  assert.ok(invalidAt !== -1);
  assert.ok(loadAt !== -1);
  assert.ok(invalidAt < loadAt);
  assert.match(arenaBranch, /error:\s*"Invalid Arena cohort query",[\s\S]*?\},\s*\{\s*status:\s*400\s*\}/);
  assert.match(arenaBranch, /outcome:\s*"invalid",\s*status:\s*400/);
  assert.doesNotMatch(arenaBranch, /outcome:\s*"invalid"[^}]*cache/);
  assert.doesNotMatch(arenaBranch, /outcome:\s*"invalid"[^}]*cohortMs/);
  // Invalid responses must not gain a cacheable directive.
  const invalidResponseSlice = arenaBranch.slice(0, loadAt);
  assert.doesNotMatch(invalidResponseSlice, /max-age=60/);

  // Drive the actual invalid route, with the same cache recorder used by the
  // valid-route tests. No key should even be requested, let alone computed.
  const recorder = await import("./fixtures/average-lru-recorder.mjs");
  const { GET } = await import("../app/api/average/cohort/route.ts");
  const { NextRequest } = await import("next/server");
  recorder.resetAverageLruRecorder();
  const invalid = await GET(new NextRequest("http://local/api/average/cohort?mode=arena&aid=12345&arenaMode=teamFight&statistic=invalid"));
  assert.equal(invalid.status, 400);
  assert.equal((await invalid.json()).error, "Invalid Arena cohort query");
  assert.doesNotMatch(invalid.headers.get("cache-control") ?? "", /max-age=[1-9]/);
  assert.deepEqual(recorder.requestedKeys, []);
  assert.deepEqual(recorder.computedKeys, []);

  // A subsequent valid cache load remains a miss.
  const { arenaCohortCacheKey } = await import("../lib/average-cache.ts");
  let calls = 0;
  const key = arenaCohortCacheKey(12345, "teamFight", "median", 0);
  const first = await dynamic.loadDynamicAverage(key, async () => {
    calls += 1;
    return { ok: true };
  });
  assert.equal(first.cache, "miss");
  assert.equal(calls, 1);
  dynamic.resetDynamicAverageCacheForTests();
});

test("regular and arena cohort successes carry private max-age while errors stay no-store", () => {
  const arenaBranch = regularRoute.slice(
    regularRoute.indexOf("async function arenaCohortResponse"),
    regularRoute.indexOf("export async function GET"),
  );
  const persistentBranch = regularRoute.slice(
    regularRoute.indexOf('if (rawMode === "regular" || rawMode === "pve")'),
    regularRoute.indexOf("  const dimension", regularRoute.indexOf('if (rawMode === "regular" || rawMode === "pve")')),
  );
  assert.match(arenaBranch, /headers: statisticsCacheHeaders\(loaded\)/);
  assert.match(persistentBranch, /headers: statisticsCacheHeaders\(loaded\)/);
  // 4xx/5xx paths keep no-store.
  assert.match(arenaBranch, /"Cache-Control":\s*"no-store"/);
  assert.match(persistentBranch, /"Cache-Control":\s*"no-store"/);
});

test("the Seasonal average route answers from the worker and throttles one client", async (t) => {
  // Driven for real. The route used to run PORTRAIT_CTE on the HTTP process, where
  // the 25s budget could not interrupt a synchronous scan and every other request
  // waited behind it; it now runs in the cohort child.
  const { DatabaseSync } = await import("node:sqlite");
  const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
  const { GET } = await import("../app/api/seasonal/average/route.ts");
  const { NextRequest } = await import("next/server");
  const seasonalEnv = {
    SEASONAL_ENABLED: "true",
    SEASONAL_CYCLE_ID: "s1",
    SEASONAL_STARTS_AT: new Date(Date.now() - 200 * 86_400_000).toISOString(),
    SEASONAL_UPSTREAM_CONTRACT: "game_mode",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/{mode}/{aid}.json",
  };
  const previousEnv = Object.fromEntries(
    Object.keys(process.env).filter((key) => key.startsWith("SEASONAL_")).map((key) => [key, process.env[key]]),
  );
  const previousPublications = process.env.AVERAGE_PUBLICATIONS_ENABLED;
  const db = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  // This disposable fixture checks route behavior, not crash durability.
  db.exec("PRAGMA synchronous = OFF");
  initializeSeasonalSchema(db);
  const now = Date.now();
  db.prepare("INSERT INTO season_cycles (mode,cycle_id,starts_at,enabled) VALUES ('seasonal','s1',?,1)")
    .run(now - 200 * 86_400_000);
  const profile = db.prepare(`INSERT INTO player_profiles (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,
    lifetime_pvp_hours,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at)
    VALUES ('seasonal','s1',?,'p',?,1,?,1000,?,0,50,50,100,20,1,1)`);
  const snapshot = db.prepare(`INSERT INTO progression_snapshots (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,
    captured_at,local_date,experience,total_raids,pmc_raids,scav_raids,survived,pmc_survived,deaths,pmc_deaths,pmc_kills,
    total_kills,killed_pmc,run_through,level,prestige,longest_win_streak,achv_count,achievements)
    VALUES ('seasonal','s1',?,?,?,?,'2026-01-01',1000,100,100,0,50,50,50,50,100,200,20,1,10,0,1,0,'[]')`);
  for (let aid = 1; aid <= 30; aid++) {
    const updated = now - 1_000;
    profile.run(aid, updated, aid * 10, aid * 2);
    snapshot.run(aid, updated, updated, updated);
  }
  db.close();
  Object.assign(process.env, seasonalEnv);
  process.env.AVERAGE_PUBLICATIONS_ENABLED = "false";
  const url = "http://local/api/seasonal/average?cycle=s1&dimension=hours&metric=players&statistic=trimmed_mean&period=all";
  const drive = (ip) => GET(new NextRequest(url, { headers: { "x-real-ip": ip } }));
  t.after(() => {
    for (const key of Object.keys(process.env)) {
      if (key.startsWith("SEASONAL_")) delete process.env[key];
    }
    Object.assign(process.env, previousEnv);
    if (previousPublications === undefined) delete process.env.AVERAGE_PUBLICATIONS_ENABLED;
    else process.env.AVERAGE_PUBLICATIONS_ENABLED = previousPublications;
  });

  // A cold range answers exactly what the in-process adapter produced.
  const first = await drive("198.51.100.7");
  assert.equal(first.status, 200);
  const body = await first.json();
  assert.equal(body.mode, "seasonal");
  assert.equal(body.total, 30);
  assert.equal(body.averages.n, 30);
  assert.equal(body.buckets.reduce((sum, bucket) => sum + bucket.n, 0), 30);
  assert.equal(first.headers.get("x-average-source"), "dynamic");

  // The limiter is per client, so one client's budget cannot throttle another.
  const other = await drive("198.51.100.8");
  assert.equal(other.status, 200);

  // The budget must cover steady 5 s retries and a full minute of 250 ms
  // slider updates, not just the initial page load.
  const limit = /bucket: "seasonal-average", max: (\d+)/.exec(seasonalAverageRoute);
  assert.ok(limit, "the Seasonal average route must declare its own limiter bucket");
  const max = Number(limit[1]);
  assert.ok(max >= 337, `page retries plus slider updates must fit, got max=${max}`);
  assert.equal(/getRateLimitHeaders\(getClientIp\(request\), RATE_LIMIT\)/.test(seasonalAverageRoute), true);

  // Spend the rest of one client's budget and confirm the next request is
  // refused. Filling the bucket directly keeps this to one more driven request
  // instead of sixty.
  const { checkRateLimit } = await import("../lib/rate-limiter.ts");
  for (let spent = 0; spent < max; spent += 1) {
    checkRateLimit("198.51.100.20", { bucket: "seasonal-average", max });
  }
  const throttled = await drive("198.51.100.20");
  assert.equal(throttled.status, 429);
  assert.deepEqual(await throttled.json(), { error: "Rate limit exceeded" });
  // The published answer is `public, max-age=...`, so a 429 without no-store can
  // be stored by a shared cache and replayed to every other client (#219).
  assert.equal(throttled.headers.get("cache-control"), "no-store");
  // Another client is unaffected: the budget is per bucket and IP.
  assert.equal((await drive("198.51.100.21")).status, 200);

  await t.test("a page survives repeated 503s and slider updates, then recovers", async (t) => {
    const { CohortComputeWorker } = await import("../lib/cohort-worker.ts");
    const { ComputeUnavailableError } = await import("../lib/compute-worker.ts");
    const client = await import("../lib/client-average-request.ts");
    const realComputeObserved = CohortComputeWorker.prototype.computeObserved;
    let unavailable = true;
    t.mock.method(CohortComputeWorker.prototype, "computeObserved", function (jobs, observe) {
      return unavailable
        ? Promise.reject(new ComputeUnavailableError("Comparison cohort queue is full"))
        : realComputeObserved.call(this, jobs, observe);
    });

    // Only the browser retry waits use fake timers; worker deadlines keep their
    // real clock. Advance Date.now for the real rolling-window rate limiter.
    let clock = now;
    let nextTimer = 0;
    const timers = new Map();
    const browser = {
      setTimeout(callback, delay) {
        const id = ++nextTimer;
        timers.set(id, { callback, due: clock + delay });
        return id;
      },
      clearTimeout(id) { timers.delete(id); },
    };
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    Object.defineProperty(globalThis, "window", { configurable: true, value: browser });
    t.mock.method(Date, "now", () => clock);
    client.resetAverageResponseCacheForTests();
    t.after(() => {
      client.resetAverageResponseCacheForTests();
      if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
      else delete globalThis.window;
    });
    const ip = "198.51.100.22";
    const statuses = [];
    t.mock.method(globalThis, "fetch", async (requestUrl) => {
      const response = await GET(new NextRequest(new URL(requestUrl, "http://local"), {
        headers: { "x-real-ip": ip },
      }));
      statuses.push(response.status);
      return response;
    });
    const requestUrl = (metric, dimension = "pmc_raids", range = "") =>
      `/api/seasonal/average?cycle=s1&dimension=${dimension}&metric=${metric}&statistic=median&period=all${range}`;
    const overlayMetrics = ["kd_ratio", "survival_rate", "kills_per_raid", "total_kills", "deaths", "total_raids"];
    // Distinct baseline and selected-range URLs avoid relying on client dedup.
    const urls = [
      ...overlayMetrics.map((metric) => requestUrl(metric)),
      requestUrl("kd_ratio", "hours"),
      requestUrl("kd_ratio", "hours", "&min=10&max=300"),
    ];
    const controller = new AbortController();
    t.after(() => controller.abort());
    const failures = [];
    const pending = urls.map((url) => client.loadAverageJson(url, {
      retryUnavailable: true, signal: controller.signal,
    }).catch((error) => { failures.push(error); return null; }));
    // Header prefetch is best effort and does not retry failed responses.
    assert.equal((await fetch(requestUrl("players", "hours"))).status, 503);
    const flush = () => new Promise((resolve) => setImmediate(resolve));
    const fireDueTimers = () => {
      for (const [id, timer] of timers) {
        if (timer.due <= clock) { timers.delete(id); timer.callback(); }
      }
    };
    await flush();
    let sliderController;
    for (let elapsed = 250; elapsed <= 120_000; elapsed += 250) {
      clock = now + elapsed;
      fireDueTimers();
      sliderController?.abort();
      sliderController = new AbortController();
      // Each debounce tick replaces the prior range, including its retry wait.
      void client.loadAverageJson(requestUrl("players", "hours", `&min=${elapsed / 250}&max=1000`), {
        retryUnavailable: true, signal: sliderController.signal,
      }).catch((error) => {
        if (error.name !== "AbortError") failures.push(error);
      });
      await flush();
      assert.deepEqual(failures, [], `page failed after ${elapsed} ms`);
    }
    sliderController.abort();
    assert.ok(statuses.length >= 670, "two minutes exercise retries and slider load across window expiry");
    assert.ok(statuses.every((status) => status === 503), "warm-up must never turn into terminal 429");

    unavailable = false;
    clock += 5_000;
    fireDueTimers();
    const recovered = await Promise.all(pending);
    assert.deepEqual(failures, []);
    assert.equal(recovered.length, 8);
    for (const body of recovered) {
      assert.equal(body.mode, "seasonal");
      assert.equal(body.total, 30);
      assert.ok(body.buckets.length > 0);
    }
    assert.equal(statuses.filter((status) => status === 200).length, 8);
  });
});

test("every Seasonal average branch reports request timing", () => {
  // `timing.finish()` is the only caller of `recordRequestEvent`, so a branch that
  // skips it is invisible in admin.health. Both sibling routes finish on every
  // return; this one skipped six of them.
  const handler = seasonalAverageRoute.slice(seasonalAverageRoute.indexOf("export async function GET"));
  const returns = handler.match(/return NextResponse\.json\(/g) ?? [];
  const finishes = handler.match(/timing\.finish\(/g) ?? [];
  assert.equal(returns.length, finishes.length,
    `every early return must finish timing (${returns.length} returns, ${finishes.length} finishes)`);
  // The 400 branches use the same vocabulary as the sibling cohort routes.
  assert.equal(
    (handler.match(/outcome: "invalid", status: 400/g) ?? []).length, 5);
  assert.match(handler, /outcome: "not_found", status: 404/);
});

test("persistent exact PMC kills average includes known zeros and skips missing counters", async () => {
  const { getStore, getArenaBackend } = await import("../lib/db.ts");
  const backend = await getArenaBackend();
  assert.ok(backend);
  const now = Date.now();
  for (const mode of ["regular", "pve"]) {
    const table = mode === "regular" ? "players" : "mode_players";
    const insert = backend.db.prepare(`INSERT INTO ${table} (
      ${mode === "pve" ? "mode, stats_json," : ""} aid, hours, pmc_raids, pvp_stats_known,
      pvp_stats_version, pmc_killed_pmc, profile_updated_at, fetched_at
    ) VALUES (${mode === "pve" ? "'pve', '{}'," : ""} ?, 100, 20, 1, ?, ?, ?, ?)`);
    backend.db.exec("BEGIN");
    try {
      for (let i = 0; i < 22; i++) insert.run(800_000 + i, i < 20 ? 1 : i === 20 ? 0 : 2, i < 10 ? 0 : i < 20 ? 20 : 999, now, now);
      backend.db.exec("COMMIT");
    } catch (error) { backend.db.exec("ROLLBACK"); throw error; }
    const store = await getStore(mode);
    const matched = await store.cohort2d(100, 20, 999_999, "hours", "trimmed_mean", "all");
    assert.equal(matched.strategy, "matched");
    assert.equal(matched.n, 22);
    assert.deepEqual(matched.averages.killed_pmc_per_raid, { value: 0.5, count: 20 });
    const population = await store.cohort2d(1000, 200, 999_999, "hours", "trimmed_mean", "all");
    assert.equal(population.strategy, "population");
    assert.deepEqual(population.averages.killed_pmc_per_raid, { value: 0.5, count: 20 });
    backend.db.prepare(`UPDATE ${table} SET pmc_killed_pmc = 0 WHERE aid BETWEEN 800000 AND 800019`).run();
    const zeros = await store.cohort2d(100, 20, 999_999, "hours", "median", "all");
    assert.deepEqual(zeros.averages.killed_pmc_per_raid, { value: 0, count: 20 });
    backend.db.prepare(`UPDATE ${table} SET pmc_killed_pmc = NULL WHERE aid BETWEEN 800000 AND 800019`).run();
    const missing = await store.cohort2d(100, 20, 999_999, "hours", "trimmed_mean", "all");
    assert.deepEqual(missing.averages.killed_pmc_per_raid, { value: null, count: 0 });
  }
});

test("Arena and Seasonal cohort envelopes expose exact percentile capability", () => {
  const arenaBranch = regularRoute.slice(
    regularRoute.indexOf("async function arenaCohortResponse"),
    regularRoute.indexOf("export async function GET"),
  );
  assert.match(arenaBranch, /const identity = \{ aid, mode: "arena" as const, cycleId, arenaMode \}/);
  assert.match(arenaBranch, /if \(!cohort\)[\s\S]*?identity,\s*percentiles: null/);
  assert.match(arenaBranch, /catch \(error\)[\s\S]*?identity,\s*percentiles: null/);
  assert.match(arenaBranch, /schemaVersion: ARENA_PARSER_VERSION,\s*identity,\s*percentiles: null/);
  assert.match(seasonalRoute, /\.\.\.lookup\.result, percentiles: null, statistic, period/);
});

test("progression averages serve publications without entering a saturated cohort queue", async (t) => {
  const previousEnabled = process.env.AVERAGE_PUBLICATIONS_ENABLED;
  const previousEnvironment = process.env.NODE_ENV;
  const previousPath = process.env.PROGRESSION_SQLITE_PATH;
  process.env.PROGRESSION_SQLITE_PATH = join(sqliteDirectory, "published-progression.db");
  process.env.AVERAGE_PUBLICATIONS_ENABLED = "false";
  process.env.NODE_ENV = "test";
  t.after(() => {
    if (previousPath === undefined) delete process.env.PROGRESSION_SQLITE_PATH;
    else process.env.PROGRESSION_SQLITE_PATH = previousPath;
    if (previousEnabled === undefined) delete process.env.AVERAGE_PUBLICATIONS_ENABLED;
    else process.env.AVERAGE_PUBLICATIONS_ENABLED = previousEnabled;
    if (previousEnvironment === undefined) delete process.env.NODE_ENV;
    else process.env.NODE_ENV = previousEnvironment;
  });
  const { GET } = await import("../app/api/progression/average/route.ts");
  const { CohortComputeWorker } = await import("../lib/cohort-worker.ts");
  const { DatabaseSync } = await import("node:sqlite");
  const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
  const { materializeSqlitePopulationSnapshot } = await import("../lib/seasonal/progression-db.ts");
  t.mock.method(console, "warn", () => {});
  const enqueue = t.mock.method(CohortComputeWorker.prototype, "computeObserved", () => { throw new Error("queue full"); });
  const db = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  t.after(() => db.close());
  initializeSeasonalSchema(db);
  for (const mode of ["regular", "pve"]) {
    const request = () => GET(new Request(`http://local/api/progression/average?mode=${mode}`));
    const warming = await request();
    assert.equal(warming.status, 503);
    assert.equal(warming.headers.get("Retry-After"), "5");
    assert.equal(warming.headers.get("Cache-Control"), "no-store");
    const now = Date.now();
    materializeSqlitePopulationSnapshot(db, mode, "persistent", now);
    const ready = await request();
    assert.equal(ready.status, 200);
    assert.equal((await ready.json()).mode, mode);
    assert.equal(ready.headers.get("X-Statistics-Stale"), "0");
    // A failed refresh retains the same published generation, even after expiry.
    db.prepare("UPDATE progression_population_generations SET generated_at = ? WHERE mode = ?").run(now - 7 * 3600_000, mode);
    const stale = await request();
    assert.equal(stale.status, 200);
    assert.equal(stale.headers.get("X-Average-Stale"), "1");
    assert.equal(stale.headers.get("X-Statistics-Stale"), "0", "scheduled publication age must not trigger rapid polling");
  }
  assert.equal(enqueue.mock.callCount(), 0);
  assert.equal((await GET(new Request("http://local/api/progression/average?mode=arena"))).status, 400);
});
