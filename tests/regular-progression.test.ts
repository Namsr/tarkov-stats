/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- node:sqlite types are not present in the project's Node 20 type package.
import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import { encodeStorageJson } from "../lib/storage-json.ts";

import {
  materializePersistentProgression,
  materializeRegularProgression,
} from "../lib/regular-progression.ts";
import {
  progressionFlightKey,
  singleFlight,
} from "../lib/seasonal/progression-flight.ts";
import {
  parseProgressionRequest,
  queryPersistentProgressionAverage,
  queryProgressionSeriesBundle,
  queryProgressionSeries,
  queryRegularProgressionAverage,
} from "../lib/seasonal/progression.ts";

const day = 86_400_000;

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const {
  createSqliteProgressionStore,
  readLatestRegularSnapshot,
  seedPveProgressionBaselines,
} = await import("../lib/progression-db.ts");

test("progression single-flight coalesces one identity and separates different keys", async () => {
  const inFlight = new Map<string, Promise<number>>();
  let calls = 0;
  let release!: (value: number) => void;
  const pending = new Promise<number>((resolve) => {
    release = resolve;
  });
  const key = progressionFlightKey("regular", "persistent", 42);
  const first = singleFlight(inFlight, key, () => {
    calls += 1;
    return pending;
  });
  const second = singleFlight(inFlight, key, () => {
    calls += 1;
    return Promise.resolve(2);
  });
  const other = singleFlight(
    inFlight,
    progressionFlightKey("regular", "persistent", 43),
    async () => {
      calls += 1;
      return 3;
    },
  );

  assert.strictEqual(first, second);
  assert.equal(calls, 2);
  assert.equal(await other, 3);
  release(1);
  assert.deepEqual(await Promise.all([first, second]), [1, 1]);
  assert.equal(inFlight.size, 0);

  assert.equal(await singleFlight(inFlight, key, async () => {
    calls += 1;
    return 4;
  }), 4);
  assert.equal(calls, 3, "a completed flight must not become a second cache");
  assert.notEqual(
    progressionFlightKey("regular", "persistent", 42),
    progressionFlightKey("seasonal", "persistent", 42),
  );
  assert.notEqual(
    progressionFlightKey("regular", "persistent", 42),
    progressionFlightKey("pve", "persistent", 42),
  );
});

test("progression single-flight removes rejected work", async () => {
  const inFlight = new Map<string, Promise<number>>();
  await assert.rejects(
    singleFlight(inFlight, "profile", async () => {
      throw new Error("temporary");
    }),
    /temporary/,
  );
  assert.equal(inFlight.size, 0);
  assert.equal(await singleFlight(inFlight, "profile", async () => 7), 7);
});

test("general progression request accepts persistent regular and PvE identities", () => {
  const valid = new URLSearchParams("mode=regular&cycle=persistent&aid=42&kind=tempo");
  assert.deepEqual(parseProgressionRequest(valid, null), {
    mode: "regular", cycleId: "persistent", aid: 42, kind: "tempo",
  });
  assert.deepEqual(parseProgressionRequest(
    new URLSearchParams("mode=pve&cycle=persistent&aid=42&kind=tempo"),
    null,
  ), {
    mode: "pve", cycleId: "persistent", aid: 42, kind: "tempo",
  });
  assert.deepEqual(parseProgressionRequest(
    new URLSearchParams("cycle=persistent&aid=42&kind=tempo"),
    "pve",
  ), {
    mode: "pve", cycleId: "persistent", aid: 42, kind: "tempo",
  });
  assert.equal(parseProgressionRequest(new URLSearchParams(
    "mode=regular&cycle=s1&aid=42&kind=tempo",
  ), null), null);
  assert.equal(parseProgressionRequest(new URLSearchParams(
    "mode=pve&cycle=s1&aid=42&kind=tempo",
  ), null), null);
  assert.equal(parseProgressionRequest(new URLSearchParams(
    "mode=seasonal&cycle=persistent&aid=42&kind=tempo",
  ), null), null);
  assert.equal(parseProgressionRequest(new URLSearchParams(
    "mode=regular&cycle=persistent&aid=42&kind=tempo&revision=123",
  ), null), null);
});

function stats(experience: number, pmcRaids: number) {
  return JSON.stringify({
    nickname: "p", hoursPlayed: 100, experience, pmcRaids, scavRaids: 0,
    pmcSurvived: pmcRaids, pmcDeaths: 0, pmcKills: pmcRaids, killedPmc: pmcRaids,
  });
}

test("first-render snapshots only read existing indexed data and fall back while SQLite is unavailable", async (t) => {
  t.mock.method(console, "warn", () => {});
  const directory = mkdtempSync(join(tmpdir(), "progression-first-render-"));
  const file = join(directory, "progression.db");
  const previousPath = process.env.PROGRESSION_SQLITE_PATH;
  process.env.PROGRESSION_SQLITE_PATH = file;
  t.after(() => {
    if (previousPath === undefined) delete process.env.PROGRESSION_SQLITE_PATH;
    else process.env.PROGRESSION_SQLITE_PATH = previousPath;
    rmSync(directory, { recursive: true, force: true });
  });

  assert.equal(await readLatestRegularSnapshot(42), null);
  assert.equal(existsSync(file), false, "a page read must not create the database");

  const db = new DatabaseSync(file);
  try {
    db.exec("CREATE TABLE progression_snapshots (aid INTEGER, stats_json TEXT)");
    assert.equal(await readLatestRegularSnapshot(42), null);
    assert.deepEqual(db.prepare("SELECT name FROM sqlite_schema").all().map(({ name }) => name), ["progression_snapshots"]);
    assert.deepEqual(db.prepare("PRAGMA table_info(progression_snapshots)").all().map(({ name }) => name), ["aid", "stats_json"]);

    db.exec("DROP TABLE progression_snapshots");
    const store = createSqliteProgressionStore(db);
    const first = { aid: 42, upstreamUpdatedAt: day, capturedAt: day + 1,
      achievementIds: [], stats: JSON.parse(stats(100, 0)) };
    await store.recordSnapshot(first);
    await store.recordSnapshot({ ...first, upstreamUpdatedAt: 2 * day, capturedAt: 2 * day + 1 });
    db.prepare("UPDATE progression_snapshots SET stats_json = ? WHERE profile_updated_at = ?").run("{broken", 2 * day);
    assert.equal((await readLatestRegularSnapshot(42))?.stats.pmcRaids, 0);

    const compressedStats = { ...first.stats, extra: "data".repeat(4096) };
    const compressed = encodeStorageJson(compressedStats);
    assert.notEqual(compressed, JSON.stringify(compressedStats));
    db.prepare("UPDATE progression_snapshots SET stats_json = ? WHERE profile_updated_at = ?").run(compressed, day);
    assert.deepEqual((await readLatestRegularSnapshot(42))?.stats, compressedStats);

    db.exec("BEGIN EXCLUSIVE");
    try {
      assert.equal(await readLatestRegularSnapshot(42), null);
    } finally {
      db.exec("ROLLBACK");
    }
    assert.deepEqual((await readLatestRegularSnapshot(42))?.stats, compressedStats);
    db.exec("DROP INDEX idx_progression_snapshots_identity_time");
    assert.equal(await readLatestRegularSnapshot(42), null);
    assert.deepEqual((await store.latest(42))?.stats, compressedStats);
  } finally {
    db.close();
  }
});

test("foreground capture yields while SQLite is locked, then persists exactly once", async () => {
  const directory = mkdtempSync(join(tmpdir(), "progression-busy-"));
  const file = join(directory, "progression.db");
  const db = new DatabaseSync(file);
  const store = createSqliteProgressionStore(db);
  const locker = new DatabaseSync(file);
  let ticks = 0;
  const heartbeat = setInterval(() => { ticks += 1; }, 50);
  let unlock;
  try {
    db.exec("PRAGMA journal_mode = WAL");
    locker.exec("BEGIN IMMEDIATE");
    unlock = setTimeout(() => locker.exec("ROLLBACK"), 800);
    const input = { aid: 42, upstreamUpdatedAt: day, capturedAt: day + 1,
      achievementIds: [], stats: JSON.parse(stats(100, 10)) };
    const result = await store.recordSnapshot(input);
    assert.equal(result.inserted, true);
    assert.ok(ticks >= 2, "HTTP timers must run before the database lock is released");
    assert.equal(db.prepare("PRAGMA busy_timeout").get().timeout, 250);
    assert.equal(db.prepare("SELECT COUNT(*) n FROM progression_snapshots").get().n, 1);
    assert.equal(db.prepare("SELECT COUNT(*) n FROM player_profiles").get().n, 1);
  } finally {
    clearTimeout(unlock); clearInterval(heartbeat);
    if (locker.isTransaction) locker.exec("ROLLBACK");
    locker.close(); db.close(); rmSync(directory, { recursive: true, force: true });
  }
});

test("rechecking already-normalized history performs no database writes", async () => {
  const db = new DatabaseSync(":memory:");
  try {
    const store = createSqliteProgressionStore(db);
    for (const n of [1, 2, 3]) await store.recordSnapshot({ aid: 42, upstreamUpdatedAt: n * day,
      capturedAt: n * day + 1, achievementIds: [], stats: JSON.parse(stats(n * 100, n * 10)) });
    const changes = Number(db.prepare("SELECT total_changes() n").get().n);
    materializeRegularProgression(db, 42, { refreshAggregates: false });
    assert.equal(Number(db.prepare("SELECT total_changes() n").get().n), changes,
      "daily rechecks must not rewrite unchanged snapshots, intervals or profiles");
  } finally { db.close(); }
});

for (const mode of ["regular", "pve"] as const) {
  for (const [column, corrupt] of [["stats_json", "{broken"], ["stats_json", "null"],
    ["stats_json", "[]"], ["stats_json", '{"experience":{}}'], ["stats_json", '{"pmcKills":"oops"}'],
    ["achievements", "null"], ["achievements", '[42]']] as const) {
    test(`${mode} repairs corrupt ${column}=${corrupt} without admitting stale or duplicate versions`, async (t) => {
      t.mock.method(console, "warn", () => {});
      const db = new DatabaseSync(":memory:");
      t.after(() => db.close());
      const store = createSqliteProgressionStore(db, mode);
      const capture = (updatedAt) => ({ aid: 42, upstreamUpdatedAt: updatedAt, capturedAt: updatedAt + 1,
        achievementIds: ["first"], stats: JSON.parse(stats(updatedAt / day * 100, updatedAt / day * 10)) });
      await store.recordSnapshot(capture(day));
      await store.recordSnapshot(capture(2 * day));
      db.prepare(`UPDATE progression_snapshots SET ${column} = ?
        WHERE mode = ? AND aid = 42 AND upstream_updated_at = ?`).run(corrupt, mode, 2 * day);
      assert.equal((await store.latest(42)).upstreamUpdatedAt, day);
      assert.deepEqual((await store.history(42)).map((row) => row.upstreamUpdatedAt), [day]);
      const stale = await store.recordSnapshot(capture(1.5 * day));
      assert.equal(stale.status, "stale");
      assert.equal(stale.previousUpdatedAt, 2 * day);
      assert.equal(stale.inserted, false);
      assert.equal((await store.recordSnapshot(capture(2 * day))).status, "duplicate");
      assert.equal((await store.latest(42)).upstreamUpdatedAt, 2 * day);
      assert.equal((await store.history(42)).length, 2);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n, 2);
      assert.equal((await store.recordSnapshot(capture(3 * day))).status, "progression");
    });
  }

  test(`${mode} starts an anomaly after corrupt JSON and recovers normal capture`, async (t) => {
    t.mock.method(console, "warn", () => {});
    const db = new DatabaseSync(":memory:");
    t.after(() => db.close());
    const store = createSqliteProgressionStore(db, mode);
    const capture = (updatedAt) => ({ aid: 42, upstreamUpdatedAt: updatedAt, capturedAt: updatedAt + 1,
      achievementIds: [], stats: JSON.parse(stats(updatedAt / day * 100, updatedAt / day * 10)) });
    await store.recordSnapshot(capture(day));
    db.exec("UPDATE progression_snapshots SET stats_json = 'null'");
    assert.equal(await store.latest(42), null);
    assert.deepEqual(await store.history(42), []);
    const fresh = await store.recordSnapshot(capture(2 * day));
    assert.equal(fresh.status, "schema_anomaly");
    assert.equal(fresh.previousUpdatedAt, day);
    assert.equal(fresh.delta, null);
    assert.equal((await store.latest(42)).upstreamUpdatedAt, 2 * day);
    assert.equal((await store.recordSnapshot(capture(3 * day))).status, "progression");
  });
}

test("corrupt snapshot repair rolls back when interval materialization fails", async (t) => {
  t.mock.method(console, "warn", () => {});
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  const store = createSqliteProgressionStore(db);
  const capture = { aid: 42, upstreamUpdatedAt: day, capturedAt: day + 1,
    achievementIds: [], stats: JSON.parse(stats(100, 10)) };
  await store.recordSnapshot(capture);
  db.exec(`UPDATE progression_snapshots SET stats_json = 'null';
    CREATE TRIGGER fail_repair BEFORE INSERT ON player_profiles
    BEGIN SELECT RAISE(ABORT, 'repair materialization failed'); END`);
  await assert.rejects(store.recordSnapshot(capture), /repair materialization failed/);
  assert.equal(db.prepare("SELECT stats_json FROM progression_snapshots").get().stats_json, "null");
  db.exec("DROP TRIGGER fail_repair");
  assert.equal((await store.recordSnapshot(capture)).status, "duplicate");
});

test("banned persistent accounts keep personal history without entering the average", async () => {
  for (const mode of ["regular", "pve"] as const) {
    const db = new DatabaseSync(":memory:");
    const store = createSqliteProgressionStore(db, mode);
    db.exec("INSERT INTO excluded_players VALUES (42, 'admin_manual', 1)");
    const snapshot = (aid, version, xp) => ({ aid, upstreamUpdatedAt: version, capturedAt: version,
      stats: JSON.parse(stats(xp, 10)), achievementIds: [] });
    for (let aid = 43; aid < 143; aid += 1) await store.recordSnapshot(snapshot(aid, day, 100));
    assert.equal((await store.recordSnapshot(snapshot(42, day, 10_000))).status, "baseline");
    // Repair the shape left behind by the old excluded-account materializer.
    db.exec("DELETE FROM player_profiles WHERE aid = 42");
    assert.equal((await store.recordSnapshot(snapshot(42, day, 10_000))).status, "duplicate");
    assert.equal(Number(db.prepare("SELECT confirmed_banned FROM player_profiles WHERE aid = 42").get().confirmed_banned), 1);
    assert.equal((await store.recordSnapshot(snapshot(42, 2 * day, 20_000))).status, "progression");
    assert.equal((await store.history(42)).length, 2);
    const result = queryProgressionSeries(db, { mode, cycleId: "persistent", aid: 42, kind: "cumulative" });
    assert.deepEqual(result.player.map((point) => point.value), [20_000]);
    assert.deepEqual(result.overall.map((point) => point.value), [100]);
    assert.equal(result.overall[0].n, 100);
    assert.deepEqual(queryPersistentProgressionAverage(db, mode).series.cumulative.overall.map((point) => point.value), [100]);
    db.close();
  }
});

test("regular backfill is idempotent, classifies counters, and unlocks after two changed snapshots", () => {
  const db = new DatabaseSync(":memory:");
  materializeRegularProgression(db);
  const insert = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json
  ) VALUES ('regular', 'persistent', 42, ?, ?, ?, 'x', ?)`);
  insert.run(day, day, day, stats(100, 1));
  insert.run(2 * day, 2 * day, 2 * day, stats(200, 2));
  insert.run(3 * day, 3 * day, 3 * day, stats(300, 3));
  insert.run(4 * day, 4 * day, 4 * day, stats(290, 4));

  const first = materializeRegularProgression(db);
  const second = materializeRegularProgression(db);
  assert.deepEqual(first, second);
  assert.deepEqual(
    db.prepare("SELECT status FROM progression_intervals ORDER BY id").all().map((row) => row.status),
    ["valid", "valid", "schema_anomaly"],
  );
  assert.deepEqual(
    db.prepare("SELECT series_id FROM progression_snapshots ORDER BY id").all().map((row) => row.series_id),
    [1, 1, 1, 2],
  );
  assert.deepEqual({ ...db.prepare(`SELECT experience, pmc_raids, pmc_survived, pmc_kills,
    snapshot_count, progression_eligible FROM player_profiles`).get() }, {
    experience: 290, pmc_raids: 4, pmc_survived: 4, pmc_kills: 4,
    snapshot_count: 4, progression_eligible: 1,
  });
  assert.equal(db.prepare("SELECT COUNT(*) n FROM progression_intervals").get().n, 3);
  const result = queryProgressionSeries(db, {
    mode: "regular", cycleId: "persistent", aid: 42, kind: "tempo",
  });
  assert.ok(result);
  assert.equal(result.identity.mode, "regular");
  assert.equal(result.axis, "pmc_raids");
  assert.equal(result.player.length > 0, true);

  let cycleLookups = 0;
  const countedDb = {
    prepare(sql: string) {
      if (sql.includes("SELECT MIN(profile_updated_at) AS starts_at")) cycleLookups += 1;
      return db.prepare(sql);
    },
  };
  const bundle = queryProgressionSeriesBundle(countedDb, {
    mode: "regular", cycleId: "persistent", aid: 42,
  });
  assert.ok(bundle);
  assert.deepEqual(Object.keys(bundle), ["cumulative", "tempo", "form"]);
  assert.equal(cycleLookups, 1, "the bundle must resolve its cycle only once for all three kinds");
});

test("regular capture materialization refreshes only the affected raid bucket", () => {
  const db = new DatabaseSync(":memory:");
  materializeRegularProgression(db);
  const insert = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json
  ) VALUES ('regular', 'persistent', ?, ?, ?, ?, 'x', ?)`);
  insert.run(1, day, day, day, stats(100, 1));
  insert.run(1, 2 * day, 2 * day, 2 * day, stats(200, 2));
  insert.run(2, day, day, day, stats(100, 11));
  insert.run(2, 2 * day, 2 * day, 2 * day, stats(200, 12));
  materializeRegularProgression(db);
  const before = db.prepare(`SELECT local_date, kind, bucket_min, mean, n, confidence
    FROM daily_aggregates WHERE bucket_min = 10 ORDER BY local_date, kind`).all();
  const generationBefore = db.prepare(`SELECT generation FROM progression_materializations
    WHERE mode = 'regular' AND cycle_id = 'persistent'`).get().generation;

  insert.run(1, 3 * day, 3 * day, 3 * day, stats(300, 3));
  materializeRegularProgression(db, 1, { targetBucket: 10 });

  const after = db.prepare(`SELECT local_date, kind, bucket_min, mean, n, confidence
    FROM daily_aggregates WHERE bucket_min = 10 ORDER BY local_date, kind`).all();
  const generationAfter = db.prepare(`SELECT generation FROM progression_materializations
    WHERE mode = 'regular' AND cycle_id = 'persistent'`).get().generation;
  assert.equal(generationAfter, generationBefore + 1);
  assert.deepEqual(after, before);
});

test("regular reset starts a new series and remains distinct from an anomaly", () => {
  const db = new DatabaseSync(":memory:");
  materializeRegularProgression(db);
  const insert = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json
  ) VALUES ('regular', 'persistent', 7, ?, ?, ?, 'x', ?)`);
  insert.run(day, day, day, stats(1000, 10));
  insert.run(2 * day, 2 * day, 2 * day, stats(10, 1));
  materializeRegularProgression(db);
  assert.equal(db.prepare("SELECT status FROM progression_intervals").get().status, "reset");
  assert.deepEqual(
    db.prepare("SELECT series_id FROM progression_snapshots ORDER BY id").all().map((row) => row.series_id),
    [1, 2],
  );
});

test("persistent captures isolate equal AIDs by mode and reject PvE duplicates and stale versions", async () => {
  const db = new DatabaseSync(":memory:");
  const regular = createSqliteProgressionStore(db, "regular");
  const pve = createSqliteProgressionStore(db, "pve");
  const capture = (updatedAt: number, experience: number, pmcRaids: number) => ({
    aid: 42,
    upstreamUpdatedAt: updatedAt,
    capturedAt: updatedAt + 1,
    achievementIds: [],
    stats: JSON.parse(stats(experience, pmcRaids)),
  });

  assert.equal((await regular.recordSnapshot(capture(day, 100, 1))).status, "baseline");
  assert.equal((await pve.recordSnapshot(capture(day, 500, 5))).status, "baseline");
  assert.equal((await pve.recordSnapshot(capture(day, 500, 5))).status, "duplicate");
  const correction = capture(day, 500, 5);
  Object.assign(correction.stats, { pvpStatsParserVersion: 999, level: 8, prestige: 2, longestWinStreak: 7 });
  assert.equal((await pve.recordSnapshot(correction)).status, "duplicate");
  const scalar = () => Object.values(db.prepare("SELECT level,prestige,longest_win_streak FROM progression_snapshots WHERE mode='pve' AND aid=42").get());
  assert.deepEqual(scalar(), [8,2,7]);
  assert.equal((await pve.recordSnapshot(capture(day, 500, 5))).status, "duplicate");
  assert.deepEqual(scalar(), [8,2,7]);
  assert.equal((await pve.recordSnapshot(capture(day - 1, 400, 4))).status, "stale");
  assert.equal((await pve.recordSnapshot(capture(2 * day, 600, 6))).status, "progression");

  assert.equal((await regular.history(42)).length, 1);
  const legacyStored = await regular.latest(42);
  assert.equal(legacyStored?.stats.commonSkills, undefined);
  assert.equal(legacyStored?.stats.achievementUnlocks, undefined);
  assert.equal((await pve.history(42)).length, 2);
  assert.deepEqual(
    db.prepare(`SELECT mode, COUNT(*) AS n FROM progression_intervals
      WHERE aid = 42 GROUP BY mode ORDER BY mode`).all().map((row) => ({ ...row })),
    [{ mode: "pve", n: 1 }],
  );
  assert.deepEqual(
    db.prepare(`SELECT mode, pmc_raids FROM player_profiles
      WHERE aid = 42 ORDER BY mode`).all().map((row) => ({ ...row })),
    [{ mode: "pve", pmc_raids: 6 }, { mode: "regular", pmc_raids: 1 }],
  );
  assert.equal(queryProgressionSeries(db, {
    mode: "pve", cycleId: "persistent", aid: 42, kind: "cumulative",
  })?.identity.mode, "pve");
  const revisions = db.prepare(`SELECT mode, revision FROM progression_personal_revisions
    WHERE aid = 42 ORDER BY mode`).all().map((row) => ({ ...row }));
  assert.deepEqual(revisions.map((row) => row.mode), ["pve", "regular"]);
  assert.ok(revisions.every((row) => row.revision > 0));
});

test("PvE baseline seed imports current stored profiles once without fabricating intervals", () => {
  const progression = new DatabaseSync(":memory:");
  const players = new DatabaseSync(":memory:");
  players.exec(`CREATE TABLE mode_players (
    mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER NOT NULL,
    fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT
  )`);
  const insert = players.prepare(`INSERT INTO mode_players
    (mode, aid, profile_updated_at, fetched_at, stats_json, achievements) VALUES (?, ?, ?, ?, ?, ?)`);
  insert.run("pve", 42, day, day + 1, stats(100, 1), '["first"]');
  insert.run("pve", 43, 0, day + 1, stats(100, 1), "[]");
  insert.run("arena", 44, day, day + 1, stats(100, 1), "[]");

  assert.deepEqual(seedPveProgressionBaselines(progression, players), {
    scanned: 2, inserted: 1, skipped: 1,
  });
  assert.deepEqual(
    progression.prepare(`SELECT mode, cycle_id, aid, profile_updated_at, captured_at, achievements
      FROM progression_snapshots ORDER BY aid`).all().map((row) => ({ ...row })),
    [{ mode: "pve", cycle_id: "persistent", aid: 42, profile_updated_at: day, captured_at: day + 1, achievements: '["first"]' }],
  );
  assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_intervals").get().n, 0);
  assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM player_profiles WHERE mode = 'regular'").get().n, 0);
  const generation = progression.prepare(`SELECT generation FROM progression_materializations
    WHERE mode = 'pve' AND cycle_id = 'persistent'`).get().generation;

  assert.deepEqual(seedPveProgressionBaselines(progression, players), {
    scanned: 2, inserted: 0, skipped: 2,
  });
  assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n, 1);
  assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_intervals").get().n, 0);
  assert.equal(progression.prepare(`SELECT generation FROM progression_materializations
    WHERE mode = 'pve' AND cycle_id = 'persistent'`).get().generation, generation);

  materializePersistentProgression(progression, "pve");
  assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_intervals").get().n, 0);
});

test("regular materialization rolls back profiles and intervals when aggregate refresh fails", () => {
  const db = new DatabaseSync(":memory:");
  materializeRegularProgression(db);
  const insert = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json
  ) VALUES ('regular', 'persistent', 9, ?, ?, ?, 'x', ?)`);
  insert.run(day, day, day, stats(100, 1));
  insert.run(2 * day, 2 * day, 2 * day, stats(200, 2));
  insert.run(3 * day, 3 * day, 3 * day, stats(300, 3));
  db.exec(`CREATE TRIGGER fail_regular_aggregates BEFORE INSERT ON daily_aggregates
    BEGIN SELECT RAISE(ABORT, 'aggregate failure'); END`);

  assert.throws(() => materializeRegularProgression(db), /aggregate failure/);
  assert.equal(db.prepare("SELECT COUNT(*) n FROM progression_intervals").get().n, 0);
  assert.equal(db.prepare("SELECT COUNT(*) n FROM player_profiles").get().n, 0);
});

test("regular average progression exposes the median PvP raid series without a target player", () => {
  const db = new DatabaseSync(":memory:");
  materializeRegularProgression(db);
  const insert = db.prepare(`INSERT INTO progression_snapshots (
    mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json
  ) VALUES ('regular', 'persistent', ?, ?, ?, ?, 'x', ?)`);
  for (let aid = 1; aid <= 200; aid += 1) {
    const experience = aid === 1 ? 275_369_654 : 11_000_000;
    insert.run(aid, day + aid, day + aid, day + aid, stats(experience, 10));
  }
  materializeRegularProgression(db);

  const result = queryRegularProgressionAverage(db);
  assert.equal(result.mode, "regular");
  assert.equal(result.cycleId, "persistent");
  assert.equal(result.axis, "pmc_raids");
  assert.equal(result.series.cumulative.overall[0].value, 11_000_000);
  assert.equal(result.series.cumulative.overall[0].n, 200);
  assert.deepEqual(result.series.cumulative.overall[0].raidMin, 1);
  assert.deepEqual(result.series.cumulative.overall[0].raidMax, 10);

  const pve = queryPersistentProgressionAverage(db, "pve");
  assert.equal(pve.mode, "pve");
  assert.deepEqual(pve.series.cumulative.overall, []);
});

// `VACUUM INTO` refuses an existing target and the stamped name is all that separates two
// runs, so the tests below pin it. The preload replaces the no-argument `Date` the script
// stamps the name with, which `--import` runs before the script itself.
const frozenStamp = "2026-09-27T19-56-03-443Z";
const stampedBackupName = `progression.db.before-progression-backfill-${frozenStamp}.bak`;

function writeFrozenClock(directory: string): string {
  const file = join(directory, "frozen-clock.mjs");
  writeFileSync(file, [
    "const Real = Date;",
    'const fixed = new Real("2026-09-27T19:56:03.443Z").getTime();',
    "globalThis.Date = class extends Real {",
    "  constructor(...args) { super(...(args.length ? args : [fixed])); }",
    "  static now() { return Real.now(); }",
    "};",
  ].join("\n"));
  return file;
}

function runBackfill(path: string, clock?: string) {
  return spawnSync(process.execPath, [
    "--experimental-strip-types",
    "--experimental-sqlite",
    ...(clock ? [`--import=${pathToFileURL(clock).href}`] : []),
    resolve("scripts/backfill-progression.mjs"),
    path,
  ], { encoding: "utf8" });
}

test("the progression backfill publishes a backup that holds the frames left in the WAL", () => {
  // `copyFileSync` copied only the main database file, so a `.bak` published while the
  // web container held this database was missing the frames still sitting in the -wal:
  // it passed `quick_check` on restore and had silently lost the newest commits. The
  // backup is taken from one read snapshot, so the reader and the WAL-only row must both
  // survive into the published restore point.
  const directory = mkdtempSync(join(tmpdir(), "backfill-wal-"));
  const path = join(directory, "progression.db");
  const seed = new DatabaseSync(path);
  let reader;
  try {
    seed.exec("PRAGMA journal_mode = WAL");
    seed.exec("CREATE TABLE t (x INTEGER)");
    seed.exec("INSERT INTO t VALUES (1)");
    seed.close();

    reader = new DatabaseSync(path);
    reader.exec("BEGIN");
    reader.prepare("SELECT COUNT(*) AS n FROM t").get();

    // Commit a row into the WAL while the reader still holds its snapshot, so the frame
    // is in the -wal only and never reaches the main database file.
    const writer = new DatabaseSync(path);
    writer.exec("INSERT INTO t VALUES (2)");
    writer.close();

    const result = runBackfill(path);
    assert.equal(result.status, 0, `the run must succeed while a reader is open: ${result.stderr}`);

    const backups = readdirSync(directory).filter((name) => name.endsWith(".bak"));
    assert.equal(backups.length, 1, "exactly one restore point must be published");
    const backup = new DatabaseSync(join(directory, backups[0]), { readOnly: true });
    try {
      assert.equal(Object.values(backup.prepare("PRAGMA quick_check").get())[0], "ok");
      assert.deepEqual(
        backup.prepare("SELECT x FROM t ORDER BY x").all().map((row) => row.x), [1, 2],
        "the published backup must contain the row committed to the -wal",
      );
    } finally {
      backup.close();
    }
  } finally {
    try { reader?.exec("ROLLBACK"); } catch {}
    try { reader?.close(); } catch {}
    try { seed.close(); } catch {}
    rmSync(directory, { recursive: true, force: true, maxRetries: 3 });
  }
});

test("the progression backfill leaves a published restore point at a taken name alone", () => {
  // `VACUUM INTO` throws on an existing target, and the catch that deletes an unsound copy
  // used to answer that by removing the file it collided with. A name that is already taken
  // holds a restore point an earlier run published, so the run has to stop there instead.
  const directory = mkdtempSync(join(tmpdir(), "backfill-taken-"));
  const path = join(directory, "progression.db");
  const target = join(directory, stampedBackupName);
  try {
    const seed = new DatabaseSync(path);
    seed.exec("PRAGMA journal_mode = WAL");
    seed.exec("CREATE TABLE t (x INTEGER)");
    seed.exec("INSERT INTO t VALUES (1)");
    seed.close();

    const published = new DatabaseSync(target);
    published.exec("CREATE TABLE earlier_run (x INTEGER)");
    published.exec("INSERT INTO earlier_run VALUES (7)");
    published.close();

    const result = runBackfill(path, writeFrozenClock(directory));
    assert.notEqual(result.status, 0, "a taken name must abort the run");

    // The survivor is checked before the abort message, so a run that deletes the file it
    // collided with fails here and names the data loss rather than the wording of the abort.
    assert.ok(existsSync(target), "the restore point published by the earlier run must survive the run");
    const survivor = new DatabaseSync(target, { readOnly: true });
    try {
      assert.deepEqual(
        survivor.prepare("SELECT x FROM earlier_run").all().map((row) => row.x), [7],
        "the restore point published by the earlier run must survive untouched",
      );
    } finally {
      survivor.close();
    }
    assert.deepEqual(
      readdirSync(directory).filter((name) => name.endsWith(".bak")), [stampedBackupName],
      "the run must not publish a second restore point under the taken name",
    );
    assert.match(result.stderr, /restore point already exists/);
  } finally {
    rmSync(directory, { recursive: true, force: true, maxRetries: 3 });
  }
});

test("the progression backfill keeps a sound backup when a writer moves the source", () => {
  // The counts are only decidable against a source `data_version` proves unchanged, because
  // a commit landing after the copy can shrink the source below the copy -- `daily_aggregates`
  // is rewritten on this same database by the population materializer -- and a sound restore
  // point then holds more rows than the source. The preload commits on a separate
  // connection after VACUUM completes, before the script reads the source again.
  const directory = mkdtempSync(join(tmpdir(), "backfill-writer-"));
  const path = join(directory, "progression.db");
  const target = join(directory, stampedBackupName);
  try {
    const seed = new DatabaseSync(path);
    seed.exec("PRAGMA journal_mode = WAL");
    seed.exec("CREATE TABLE t (x INTEGER)");
    seed.exec(`WITH RECURSIVE series(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM series WHERE x < 200)
      INSERT INTO t (x) SELECT x FROM series`);
    seed.close();

    const preload = writeFrozenClock(directory);
    writeFileSync(preload, `
      import { DatabaseSync } from "node:sqlite";
      const prepare = DatabaseSync.prototype.prepare;
      DatabaseSync.prototype.prepare = function(sql, ...args) {
        const statement = prepare.call(this, sql, ...args);
        if (sql !== "VACUUM INTO ?") return statement;
        return { run(...params) {
          const result = statement.run(...params);
          const writer = new DatabaseSync(process.argv[2]);
          try { writer.exec("DELETE FROM t WHERE x > 195"); }
          finally { writer.close(); }
          return result;
        } };
      };
    `, { flag: "a" });
    const result = runBackfill(path, preload);
    assert.equal(result.status, 0, `the run must succeed while a writer commits: ${result.stderr}`);

    const summary = JSON.parse(result.stdout);
    assert.equal(summary.backupSourceUnchanged, false, "the writer must have moved the source");
    assert.equal(summary.backupRows.t, 200);
    assert.equal(summary.backupSourceRows.t, 195, "the summary must report the source it read");

    const backup = new DatabaseSync(target, { readOnly: true });
    try {
      assert.equal(
        Object.values(backup.prepare("PRAGMA quick_check").get())[0], "ok",
        "the sound copy must stay published",
      );
      assert.equal(Number(backup.prepare("SELECT COUNT(*) AS n FROM t").get().n), 200);
    } finally {
      backup.close();
    }
    const source = new DatabaseSync(path, { readOnly: true });
    try {
      assert.equal(Number(source.prepare("SELECT COUNT(*) AS n FROM t").get().n), 195);
    } finally {
      source.close();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true, maxRetries: 3 });
  }
});

test("the regular progression backfill refuses a missing database instead of creating one", () => {
  // `DatabaseSync` creates the file it is given, so before the path guard a typo
  // produced a green run: fresh file, schema created in it, quickCheck "ok" and
  // every count 0, while the real progression database was never touched.
  const directory = mkdtempSync(join(tmpdir(), "backfill-regular-"));
  const missing = join(directory, "progresion.db");
  try {
    const result = spawnSync(process.execPath, [
      "--experimental-strip-types",
      resolve("scripts/backfill-regular-progression.mjs"),
      missing,
    ], { encoding: "utf8" });
    assert.notEqual(result.status, 0, "a missing progression database must fail the run");
    assert.match(result.stderr, /progression database does not exist/);
    assert.equal(existsSync(missing), false, "the script must not create the database");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});


test("full aggregate rebuild stages intervals once, preserves targeted rebuilds and cleans up on failure", async (t) => {
  const { refreshSqliteProgressionAggregates } = await import("../lib/seasonal/daily-aggregates.ts");
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  materializeRegularProgression(db);
  const insert = db.prepare(`INSERT INTO progression_snapshots
    (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,stats_json)
    VALUES ('regular','persistent',?,?,?,?, 'x',?)`);
  for (const aid of [1,2,3]) for (const [i,raids] of [1,10,11,20,21].entries()) {
    insert.run(aid,(i+1)*day,(i+1)*day,(i+1)*day,stats((i+1)*100+aid,raids));
  }
  materializeRegularProgression(db);
  const prepare = db.prepare.bind(db);
  const sql=[];
  t.mock.method(db,"prepare",(query)=>{sql.push(query);return prepare(query);});
  const content=()=>({daily:prepare("SELECT * FROM daily_aggregates ORDER BY kind,bucket_min").all(),
    scores:prepare("SELECT id,tempo_score,form_score,score_sample_n FROM progression_intervals ORDER BY id").all()});
  const clean=()=>assert.equal(prepare("SELECT COUNT(*) AS n FROM sqlite_temp_master WHERE name LIKE 'progression_%'").get().n,0);
  refreshSqliteProgressionAggregates(db,"regular","persistent");
  const full=content(); clean();
  assert.equal(sql.filter(query=>query.includes("json_extract")&&query.includes("FROM progression_intervals i")).length,1);
  sql.length=0;
  refreshSqliteProgressionAggregates(db,"regular","persistent",10);
  assert.deepEqual(content(),full); clean();
  assert.equal(sql.some(query=>query.includes("CREATE TEMP TABLE progression_interval_source")),false);
  const beforeGeneration=prepare("SELECT generation FROM progression_materializations WHERE mode='regular'").get().generation;
  db.exec("CREATE TRIGGER reject_daily BEFORE INSERT ON daily_aggregates BEGIN SELECT RAISE(ABORT,'reject daily'); END");
  assert.throws(()=>refreshSqliteProgressionAggregates(db,"regular","persistent"),/reject daily/);
  assert.deepEqual(content(),full); clean();
  assert.equal(prepare("SELECT generation FROM progression_materializations WHERE mode='regular'").get().generation,beforeGeneration);
  db.exec("DROP TRIGGER reject_daily");
  refreshSqliteProgressionAggregates(db,"regular","persistent"); assert.deepEqual(content(),full); clean();
});

test("native persistent history normalization matches Node without mutating other identities", async () => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const bin = rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test history normalization");
  const temp = mkdtempSync(join(tmpdir(),"rust-normalize-history-"));
  const nativePath = join(temp,"native.db"), oraclePath = join(temp,"oracle.db"), absent = join(temp,"absent.db");
  const native = new DatabaseSync(nativePath), oracle = new DatabaseSync(oraclePath);
  const iso = Date.parse("2026-02-01T20:59:00Z");
  const first = 12567, second = 481, excluded = 1890;
  const stats = (raids, options = {}) => ({ nickname:"Synthetic", hoursPlayed:100 + raids / 3,
    experience:1000 + raids * 100, pmcRaids:raids,scavRaids:3,pmcSurvived:raids / 2,
    pmcDeaths:raids / 2,pmcKills:raids * 2,killedPmc:raids, ...options });
  const targets = ["progression_snapshots","progression_intervals","player_profiles","progression_normalizations","progression_personal_revisions"];
  const inspect = (db,target) => db.prepare(`SELECT * FROM ${target} ORDER BY mode,cycle_id,aid`).all();
  const snapshots = db => Object.fromEntries(targets.map(name => [name,inspect(db,name)]));
  const run = (mode,aid,path=nativePath) => spawnSync(bin,["normalize-persistent-progression",path,mode,String(aid)], {
    encoding:"utf8",timeout:5000,env:{...process.env,PATH:""},stdio:"pipe",
  });
  const success = (mode,aid) => {
    const result = run(mode,aid);
    assert.equal(result.status,0,result.stderr);
    return JSON.parse(result.stdout);
  };
  try {
    for (const db of [native,oracle]) {
      createSqliteProgressionStore(db);
      db.prepare("INSERT INTO excluded_players (aid,reason,created_at) VALUES(?,'fixture',?)").run(excluded,iso);
      const put = db.prepare(`INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,
        captured_at,local_date,series_id,nickname,stats_json) VALUES(?,'persistent',?,?,?,?,'legacy',99,?,?)`);
      const input = (mode,aid,offset,value,compact=false) => {
        const version=iso+offset;
        const encoded = compact ? encodeStorageJson({ ...value, filler:"repeat".repeat(1500) })
          : typeof value === "string" ? value : JSON.stringify(value);
        if (compact) assert.ok(JSON.parse(encoded).__tarkovstats_storage, "fixture must exercise the compressed envelope");
        put.run(mode,aid,version,version,version+205,"Stored fallback",encoded);
      };
      input("regular",first,0,stats(2),true);
      input("regular",first,60_000,stats(4));
      input("regular",first,day*2,stats(8,{ hoursPlayed:"107.5",nickname:"" }));
      input("regular",first,day*3,stats(9,{ scavRaids:2 }));
      input("regular",first,day*4,stats(1));
      input("regular",first,day*5,"bad-json");
      input("regular",first,day*6,stats(3,{ nickname:"復元" }),true);
      input("pve",first,0,stats(40));
      input("pve",first,day,stats(43));
      input("pve",first,day*2,stats(50));
      input("regular",second,0,stats(5));
      input("regular",second,day,stats(7));
      input("pve",excluded,0,stats(1));
      input("pve",excluded,day,stats(2));
    }
    const before = snapshots(native);
    for (const [mode,aid] of [["regular",first],["pve",first],["pve",excluded]]) {
      const expected = materializePersistentProgression(oracle,mode,aid,{refreshAggregates:false});
      assert.deepEqual(success(mode,aid),expected);
      assert.deepEqual(snapshots(native),snapshots(oracle));
    }
    const dates = native.prepare("SELECT local_date,series_id FROM progression_snapshots WHERE mode='regular' AND aid=? ORDER BY id").all(first);
    assert.equal(dates[0].local_date,"2026-02-01");
    assert.equal(dates[1].local_date,"2026-02-02");
    const statuses=native.prepare("SELECT status FROM progression_intervals WHERE mode='regular' AND aid=? ORDER BY ended_at").all(first).map(row=>row.status);
    assert.deepEqual(statuses,["valid","valid","schema_anomaly","reset","schema_anomaly","schema_anomaly"]);
    assert.equal(native.prepare("SELECT confirmed_banned FROM player_profiles WHERE mode='pve' AND aid=?").get(excluded).confirmed_banned,1);
    assert.deepEqual(inspect(native,"progression_snapshots").filter(row=>row.aid===second),before.progression_snapshots.filter(row=>row.aid===second));
    const final = snapshots(native);
    assert.deepEqual(success("regular",first),{snapshots:7,intervals:6});
    assert.deepEqual(success("pve",987),{snapshots:0,intervals:0});
    assert.deepEqual(snapshots(native),final,"rerunning is idempotent and a missing identity is a no-op");
    native.exec("CREATE TRIGGER fail_personal_intervals BEFORE INSERT ON progression_intervals WHEN NEW.aid=481 BEGIN SELECT RAISE(ABORT,'normalization fixture failure'); END");
    const failure=run("regular",second);
    assert.equal(failure.status,1);
    assert.match(failure.stderr,/normalization fixture failure/);
    assert.deepEqual(snapshots(native),final,"all snapshot and profile changes rolled back on failure");
    native.exec("BEGIN IMMEDIATE");
    try { assert.equal(run("regular",first).status,75); }
    finally { native.exec("ROLLBACK"); }

    assert.equal(run("seasonal",first).status,2);
    assert.equal(run("regular",first,absent).status,1);
    assert.equal(existsSync(absent),false);
  } finally { native.close(); oracle.close(); rmSync(temp,{recursive:true,force:true}); }
});

test("native snapshot capture matches stored contracts across repairs, resets, compression and rollback", async () => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { decodeStorageJson } = await import("../lib/storage-json.ts");
  const bin = rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test persistent capture");
  const dir = mkdtempSync(join(tmpdir(),"rust-persistent-capture-"));
  const nativePath = join(dir,"native.db"), oraclePath = join(dir,"oracle.db"), absent = join(dir,"missing.db");
  const native = new DatabaseSync(nativePath), oracle = new DatabaseSync(oraclePath);
  const versions = Date.parse("2026-02-01T20:59:00Z");
  const aid = 44901, toFail = 502;
  const stats=(raids,extra={})=>({nickname:"Fixture",side:"Usec",level:5,prestige:0,
    experience:1279 + 119*raids,hoursPlayed:35 + raids/3,totalRaids:raids+3,pmcRaids:raids,
    scavRaids:3,survivedRaids:raids/2,deaths:raids/2,pmcSurvived:raids/2,pmcDeaths:raids/2,
    totalKills:raids*2,pmcKills:raids*2,killedPmc:raids,pmcKilledPmc:raids,pmcKdRatio:2,pvpStatsKnown:true,
    runThrough:0,longestWinStreak:2,achievementsCount:2,pvpStatsParserVersion:1,...extra});
  const input=(offset,raids,options={})=>({aid,achievementIds:["a","b"],upstreamUpdatedAt:versions+offset,
    capturedAt:versions+offset+250,stats:stats(raids,options)});
  const run=(mode,value,flag="false",path=nativePath)=>spawnSync(bin,["capture-persistent-snapshot",path,mode],{
    input:JSON.stringify(value),encoding:"utf8",timeout:5000,env:{...process.env,PATH:"",STORAGE_JSON_COMPRESSION:flag},stdio:"pipe",
  });
  const targets=["progression_snapshots","progression_intervals","player_profiles","progression_normalizations","progression_personal_revisions"];
  const captureState=db=>Object.fromEntries(targets.map(table=>[table,db.prepare(`SELECT * FROM ${table} ORDER BY mode,cycle_id,aid`)
    .all().map(row=>{ if ("stats_json" in row && row.stats_json!=="bad-storage") row.stats_json=decodeStorageJson(row.stats_json); return row; })]));
  try {
    createSqliteProgressionStore(native);
    const regular=createSqliteProgressionStore(oracle,"regular"), pve=createSqliteProgressionStore(oracle,"pve");
    const verify = async (mode,entry,expect,compress=false) => {
      const expected=await (mode==="pve"?pve:regular).recordSnapshot(entry);
      assert.equal(expected.status,expect);
      const result=run(mode,entry,String(compress));
      assert.equal(result.status,0,result.stderr);
      assert.deepEqual(JSON.parse(result.stdout),expected);
      assert.deepEqual(captureState(native),captureState(oracle));
    };
    await verify("regular",input(0,4,{filler:"same".repeat(1500)}),"baseline",true);
    assert.ok(JSON.parse(native.prepare("SELECT stats_json FROM progression_snapshots WHERE mode='regular'").get().stats_json).__tarkovstats_storage,
      "storage compression must exercise the dual-readable envelope");
    await verify("pve",input(0,20),"baseline");
    assert.equal(JSON.parse(native.prepare("SELECT stats_json FROM progression_snapshots WHERE mode='pve'").get().stats_json).__tarkovstats_storage,undefined);
    await verify("regular",input(60_000,8),"progression");
    await verify("regular",input(60_000,8,{pvpStatsParserVersion:3,pmcKilledPmc:9,level:6,prestige:1,longestWinStreak:4}),"duplicate");
    const staticValues = () => Object.values(native.prepare("SELECT level,prestige,longest_win_streak FROM progression_snapshots WHERE mode='regular' ORDER BY id DESC LIMIT 1").get());
    assert.deepEqual(staticValues(), [6,1,4], "new accepted parser updates the denormalized snapshot");
    for (const db of [native,oracle]) db.prepare("UPDATE progression_snapshots SET stats_json=json_set(stats_json,'$.pvpStatsParserVersion','3') WHERE mode='regular' AND upstream_updated_at=?").run(versions+60_000);
    await verify("regular",input(60_000,8,{pvpStatsParserVersion:2,pmcKilledPmc:2}),"duplicate");
    assert.deepEqual(staticValues(), [6,1,4], "older parser cannot overwrite accepted static values");
    const noStatic = input(60_000,8,{pvpStatsParserVersion:4,pmcKilledPmc:9,level:undefined,prestige:null,longestWinStreak:undefined});
    // The historic capture API accepts partially projected statistics. Omission
    // is not a new scalar observation, not an instruction to erase known history.
    await verify("regular",noStatic,"duplicate");
    assert.deepEqual(staticValues(), [6,1,4], "absent optional fields preserve the previous scalars");
    assert.equal(decodeStorageJson(native.prepare("SELECT stats_json FROM progression_snapshots WHERE mode='regular' ORDER BY id DESC LIMIT 1").get().stats_json).pmcKilledPmc,9);
    await verify("regular",input(25_000,7),"stale");
    await verify("regular",input(day*2,10,{scavRaids:2}),"schema_anomaly");
    await verify("regular",input(day*3,2),"reset");
    for (const db of [native,oracle]) db.prepare("UPDATE progression_snapshots SET stats_json='bad-storage' WHERE mode='regular' AND upstream_updated_at=?").run(versions+day*3);
    await verify("regular",input(day*3,2,{pvpStatsParserVersion:4}),"duplicate");
    await verify("regular",input(day*4,5),"progression");
    await verify("pve",input(day*4,25),"progression");

    const saved=captureState(native);
    native.exec("CREATE TRIGGER reject_native_capture BEFORE INSERT ON player_profiles WHEN NEW.aid=502 BEGIN SELECT RAISE(ABORT,'fixture capture failed'); END");
    const rolledBack=run("regular",{...input(day*5,1),aid:toFail});
    assert.equal(rolledBack.status,1);
    assert.match(rolledBack.stderr,/fixture capture failed/);
    assert.deepEqual(captureState(native),saved);
    assert.equal(run("regular",input(day*6,1,{pmcRaids:-2})).status,1);
    assert.equal(run("arena",input(day*6,1)).status,2);
    assert.equal(run("regular",input(day*6,1),"false",absent).status,1);
    assert.equal(existsSync(absent),false);
    native.exec("BEGIN IMMEDIATE");
    try {assert.equal(run("pve",input(day*6,31)).status,75);}
    finally {native.exec("ROLLBACK");}
    assert.deepEqual(captureState(native),saved);
  } finally {native.close(); oracle.close(); rmSync(dir,{recursive:true,force:true});}
});

test("native version-checked public capture parses and stores raw PvP/PvE without Node", async () => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { parseProfileStats, PVE_SKILL_CUTOFF_SECONDS, PLAYER_LEVELS_V2026_07_22 } = await import("../lib/tarkov-api.ts");
  const { decodeStorageJson } = await import("../lib/storage-json.ts");
  const bin=rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test public capture");
  const dir=mkdtempSync(join(tmpdir(),"rust-public-capture-"));
  const file=join(dir,"capture.db"),missing=join(dir,"missing.db");
  const db=new DatabaseSync(file);
  const aid=94103,expected=1_800_000_000_000;
  const levels=[...PLAYER_LEVELS_V2026_07_22].reverse();
  const profile={ aid:String(aid),updated:String(expected-1000),
    info:{nickname:"raw fixture",experience:10100,side:"Usec",prestigeLevel:1},
    pmcStats:{ eft:{ totalInGameTime:1_000_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:6},{Key:["Deaths"],Value:2},
      {Key:["Kills"],Value:9},{Key:["KilledPmc"],Value:3},
      {Key:["ExitStatus","Survived","Pmc"],Value:4},
    ]}}},
    skills:{ Common:[{Id:"skill",Progress:1,LastAccess:PVE_SKILL_CUTOFF_SECONDS}] },
    achievements:{z:12,"2":25,b:20,"1":22,a:11},
  };
  const call=(mode,obj=profile,path=file,observed=expected,id=aid)=>spawnSync(bin,
    ["capture-public-profile",path,mode,String(id),String(observed)],{
      input:JSON.stringify({profile:obj,levels,capturedAt:expected+60_000}),
      encoding:"utf8",timeout:5000,env:{...process.env,PATH:""},stdio:"pipe",
    });
  const result=(reply)=>{
    assert.equal(reply.status,0,reply.stderr);
    return JSON.parse(reply.stdout);
  };
  try {
    createSqliteProgressionStore(db);
    const cases=[
      [{...profile,updated:expected-1001},{state:"stale",actualUpdatedAt:expected-1001}],
      [{...profile,updated:null},{state:"stale",actualUpdatedAt:null}],
      [{...profile,skills:{Common:[{Id:"old",Progress:1,LastAccess:PVE_SKILL_CUTOFF_SECONDS-1}]}},
        {state:"skipped_before_cutoff",lastSkillAccess:PVE_SKILL_CUTOFF_SECONDS-1,profileUpdatedAt:expected}],
      [{...profile,skills:{Common:[{Id:"ignored",Progress:0,LastAccess:expected}]}},
        {state:"skipped_missing_skill_date",lastSkillAccess:null,profileUpdatedAt:expected}],
    ];
    for (const [source,reply] of cases) assert.deepEqual(result(call("pve",source,missing)),reply);
    assert.equal(existsSync(missing),false,"rejected/old/newer but ineligible inputs do not open SQLite");
    const wrong=call("regular",{...profile,aid:aid+1},missing);
    assert.equal(wrong.status,1);
    assert.match(wrong.stderr,/public profile identity mismatch/);
    const wrongPve=call("pve",{...profile,skills:{}},missing);
    assert.equal(wrongPve.status,1);
    assert.match(wrongPve.stderr,/public PvE profile schema mismatch/);
    assert.equal(existsSync(missing),false);
    assert.deepEqual(result(call("regular")),{state:"updated",profileUpdatedAt:expected});
    assert.deepEqual(result(call("regular")),{state:"duplicate",profileUpdatedAt:expected});
    assert.deepEqual(result(call("pve")),{state:"updated",profileUpdatedAt:expected});
    const rows=db.prepare("SELECT mode,aid,stats_json,achievements,upstream_updated_at,captured_at FROM progression_snapshots ORDER BY mode").all();
    assert.deepEqual(rows.map(row=>row.mode),["pve","regular"]);
    const modeled=parseProfileStats({...profile,updated:expected},levels);
    for(const row of rows){
      assert.deepEqual(decodeStorageJson(row.stats_json),modeled);
      assert.deepEqual(JSON.parse(row.achievements),Object.keys(profile.achievements));
      assert.equal(row.aid,aid);
      assert.equal(row.upstream_updated_at,expected);
      assert.equal(row.captured_at,expected+60_000);
    }
    const seconds={...profile,updated:Math.floor(expected/1000)+2};
    assert.deepEqual(result(call("pve",seconds)),{state:"updated",profileUpdatedAt:expected+2000});
    assert.equal(db.prepare("SELECT count(*) n FROM progression_intervals WHERE mode='pve'").get().n,1);
    assert.equal(db.prepare("SELECT count(*) n FROM progression_intervals WHERE mode='regular'").get().n,0);
    assert.equal(call("arena").status,2);
  } finally {db.close();rmSync(dir,{recursive:true,force:true});}
});

test("native PvE bootstrap matches the current stored-profile import and full aggregate refresh", async () => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { decodeStorageJson } = await import("../lib/storage-json.ts");
  const bin = rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test PvE seeding");
  const dir = mkdtempSync(join(tmpdir(),"rust-pve-seed-"));
  const sourcePath=join(dir,"players.db"), tsPath=join(dir,"oracle.db"), rustPath=join(dir,"rust.db"), missing=join(dir,"missing.db");
  const input=new DatabaseSync(sourcePath), a=new DatabaseSync(tsPath), b=new DatabaseSync(rustPath);
  const ts=Date.parse("2026-07-12T21:30:00Z");
  const stored=(xp,raids)=>({...JSON.parse(stats(xp,raids)), nickname:"PvE example", side:"USEC", profileDetails:"long ".repeat(120)});
  const call=(env={},history=rustPath)=>spawnSync(bin,["seed-pve-progression-baselines",sourcePath,history],{
    env:{...process.env,PATH:"",STORAGE_JSON_COMPRESSION:"true",...env}, encoding:"utf8",
  });
  const image=(db)=>{
    const queries={
      progression_snapshots:"SELECT * FROM progression_snapshots ORDER BY id",
      progression_intervals:"SELECT * FROM progression_intervals ORDER BY id",
      player_profiles:"SELECT * FROM player_profiles ORDER BY mode,aid",
      progression_personal_revisions:"SELECT * FROM progression_personal_revisions ORDER BY mode,aid",
      progression_normalizations:"SELECT * FROM progression_normalizations ORDER BY mode,aid",
      progression_materializations:"SELECT mode,cycle_id,generation,score_version FROM progression_materializations ORDER BY mode",
      daily_aggregates:"SELECT * FROM daily_aggregates ORDER BY mode,cycle_id,local_date,kind,dimension,bucket_min",
    };
    return Object.fromEntries(Object.entries(queries).map(([table,sql])=>[table,db.prepare(sql).all().map(row=>{
      const plain={...row};
      if ("stats_json" in plain) plain.stats_json=decodeStorageJson(plain.stats_json);
      return plain;
    })]));
  };
  try {
    input.exec("CREATE TABLE mode_players(mode TEXT,aid INTEGER,profile_updated_at INTEGER,fetched_at INTEGER,stats_json TEXT,achievements TEXT)");
    const add=input.prepare("INSERT INTO mode_players VALUES(?,?,?, ?,?,?)");
    add.run("pve",601,ts,ts+100,encodeStorageJson(stored(10100,14)), '["first",7,"z"]');
    add.run("pve",602,ts,ts+100,JSON.stringify(stored(19100,34)), "{broken");
    add.run("pve",603,0,ts+100,JSON.stringify(stored(14000,14)), "[]");
    add.run("pve",604,ts,ts+100,"{bad", "[]");
    add.run("pve",605,ts,ts+100,JSON.stringify({...stored(20200,15),pmcDeaths:-1}),"[]");
    add.run("pve",10,ts+day,ts+day+100,JSON.stringify(stored(123000,150)),"[]");
    add.run("arena",606,ts,ts+100,JSON.stringify(stored(18000,24)),"[]");
    for(const db of [a,b]) {
      const pve=createSqliteProgressionStore(db,"pve"), regular=createSqliteProgressionStore(db,"regular");
      db.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(602,'synthetic',1)");
      for(const aid of Array.from({length:34},(_,i)=>10+i)) {
        await pve.recordSnapshot({aid,upstreamUpdatedAt:ts-day,capturedAt:ts-day+1,achievementIds:[],stats:stored(10000+aid,8)});
        await pve.recordSnapshot({aid,upstreamUpdatedAt:ts,capturedAt:ts+1,achievementIds:["a"],stats:stored(23000+aid,12+aid%4)});
      }
      await regular.recordSnapshot({aid:601,upstreamUpdatedAt:ts,capturedAt:ts+1,achievementIds:["pvp"],stats:stored(23100,16)});
    }
    const before=image(b);
    const notFound = call({},missing);
    assert.notEqual(notFound.status,0);
    assert.equal(existsSync(missing),false);
    b.exec("CREATE TRIGGER reject_pve_aggregate BEFORE INSERT ON progression_materializations WHEN NEW.mode='pve' BEGIN SELECT RAISE(ABORT,'forced publish rollback'); END");
    const failed=call();
    assert.notEqual(failed.status,0);
    assert.match(failed.stderr,/forced publish rollback/);
    assert.deepEqual(image(b),before);
    b.exec("DROP TRIGGER reject_pve_aggregate");
    const expected=seedPveProgressionBaselines(a,input);
    const actual=call();
    assert.equal(actual.status,0,actual.stderr);
    assert.deepEqual(JSON.parse(actual.stdout),expected);
    assert.deepEqual(expected,{scanned:6,inserted:2,skipped:4});
    assert.deepEqual(image(b),image(a));
    const completed = image(b);
    assert.ok(completed.daily_aggregates.length > 0);
    assert.equal(completed.progression_intervals.filter(row=>row.aid===601||row.aid===602).length,0);
    assert.equal(completed.player_profiles.find(row=>row.aid===602).confirmed_banned,1);
    const repeat=call();
    assert.equal(repeat.status,0,repeat.stderr);
    assert.deepEqual(JSON.parse(repeat.stdout),{scanned:6,inserted:0,skipped:6});
    assert.deepEqual(image(b),completed);
  } finally { input.close(); a.close(); b.close(); rmSync(dir,{recursive:true,force:true});}
});
