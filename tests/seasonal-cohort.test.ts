/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- node:sqlite types are not present in the project's Node 20 type package.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";

import { ensureSeasonalCohortIndex, initializeSeasonalSchema } from "../lib/seasonal/storage.ts";

const directory = mkdtempSync(join(tmpdir(), "seasonal-cohort-"));
const databasePath = join(directory, "progression.db");
const previousPath = process.env.PROGRESSION_SQLITE_PATH;
process.env.PROGRESSION_SQLITE_PATH = databasePath;

async function refreshedCohort(input) {
  const { querySeasonalComparisonCohort } = await import("../lib/seasonal/comparison-cohort.ts");
  let lookup = await querySeasonalComparisonCohort(input);
  const deadline = Date.now() + 20_000;
  while (lookup.stale && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 20));
    lookup = await querySeasonalComparisonCohort(input);
  }
  assert.equal(lookup.stale, false, "the new revision must replace the retained cohort");
  return lookup;
}

test.after(() => {
  if (previousPath === undefined) delete process.env.PROGRESSION_SQLITE_PATH;
  else process.env.PROGRESSION_SQLITE_PATH = previousPath;
  // Both tests share one file: the cohort module keeps a single SQLite adapter.
  try { rmSync(directory, { recursive: true, force: true }); } catch { /* SQLite may retain the adapter briefly. */ }
});

test("collector installs the covering index once without requiring foreground migrations", () => {
  const db = new DatabaseSync(":memory:");
  try {
    initializeSeasonalSchema(db);
    const version = () => db.prepare("PRAGMA schema_version").get().schema_version;
    const before = version();
    ensureSeasonalCohortIndex(db);
    assert.equal(version(), before + 1);
    ensureSeasonalCohortIndex(db);
    assert.equal(version(), before + 1);
    const plan = db.prepare(`EXPLAIN QUERY PLAN SELECT lifetime_pvp_hours, pmc_raids, deaths,
      total_kills, pmc_deaths, killed_pmc, total_raids, pvp_stats_version, pmc_killed_pmc,
      pmc_survived, longest_win_streak, level FROM player_profiles
      WHERE mode='seasonal' AND cycle_id=? AND confirmed_banned=0 AND lifetime_pvp_hours>0
      AND pmc_raids>0 AND aid!=? AND profile_updated_at>=?
      AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=player_profiles.aid)`);
    assert.match(plan.all("test", 1, 0).map(row => row.detail).join(" "),
      /COVERING INDEX idx_player_profiles_seasonal_metrics/);
  } finally { db.close(); }
});

test("PMC kills per raid uses exact kills in the shared matched and population groups, including recorded zeros", async () => {
  const db = new DatabaseSync(databasePath);
  initializeSeasonalSchema(db);
  const insert = db.prepare(`INSERT INTO player_profiles (
    mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, lifetime_pvp_hours,
    experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
    pmc_killed_pmc, pvp_stats_version, first_seen_at, last_seen_at
  ) VALUES ('seasonal', 'exact-kills', ?, 'peer', 1000, 1000, ?, 100, ?, 0, 10, 10, 200, ?, ?, ?, 1000, 1000)`);
  db.exec("BEGIN");
  try {
    insert.run(1001, 100, 20, 9000, 9000, 1); // target must never contribute to its own mean
    for (let i = 0; i < 20; i++) insert.run(1002 + i, 100, 20, 999, i < 10 ? 0 : 20, 1);
    insert.run(1022, 100, 20, 9000, 9000, 0);
    insert.run(1023, 100, 20, 9000, 9000, 2);
    insert.run(1030, 100, 20, 9000, 9000, 1);
    insert.run(1031, 100, 20, 9000, 9000, 1);
    insert.run(1032, 100, 0, 9000, 9000, 1);
    insert.run(1033, 100, 20, 9000, null, 1);
    db.exec("UPDATE player_profiles SET confirmed_banned = 1 WHERE aid = 1030");
    db.exec("INSERT INTO excluded_players (aid, reason, created_at) VALUES (1031, 'test', 1000)");
    insert.run(1050, 1000, 200, 9000, null, 0);
    db.exec("COMMIT");
  } catch (error) { db.exec("ROLLBACK"); throw error; }
  db.close();
  const { querySeasonalComparisonCohort } = await import("../lib/seasonal/comparison-cohort.ts");
  const matched = await querySeasonalComparisonCohort({ aid: 1001, cycleId: "exact-kills" });
  assert.equal(matched.result.strategy, "matched");
  assert.equal(matched.result.n, 23);
  assert.deepEqual(matched.result.averages.killed_pmc_per_raid, { value: 0.5, count: 20 });
  // Remove the original target before checking population fallback: its 450 kills/raid is an outlier.
  const edit = new DatabaseSync(databasePath);
  edit.prepare("UPDATE player_profiles SET pvp_stats_version = 0 WHERE cycle_id = 'exact-kills' AND aid = 1001").run();
  edit.close();
  const population = await querySeasonalComparisonCohort({ aid: 1050, cycleId: "exact-kills" });
  assert.equal(population.result.strategy, "population");
  assert.deepEqual(population.result.averages.killed_pmc_per_raid, { value: 0.5, count: 20 });
  const zeros = new DatabaseSync(databasePath);
  zeros.prepare("UPDATE player_profiles SET pmc_killed_pmc = 0 WHERE cycle_id = 'exact-kills' AND aid BETWEEN 1002 AND 1021").run();
  zeros.close();
  const zeroAverage = await querySeasonalComparisonCohort({ aid: 1050, cycleId: "exact-kills", revision: "zeros" });
  assert.equal(zeroAverage.stale, true);
  assert.deepEqual(zeroAverage.result.averages.killed_pmc_per_raid, { value: 0.5, count: 20 });
  const refreshedZeros = await refreshedCohort({ aid: 1050, cycleId: "exact-kills", revision: "zeros" });
  assert.deepEqual(refreshedZeros.result.averages.killed_pmc_per_raid, { value: 0, count: 20 });
});

test("Seasonal cohort reads the latest snapshot only from the requested cycle", async () => {
  const db = new DatabaseSync(databasePath);
  initializeSeasonalSchema(db);
const profile = db.prepare(`INSERT INTO player_profiles (
    mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, lifetime_pvp_hours,
    experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
    total_raids, survived, deaths, total_kills, longest_win_streak, level,
    first_seen_at, last_seen_at
  ) VALUES ('seasonal', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(mode, cycle_id, aid) DO UPDATE SET
      nickname = excluded.nickname,
      profile_updated_at = excluded.profile_updated_at,
      last_access_at = excluded.last_access_at,
      lifetime_pvp_hours = excluded.lifetime_pvp_hours,
      experience = excluded.experience,
      pmc_raids = excluded.pmc_raids,
      scav_raids = excluded.scav_raids,
      pmc_survived = excluded.pmc_survived,
      pmc_deaths = excluded.pmc_deaths,
      pmc_kills = excluded.pmc_kills,
      killed_pmc = excluded.killed_pmc,
      total_raids = excluded.total_raids,
      survived = excluded.survived,
      deaths = excluded.deaths,
      total_kills = excluded.total_kills,
      longest_win_streak = excluded.longest_win_streak,
      level = excluded.level,
      last_seen_at = excluded.last_seen_at`);
  const snapshot = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date,
    experience, total_raids, pmc_raids, scav_raids, survived, pmc_survived, deaths,
    pmc_deaths, pmc_kills, total_kills, killed_pmc, run_through, level, prestige,
    longest_win_streak, achv_count, achievements
  ) VALUES ('seasonal', ?, ?, ?, ?, ?, '2026-01-01', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`);

  const add = (cycle: string, aid: number, updated: number, hours: number, raids: number) => {
    profile.run(cycle, aid, `p-${cycle}-${aid}`, updated, updated, hours, 100,
      raids, 0, 1, 1, 1, raids, raids, raids, raids, raids, 5, 10, updated, updated);
    snapshot.run(cycle, aid, updated, updated, updated, 100, raids, raids, 0,
      raids, 1, raids, 1, 1, raids, raids, 0, null, 10, 1, 5, "[]");
  };

  // The target has an older and a newer snapshot in cycle-a.
  add("cycle-a", 1, 1_000, 100, 5);
  add("cycle-a", 1, 2_000, 100, 20);
  for (let aid = 2; aid <= 21; aid += 1) add("cycle-a", aid, 2_000 + aid, 100, 20);
  // Banned targets can compare themselves, but banned peers must not join the group.
  add("cycle-a", 42, 2_042, 100, 20);
  db.exec("UPDATE player_profiles SET confirmed_banned = 1 WHERE cycle_id = 'cycle-a' AND aid IN (1, 42)");
  add("cycle-a", 50, 2_050, 100, 5);
  for (let aid = 60; aid <= 64; aid += 1) add("cycle-a", aid, 2_060 + aid, 1_000, 100);
  add("cycle-a", 65, 2_065, 100, 20);
  db.prepare("INSERT INTO excluded_players (aid, reason, created_at) VALUES (65, 'admin_manual', 10_000)").run();

  // Same account and same-looking cohort in another cycle must not leak in.
  add("cycle-b", 1, 9_000, 900, 90);
  for (let aid = 22; aid <= 41; aid += 1) add("cycle-b", aid, 9_000 + aid, 100, 20);
  add("cycle-a", 70, 500_000_000_000, 100, 5);
  for (let aid = 80; aid <= 84; aid += 1) {
    add("cycle-a", aid, 500_000_000_000 + aid, 1_000, 100);
  }
  add("cycle-a", 90, 500_000_000_090, 0, 5);
  add("cycle-a", 91, 500_000_000_091, null, 5);
  db.close();

  const { querySeasonalComparisonCohort } = await import("../lib/seasonal/comparison-cohort.ts");
  const lookup = await querySeasonalComparisonCohort({
    aid: 1,
    cycleId: "cycle-a",
    now: 10_000,
  });
  assert.equal(lookup.available, true);
  assert.equal(lookup.cache, "miss");
  assert.ok(lookup.result);
  assert.deepEqual(lookup.result.identity, { aid: 1, mode: "seasonal", cycleId: "cycle-a" });
  assert.equal(lookup.result.axes.hours.center, 100);
  assert.equal(lookup.result.axes.pmcRaids.center, 20);
  assert.equal(lookup.result.percent, 10);
  assert.equal(lookup.result.strategy, "matched");
  assert.equal(lookup.result.n, 20);
  assert.deepEqual(lookup.result.actualRanges, {
    hours: { min: 100, max: 100 },
    pmcRaids: { min: 20, max: 20 },
    raids: { min: 20, max: 20 },
  });
  assert.equal(lookup.result.ranges.hours.percent, 10);
  assert.equal(lookup.result.ranges.pmcRaids.percent, 10);
  assert.deepEqual(lookup.result.averages.kd_ratio, { value: 1, count: 20 });
  assert.deepEqual(lookup.result.averages.pmc_survival_rate, { value: 5, count: 20 });

  const median = await querySeasonalComparisonCohort({
    aid: 1,
    cycleId: "cycle-a",
    statistic: "median",
    now: 10_000,
  });
  assert.equal(median.result?.averages.kd_ratio.value, 1);
  const cachedMedian = await querySeasonalComparisonCohort({
    aid: 1,
    cycleId: "cycle-a",
    statistic: "median",
    now: 10_000,
  });
  assert.equal(cachedMedian.cache, "hit");

  // A manual refresh returns the retained cohort while the new revision computes.
  const revisedMedian = await querySeasonalComparisonCohort({
    aid: 1, cycleId: "cycle-a", statistic: "median", now: 10_000, revision: "refresh-1",
  });
  assert.equal(revisedMedian.cache, "hit");
  assert.equal(revisedMedian.stale, true);
  assert.deepEqual(revisedMedian.result, median.result);
  const repeatedRevision = await refreshedCohort({
    aid: 1, cycleId: "cycle-a", statistic: "median", now: 10_000, revision: "refresh-1",
  });
  assert.equal(repeatedRevision.cache, "hit");

  const fallback = await querySeasonalComparisonCohort({
    aid: 50,
    cycleId: "cycle-a",
    now: 10_000,
  });
  assert.ok(fallback.result);
  assert.equal(fallback.result.percent, 30);
  assert.equal(fallback.result.n, 31);
  assert.equal(fallback.result.strategy, "population");
  assert.equal(fallback.result.required, 20);
  assert.equal(fallback.result.quality, "sufficient");
  assert.equal(fallback.result.reason, null);
  assert.deepEqual(fallback.result.actualRanges, {
    hours: { min: 100, max: 1_000 },
    pmcRaids: { min: 5, max: 100 },
    raids: { min: 5, max: 100 },
  });
  assert.deepEqual(fallback.result.averages.kd_ratio, { value: 1, count: 31 });

  const freshWindow = await querySeasonalComparisonCohort({
    aid: 70,
    cycleId: "cycle-a",
    period: "90d",
    now: 500_000_000_000,
  });
  assert.ok(freshWindow.result);
  assert.equal(freshWindow.result.n, 5);
  assert.equal(freshWindow.result.strategy, "population");
  assert.equal(freshWindow.result.required, 20);
  assert.equal(freshWindow.result.quality, "sufficient");
  assert.equal(freshWindow.result.reason, null);

  const zeroHours = await querySeasonalComparisonCohort({
    aid: 90,
    cycleId: "cycle-a",
    now: 500_000_000_000,
  });
  assert.ok(zeroHours.result);
  assert.equal(zeroHours.result.strategy, "matched");
  assert.equal(zeroHours.result.reason, "no_activity");
  assert.equal(zeroHours.result.n, 0);

  const missingHours = await querySeasonalComparisonCohort({
    aid: 91,
    cycleId: "cycle-a",
    now: 500_000_000_000,
  });
  assert.equal(missingHours.result, null);
});

test("Seasonal cohort K/D skips profiles whose deaths column is NULL", async () => {
  const db = new DatabaseSync(databasePath);
  initializeSeasonalSchema(db);
  const insert = db.prepare(`INSERT INTO player_profiles (
    mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, lifetime_pvp_hours,
    experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
    total_raids, survived, deaths, total_kills, longest_win_streak, level,
    first_seen_at, last_seen_at
  ) VALUES ('seasonal', 'cycle-null-deaths', ?, ?, ?, ?, ?, 100, ?, 0, 1, 1, ?, ?, ?, ?, ?, ?, 5, 10, ?, ?)`);
  const add = (aid, updated, deaths, totalKills) => {
    insert.run(aid, `p-${aid}`, updated, updated, 100, 20, 100, 20, 20, 20, deaths, totalKills, updated, updated);
  };
  // Target, plus a peer whose ratio is computable.
  add(1, 3_000, 40, 560);
  add(2, 3_001, 100, 100);
  // Third peer sits in the state this fix repairs: total kills known, Scav
  // deaths unknown. `deaths > 0` is NULL there, so the ratio has to stay unknown
  // instead of falling back to total_kills and dragging 560 into the mean.
  add(3, 3_002, null, 560);
  db.close();

  const { querySeasonalComparisonCohort } = await import("../lib/seasonal/comparison-cohort.ts");
  const lookup = await querySeasonalComparisonCohort({
    aid: 1,
    cycleId: "cycle-null-deaths",
    now: 4_000,
  });
  assert.ok(lookup.result);
  // Both peers are in the cohort, so only the K/D metric can drop the third.
  assert.equal(lookup.result.n, 2);
  assert.deepEqual(lookup.result.averages.kd_ratio, { value: 1, count: 1 });
});
