import assert from "node:assert/strict";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { mkdtempSync, unlinkSync, rmdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { initializeSeasonalSchema } from "../lib/seasonal/storage.ts";
import { assembleProgressionTimeline, materializeSqlitePopulationSnapshot, readPublishedSeasonalAchievementBaseline } from "../lib/seasonal/progression-db.ts";
import { buildProgressionMetricSeries, buildProgressionPopulationMetric, type DailyRow } from "../lib/seasonal/progression.ts";
import { PLAYTIME_RANGES } from "../lib/playtime-brackets.ts";
import { buildPublishedProgressionAverage, readPublishedProgressionAverage } from "../lib/seasonal/progression-average-publication.ts";
import { buildSeasonalAverageSeries, progressionDailySql, PROGRESSION_KINDS } from "../lib/seasonal/progression.ts";

test("streamed population matches adaptive windows, repeated players, ties and every playtime band", () => {
  const rows: DailyRow[] = [];
  for (let bucket = 10; bucket <= 1210; bucket += 10) {
    if (bucket > 250 && bucket < 710) continue;
    for (let aid = 1; aid <= (bucket <= 30 ? 250 : 25); aid++) {
      for (let version = 1; version <= 2; version++) rows.push({
        aid, point_id: aid * 100 + version, raid_bucket: bucket, pmc_raids: bucket - 1,
        value: aid * version, local_date: "2026-10-11", freshness_at: bucket + version,
        observed_at: bucket + version, lifetime_hours: aid % 9 === 0 ? null : aid * 37,
        confidence: version / 2, series_id: 1, level: aid % 60,
      });
    }
  }
  const identity = { mode: "regular" as const, cycleId: "persistent", aid: -1 };
  for (const metric of ["xp", "xp_per_day"] as const) {
    const actual = buildProgressionPopulationMetric(rows.values(), metric, PLAYTIME_RANGES);
    const expected = buildProgressionMetricSeries(rows, identity, metric);
    assert.deepEqual(actual.overall, expected.overall);
    assert.equal(actual.freshnessAt, expected.freshnessAt);
    const kind = metric === "xp" ? "cumulative" : "tempo";
    const legacy = buildSeasonalAverageSeries(rows, 0, kind, []);
    assert.deepEqual(buildProgressionPopulationMetric(rows.values(), metric, [], `${kind}:overall`).overall, legacy.overall);
    for (const [i, range] of PLAYTIME_RANGES.entries()) {
      const scoped = rows.filter(row => row.lifetime_hours != null && row.lifetime_hours >= range.min &&
        (range.max == null || row.lifetime_hours < range.max));
      assert.deepEqual(actual.byHours[i].points, buildProgressionMetricSeries(scoped, identity, metric).overall);
    }
  }
});

function seed(db: DatabaseSync, mode = "regular", cycleId = "persistent") {
  const profile = db.prepare(`INSERT INTO player_profiles (
    mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, lifetime_pvp_hours,
    experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
    first_seen_at, last_seen_at
  ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?, ?)`);
  const snapshot = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date,
    nickname, experience, pmc_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
    longest_win_streak, prestige
  ) VALUES (?, ?, ?, ?, ?, ?, '2026-08-12', ?, ?, ?, ?, ?, ?, ?, 2, 0)`);
  for (let aid = 1; aid <= 105; aid += 1) {
    profile.run(mode, cycleId, aid, `p${aid}`, aid, aid, 100, aid * 1_000, 10, 5, 5, 20, 5, aid, aid);
    snapshot.run(mode, cycleId, aid, aid, aid, aid, `p${aid}`, aid * 1_000, 10, 5, 5, 20, 5);
  }
  const point = db.prepare("SELECT id FROM progression_snapshots WHERE mode = ? AND cycle_id = ? AND aid = 1").get(mode, cycleId)!.id;
  db.prepare(`INSERT INTO progression_intervals (
    mode, cycle_id, aid, from_snapshot_id, to_snapshot_id, ended_at, local_date, elapsed_days,
    status, experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc, confidence
  ) VALUES (?, ?, 1, ?, ?, 100, '2026-08-12', 1, 'valid', 1000, 10, 0, 5, 5, 20, 5, 1)`)
    .run(mode, cycleId, point, point);
}

test("SQLite population publication is atomic and preserves the last good generation", () => {
  const db = new DatabaseSync(":memory:");
  initializeSeasonalSchema(db);
  seed(db);
  db.prepare(`UPDATE progression_snapshots
    SET achievements = '[{"id":"seasonal-ach","unlockedAt":100}]'`).run();
  const first = materializeSqlitePopulationSnapshot(db, "regular", "persistent", 100);
  assert.equal(first.generation, 100);
  const payload = JSON.parse(String(db.prepare("SELECT payload FROM progression_population_generations").get()!.payload));
  assert.equal(Object.keys(payload.metrics).length, 10);
  assert.ok(payload.metrics.xp.overall.length > 0);
  assert.equal(payload.metrics.xp.byHours.length, 8);
  assert.equal(payload.riskBaselines.length, 8);
  assert.equal(payload.riskBaselines.find((band: { min: number }) => band.min === 100).baseline.n, 105);
  assert.equal(payload.riskBaselines.find((band: { min: number }) => band.min === 100).baseline.metrics.pmc_kd_ratio.mean, 1);
  assert.equal(payload.achievementBaseline.achievements[0].stdHours, 0);
  assert.equal(payload.progressionPercentiles["2026-08-12"].pmcRaidsPerDay.length, 101);
  assert.deepEqual(readPublishedProgressionAverage(db, "regular", "persistent", 100)?.value, payload.average);

  db.exec(`CREATE TRIGGER reject_population_publish BEFORE UPDATE ON progression_population_current
    BEGIN SELECT RAISE(ABORT, 'publish failed'); END`);
  assert.throws(() => materializeSqlitePopulationSnapshot(db, "regular", "persistent", 101), /publish failed/);
  assert.equal(db.prepare("SELECT generation FROM progression_population_current").get()!.generation, 100);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_population_generations").get()!.n, 1);
  assert.deepEqual(readPublishedProgressionAverage(db, "regular", "persistent", 101)?.value, payload.average);
});

test("published averages preserve all three legacy series and keep modes and cycles isolated", () => {
  const db = new DatabaseSync(":memory:");
  try {
    initializeSeasonalSchema(db);
    for (const [mode, cycleId] of [["regular", "persistent"], ["pve", "persistent"], ["seasonal", "s1"]] as const) {
      seed(db, mode, cycleId);
      db.prepare(`INSERT INTO progression_intervals (
        mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,
        experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence)
        SELECT mode,cycle_id,aid,id,id,100,'2026-08-12',1,'valid',1000,10,0,5,5,20,5,1
        FROM progression_snapshots WHERE mode = ? AND cycle_id = ? AND aid > 1`).run(mode, cycleId);
      db.prepare(`UPDATE progression_intervals SET tempo_score = 75, form_score = 125, score_sample_n = 20
        WHERE mode = ? AND cycle_id = ?`).run(mode, cycleId);
      if (mode === "seasonal") db.prepare(`INSERT INTO season_cycles (mode,cycle_id,starts_at,enabled) VALUES ('seasonal','s1',1,1)`).run();
      const value = buildPublishedProgressionAverage(db, mode, cycleId, 100);
      assert.ok(value);
      assert.equal(value.mode, mode);
      assert.equal(value.series.tempo.overall[0].value, 75);
      assert.equal(value.series.form.overall[0].value, 125);
      for (const kind of PROGRESSION_KINDS) {
        const rows = db.prepare(progressionDailySql(kind)).all(mode, cycleId, mode, cycleId, -1) as unknown as DailyRow[];
        assert.deepEqual(value.series[kind], buildSeasonalAverageSeries(rows, 1, kind, []));
      }
      materializeSqlitePopulationSnapshot(db, mode, cycleId, 100);
      assert.deepEqual(readPublishedProgressionAverage(db, mode, cycleId, 100)?.value, value);
      assert.equal(readPublishedProgressionAverage(db, mode, cycleId, 7 * 3600_000)?.stale, true);
    }
    assert.equal(readPublishedProgressionAverage(db, "seasonal", "s2"), null);
    assert.equal(buildPublishedProgressionAverage(db, "seasonal", "s2", 100), null);
  } finally { db.close(); }
});

test("a recent population from the previous release gains averages on the next publisher run", async () => {
  const { materializeDuePopulations } = await import("../scripts/materialize-progression-population.mjs");
  const db = new DatabaseSync(":memory:");
  try {
    initializeSeasonalSchema(db);
    seed(db);
    materializeSqlitePopulationSnapshot(db, "regular", "persistent", 100);
    db.exec("UPDATE progression_population_generations SET payload = json_remove(payload, '$.average')");
    assert.equal(readPublishedProgressionAverage(db, "regular", "persistent", 101), null);
    const options = { now: 101, refresh: () => undefined };
    const result = await materializeDuePopulations(db, [{ mode: "regular", cycleId: "persistent" }], options);
    assert.equal(result.errors.length, 0);
    assert.equal(result.published.length, 1);
    assert.equal(readPublishedProgressionAverage(db, "regular", "persistent", 101)?.generatedAt, 101);
    const skipped = await materializeDuePopulations(db, [{ mode: "regular", cycleId: "persistent" }], { now: 102 });
    assert.equal(skipped.published.length, 0);
  } finally { db.close(); }
});

test("personal revisions change only for timeline-relevant updates of that identity", () => {
  const db = new DatabaseSync(":memory:");
  initializeSeasonalSchema(db);
  seed(db);
  const revision = (aid: number) => Number(db.prepare(`SELECT revision FROM progression_personal_revisions
    WHERE mode = 'regular' AND cycle_id = 'persistent' AND aid = ?`).get(aid)!.revision);
  const targetBefore = revision(1);
  const foreignBefore = revision(2);
  db.prepare(`UPDATE progression_snapshots SET stats_json = '{"enriched":true}'
    WHERE mode = 'regular' AND cycle_id = 'persistent' AND aid = 1`).run();
  assert.equal(revision(1), targetBefore + 1);
  assert.equal(revision(2), foreignBefore);
  const enriched = revision(1);
  db.prepare(`UPDATE player_profiles SET last_access_at = last_access_at + 1
    WHERE mode = 'regular' AND cycle_id = 'persistent' AND aid = 1`).run();
  assert.equal(revision(1), enriched, "access-only updates do not invalidate timeline content");
  db.prepare(`UPDATE player_profiles SET lifetime_pvp_hours = lifetime_pvp_hours + 1
    WHERE mode = 'regular' AND cycle_id = 'persistent' AND aid = 1`).run();
  assert.equal(revision(1), enriched + 1);
});

test("capture and operator paths never materialize shared progression population", async () => {
  const { readFile } = await import("node:fs/promises");
  for (const path of [
    "app/api/player/profile/route.ts",
    "app/api/operator/seasonal/profile/route.ts",
    "app/api/operator/seasonal/profile-sync/route.ts",
    "app/api/operator/seasonal/refresh/route.ts",
    "app/api/operator/seasonal/run/route.ts",
    "lib/seasonal/helper-api.ts",
  ]) {
    assert.doesNotMatch(await readFile(path, "utf8"), /refreshProgressionAfterCapture|refreshSeasonalDailyAggregates/);
  }
});

test("public timeline SQL is aid-scoped and never queries risk population live", async () => {
  const { readFile } = await import("node:fs/promises");
  const source = await readFile("lib/seasonal/progression-db.ts", "utf8");
  assert.match(source, /TIMELINE_SNAPSHOT_SQL[\s\S]*WHERE s\.mode = \? AND s\.cycle_id = \? AND s\.aid = \?/);
  assert.match(source, /TIMELINE_INTERVAL_SQL[\s\S]*WHERE i\.mode = \? AND i\.cycle_id = \? AND i\.aid = \?/);
  assert.match(source, /DETAIL_INTERVAL_SQL[\s\S]*WHERE i\.mode = \? AND i\.cycle_id = \? AND i\.aid = \?/);
  assert.doesNotMatch(source, /getSeasonalRiskBaseline|getSeasonalAchievementBaseline/);
  assert.match(source, /sqlitePopulationSnapshot\(sqliteDb, input\.mode, input\.cycleId\)/);
});

test("VPS delays and deprioritizes the isolated population worker", async () => {
  const { readFile } = await import("node:fs/promises");
  const start = await readFile("scripts/start-web.mjs", "utf8");
  const worker = await readFile("scripts/materialize-progression-population.mjs", "utf8");
  assert.match(start, /superviseWorker\("progression",[\s\S]*materialize-progression-population\.mjs/);
  assert.match(worker, /const intervalMs = 21_600_000/);
  assert.match(worker, /PROGRESSION_MATERIALIZE_INITIAL_DELAY_MS/);
  assert.match(worker, /: 300_000/);
  assert.match(worker, /if \(running\) return \{ skipped: true \}/);
  assert.match(worker, /setInterval\(\(\) => \{[\s\S]*materializeAchievementBaselines\("retry-check"\)[\s\S]*\}, retryIntervalMs\)/);
  assert.match(worker, /await delay\(initialDelayMs, undefined, \{ signal \}\)/);
  assert.match(worker, /await materializeProgressionPopulation\("startup", \{ signal \}\)/);
});

test("missing population snapshot returns personal lines with an exact warming contract", async () => {
  const timeline = await assembleProgressionTimeline(
    { mode: "regular", cycleId: "persistent", aid: 7 },
    [{ aid: 7, point_id: 1, local_date: "2026-08-12", observed_at: 100, experience: 1_000,
      pmc_raids: 10, level: 5, pmc_survived: 5, pmc_deaths: 5, pmc_kills: 20,
      killed_pmc: 5, stats_json: "{}", series_id: 1, lifetime_hours: 100 }],
    [], [],
    { nickname: "p7", experience: 1_000, pmc_raids: 10, scav_raids: 0, pmc_survived: 5,
      pmc_deaths: 5, pmc_kills: 20, killed_pmc: 5, pmc_killed_pmc: null, pmc_kd_ratio: null,
      pvp_stats_known: null, lifetime_pvp_hours: 100, prestige: 0, longest_win_streak: 2, achievements: "[]" },
    { snapshots: 1, first_observed_at: 100, last_observed_at: 100 },
    { all_intervals: 0, changed_intervals: 0, raid_intervals: 0, tempo_points: 0, form_points: 0 },
    null, null,
  );
  assert.deepEqual(timeline.comparison, { status: "warming", generation: null, generatedAt: null });
  assert.equal(timeline.metrics.xp!.player.length, 1);
  assert.deepEqual(timeline.metrics.xp!.nearby, []);
  assert.deepEqual(timeline.metrics.xp!.overall, []);
  assert.equal(timeline.risk.progression, null);
  assert.deepEqual(timeline.risk.markers, []);
});

test("materialized percentiles prevent self-ranking and preserve achievement risk", async () => {
  const percentileValues = Object.fromEntries([
    "killedPmcPerRaid", "pvpKd", "survivalRate", "xpPerPmcRaid", "allPmcKillsPerRaid", "pmcRaidsPerDay",
  ].map((metric) => [metric, Array(101).fill(0)]));
  const population = {
    generation: 9,
    generatedAt: 9,
    payload: {
      intervalMetricVersion: 2,
      metrics: {},
      riskBaselines: [{ min: 100, max: 200, baseline: { n: 0, metrics: {} } }],
      progressionPercentiles: { "2026-08-12": percentileValues },
      achievementBaseline: {
        eligibleN: 30,
        seasonStartsAt: 1,
        achievements: [{ id: "seasonal-ach", owners: 10, eligibleN: 30, samplePct: 1,
          meanHours: 1_000, stdHours: 100, earlyHours: 500, unlockHours: 50, unlockDayP20: 10, timestampOwners: 10 }],
      },
    },
  };
  // Prod-shaped PvP state: seasonalLeaderboardSnapshotValue() in storage.ts stores
  // pmcKilledPmc and pvpStatsKnown (no pmcKdRatio), and seasonal-upstream.ts sets
  // counters.killedPmc = pmcKilledPmc ?? 0, so killed_pmc equals pmc_killed_pmc.
  // Risk scoring is fail-closed on unknown PvP stats, so a null block would score 0
  // and this test's comparison would degenerate into 0 > 0.
  const profile = {
    nickname: "p7", experience: 1_000, pmc_raids: 10, scav_raids: 0, pmc_survived: 5,
    pmc_deaths: 5, pmc_kills: 20, killed_pmc: 5, pmc_killed_pmc: 5, pmc_kd_ratio: null,
    pvp_stats_known: 1, lifetime_pvp_hours: 100, prestige: 0, longest_win_streak: 2,
    achievements: JSON.stringify([{ id: "seasonal-ach", unlockedAt: 100 }]),
  };
  const args = [
    { mode: "seasonal", cycleId: "s1", aid: 7 }, [], [],
    [{ aid: 7, local_date: "2026-08-12", ended_at: 100, elapsed_days: 1, status: "valid",
      experience: 100_000, pmc_raids: 10, scav_raids: 0, pmc_survived: 10, pmc_deaths: 0,
      pmc_kills: 100, killed_pmc: 50, pmc_killed_pmc: 50 }],
    profile, { snapshots: 1, first_observed_at: 1, last_observed_at: 100 },
    { all_intervals: 1, changed_intervals: 1, raid_intervals: 1, tempo_points: 1, form_points: 1 },
    1, population,
  ] as const;
  const ready = await assembleProgressionTimeline(...args);
  assert.ok((ready.risk.progression ?? 0) > 0, "shared percentiles rank the extreme interval above its population");
  assert.ok(ready.risk.markers.length > 0);
  const outdated = structuredClone(args);
  Reflect.deleteProperty(outdated[8].payload, "intervalMetricVersion");
  const warming = await assembleProgressionTimeline(...outdated);
  assert.equal(warming.comparison.status,"warming");
  assert.equal(warming.risk.progression,null);
  assert.equal(warming.risk.static,ready.risk.static);

  const withoutAchievement = structuredClone(args);
  withoutAchievement[4].achievements = "[]";
  const plain = await assembleProgressionTimeline(...withoutAchievement);
  assert.ok(ready.risk.static > plain.risk.static, "materialized achievement baseline remains part of static risk");
});


test("materializer phase timings preserve skip, publication success and per-scope failure", async () => {
  const { materializeDuePopulations, materializeDueAchievementBaselines } = await import("../scripts/materialize-progression-population.mjs");
  const db = new DatabaseSync(":memory:");
  try {
    initializeSeasonalSchema(db);
    const now = 1_800_000_000_000;
    const successOptions = { now, refresh: () => undefined, publish: () => ({ generation: now, generatedAt: now }) };
    const success = await materializeDuePopulations(db, [{ mode: "regular", cycleId: "persistent" }], successOptions);
    assert.equal(success.published.length, 1); assert.equal(success.errors.length, 0);
    assert.deepEqual(Object.keys(success.phases[0]), ["mode", "cycleId", "normalizeMs", "normalizedPlayers", "refreshMs", "publishMs", "totalMs"]);
    assert.ok(success.phases[0].totalMs >= 0);
    const failedOptions = { now, refresh: () => { throw new Error("fixture refresh"); } };
    const failed = await materializeDuePopulations(db, [{ mode: "regular", cycleId: "persistent" }], failedOptions);
    assert.equal(failed.published.length, 0); assert.match(failed.errors[0].error, /fixture refresh/); assert.equal(failed.phases.length, 1);
    db.prepare("INSERT INTO progression_population_current VALUES ('regular','persistent',?,?)").run(now,now);
    db.prepare("INSERT INTO progression_population_generations VALUES ('regular','persistent',?,?,?)")
      .run(now, now, JSON.stringify({ average: {}, intervalMetricVersion: 2 }));
    const skipped = await materializeDuePopulations(db, [{ mode: "regular", cycleId: "persistent" }], { now });
    assert.equal(skipped.phases.length, 0);
    db.exec("CREATE TABLE players (aid INTEGER PRIMARY KEY,hours REAL,achievements TEXT);CREATE TABLE mode_players (mode TEXT,aid INTEGER,hours REAL,achievements TEXT)");
    const baseline = materializeDueAchievementBaselines(db,{now});
    assert.equal(baseline.published.length, 2); assert.equal(baseline.errors.length,0);
    assert.equal(baseline.phases.filter(phase=>phase.phase==="baseline_publish").length, 2);
    assert.deepEqual(materializeDueAchievementBaselines(db,{now}).phases, []);
  } finally { db.close(); }
});

test("Seasonal display baseline reuses only unchanged publication data and isolates caller mutations", () => {
  const db = new DatabaseSync(":memory:");
  try {
    initializeSeasonalSchema(db);
    const payload = { metrics: {}, riskBaselines: [], achievementBaseline: { eligibleN: 30,
      achievements: [{ id: "a", owners: 12, samplePct: 40, meanHours: 100, stdHours: 2, earlyHours: 0, unlockHours: 0 }] } };
    db.prepare("INSERT INTO progression_population_generations VALUES ('seasonal','s1',1,1,?)").run(JSON.stringify(payload));
    db.exec("INSERT INTO progression_population_current VALUES ('seasonal','s1',1,1)");
    let reads = 0;
    const reader = { prepare(sql: string) { if (sql.includes("g.payload")) reads++; return db.prepare(sql); } };
    const first = readPublishedSeasonalAchievementBaseline(reader, "s1")!;
    assert.equal(first.achievements[0].earlyHours, 0);
    const expected = structuredClone(first);
    first.achievements[0].owners = 999;
    first.achievements.length = 0;
    assert.deepEqual(readPublishedSeasonalAchievementBaseline(reader, "s1"), expected);
    assert.equal(reads, 1);
    payload.achievementBaseline.eligibleN = 31;
    db.prepare("UPDATE progression_population_generations SET payload = ?").run(JSON.stringify(payload));
    assert.equal(readPublishedSeasonalAchievementBaseline(reader, "s1")?.eligibleN, 31);
    assert.equal(reads, 2);
    db.exec("DELETE FROM progression_population_generations");
    assert.equal(readPublishedSeasonalAchievementBaseline(reader, "s1"), null);
    assert.equal(readPublishedSeasonalAchievementBaseline(reader, "missing"), null);
    db.prepare("INSERT INTO progression_population_generations VALUES ('seasonal','s1',2,2,?)").run(JSON.stringify(payload));
    db.exec("UPDATE progression_population_current SET generation = 2, generated_at = 2");
    assert.equal(readPublishedSeasonalAchievementBaseline(reader, "s1")?.eligibleN, 31);
    for (const bad of ['broken', '{}', '{"metrics":false,"riskBaselines":[],"achievementBaseline":{}}', '{"metrics":{},"riskBaselines":{}}']) {
      db.prepare("UPDATE progression_population_generations SET payload = ?").run(bad);
      assert.equal(readPublishedSeasonalAchievementBaseline(reader, "s1"), null);
    }
    // Preserve JSON.parse's last-key-wins semantics for a legacy publication.
    db.prepare("UPDATE progression_population_generations SET payload = ?").run(`{"metrics":{},"riskBaselines":[],"achievementBaseline":null,"achievementBaseline":${JSON.stringify(payload.achievementBaseline)}}`);
    assert.equal(readPublishedSeasonalAchievementBaseline(reader, "s1")?.eligibleN, 31);
  } finally { db.close(); }
});

test("Seasonal display baseline invalidates external writes and isolates cycles and database handles", () => {
  const directory = mkdtempSync(join(tmpdir(), "seasonal-baseline-cache-"));
  const path = join(directory, "fixture.db");
  const db = new DatabaseSync(path);
  let writer: DatabaseSync | undefined;
  const other = new DatabaseSync(":memory:");
  try {
    initializeSeasonalSchema(db);
    initializeSeasonalSchema(other);
    const payload = (eligibleN: number) => JSON.stringify({ metrics: {}, riskBaselines: [], achievementBaseline: { eligibleN, achievements: [] } });
    const publish = (target: DatabaseSync, cycleId: string, n: number) => {
      target.prepare("INSERT INTO progression_population_generations VALUES ('seasonal',?,1,1,?)").run(cycleId, payload(n));
      target.prepare("INSERT INTO progression_population_current VALUES ('seasonal',?,1,1)").run(cycleId);
    };
    publish(db, "s1", 1); publish(db, "s2", 2); publish(other, "s1", 3);
    assert.equal(readPublishedSeasonalAchievementBaseline(db, "s1")?.eligibleN, 1);
    assert.equal(readPublishedSeasonalAchievementBaseline(db, "s2")?.eligibleN, 2);
    assert.equal(readPublishedSeasonalAchievementBaseline(other, "s1")?.eligibleN, 3);
    writer = new DatabaseSync(path);
    writer.prepare("UPDATE progression_population_generations SET payload = ? WHERE cycle_id = 's1'").run(payload(4));
    assert.equal(readPublishedSeasonalAchievementBaseline(db, "s1")?.eligibleN, 4);
    writer.exec("DELETE FROM progression_population_current WHERE cycle_id = 's1'");
    assert.equal(readPublishedSeasonalAchievementBaseline(db, "s1"), null);
    assert.equal(readPublishedSeasonalAchievementBaseline(db, "s2")?.eligibleN, 2);
  } finally {
    writer?.close(); db.close(); other.close();
    unlinkSync(path); rmdirSync(directory);
  }
});
