import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import test from "node:test";
const { DatabaseSync } = await import("node:sqlite");
const publication = await import("../lib/leaderboard/publication.ts");
const { createLeaderboardReader } = await import("../lib/leaderboard/service.ts");
const { materializeCandidate } = await import("../lib/leaderboard/materialize.ts");

const config = { scope: "regular", mode: "regular" as const, arenaMode: null, cycleId: null,
  primaryMetric: "performance" as const, minimumSample: 6, activityCutoffMs: 100,
  arpSeasonId: null, arpSourceConfirmed: false };
const formula = { killsWeight: .4, kdWeight: .3, killsPerMatchWeight: .3, smoothing: 20,
  referenceTotalKills: 500, referenceKillsPerMatch: 1, referenceDeathsPerMatch: .5 };
const source = (aid: number, kills = 121 - aid, activityAt = 101) => ({
  aid, nickname: `P${aid}`, sourceUpdatedAt: 1, parserVersion: 0, activityAt,
  activitySource: "skill" as const, matches: 20, kills, deaths: 10, hours: 10_000 + aid,
  currentArp: null, bestArp: null,
});

function generation(rows = [...Array.from({ length: 119 }, (_, index) => source(index + 1)),
  { ...source(120), matches: 2 }]) {
  const candidates = rows.map((row) => materializeCandidate(row, { config, formula }));
  return { members: candidates.map((item) => item.member), orders: candidates.flatMap((item) => item.orders) };
}

// The shared baseline every test below starts from: a fresh schema, the seasonal
// exclusion tables the seasonal publication reads, and one published regular
// generation. Declared here rather than left as a side effect of the first test,
// so any single test runs on its own.
function createPublicationDatabase() {
  const database = new DatabaseSync(":memory:");
  database.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
  database.exec(`CREATE TABLE seasonal_excluded(aid INTEGER PRIMARY KEY);
    CREATE TABLE seasonal_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,confirmed_banned INTEGER,
      PRIMARY KEY(mode,cycle_id,aid))`);
  publication.initializeLeaderboardSchema(database);
  const base = generation();
  publication.publishLeaderboardScope(database, config.scope,
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, base.members, base.orders, 90, 100);
  return database;
}

let db = createPublicationDatabase();
test.beforeEach(() => { db.close(); db = createPublicationDatabase(); });

// Presence alone is not enough: a plain index would also pass, so require the
// ordinal constraint to reject an actual duplicate after every permutation.
function assertOrdinalIndexEnforces() {
  assert.ok(db.prepare("SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_leaderboard_order_ordinal'").get());
  assert.throws(() => db.prepare(`INSERT INTO leaderboard_order
    (scope,generation,sort,aid,ordinal,k1,k2,k3,k4,k5,stable_key) VALUES (?,?,?,?,1,0,0,0,0,0,?)`)
    .run("regular", 100, "primary", 900_001, 900_001), /UNIQUE constraint failed/);
}

test("ordinary PvP and PvE top pages keep the same live-ban ranks as the personalized reader", () => {
  for (const mode of ["regular", "pve"] as const) {
    const scope = { ...config, mode, scope: mode };
    const local = new DatabaseSync(":memory:");
    try {
      local.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
      publication.initializeLeaderboardSchema(local);
      const candidates = Array.from({ length: 80 }, (_, i) => {
        const base = source(i + 1, 100 - i);
        return materializeCandidate({ ...base, matches: i % 13 === 0 ? 2 : base.matches }, { config: scope, formula });
      });
      publication.publishLeaderboardScope(local, mode, {
        formulaVersion: 2, params: { ...scope, formula }, meta: {},
      }, candidates.map(entry => entry.member), candidates.flatMap(entry => entry.orders), 90, 100);
      const reader = createLeaderboardReader(local, "excluded_players");
      const assertPages = () => {
        for (const sort of ["primary", "score", "kd", "killsPerMatch", "kills", "hours"] as const) {
          for (const dir of ["asc", "desc"] as const) {
            const top = reader.readPage(scope, sort, null, 500, null, 101, undefined, undefined, dir);
            // An unpublished subject cannot trigger an overlay; the original
            // personalized read still calculates counts and ordinals separately.
            const oracle = reader.readPage(scope, sort, 99_999, 500, null, 101, undefined, undefined, dir);
            assert.ok(top);
            assert.deepEqual(top, oracle, `${mode}/${sort}/${dir}`);
          }
        }
      };
      assertPages();
      local.exec("INSERT INTO excluded_players VALUES (1), (2), (37), (50)");
      assertPages();
      local.exec("DELETE FROM excluded_players WHERE aid=2");
      assertPages();
      const changed = materializeCandidate({ ...source(17, 9999), sourceUpdatedAt: 2 }, { config: scope, formula });
      publication.updateLeaderboardScope(local, mode, 100, {
        formulaVersion: 2, params: { ...scope, formula }, meta: {},
      }, [{ aid: 17, ...changed }], 200);
      assertPages();
      const top = reader.readPage(scope, "primary", null, 500);
      assert.equal(top?.top[0]?.aid, 17);
      publication.beginLeaderboardPublication(local, mode, Date.now() + 1);
      assert.equal(reader.readPage(scope, "primary", null, 500)?.meta.publicationStatus, "publishing");
    } finally { local.close(); }
  }
});

test("ascending pages read the global tail and preserve ranks with bans and fresh overlays", () => {
  const local = new DatabaseSync(":memory:");
  try {
    local.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    publication.initializeLeaderboardSchema(local);
    const rows = Array.from({ length: 620 }, (_, i) => source(i + 1, 1000 - i));
    const initial = generation(rows);
    publication.publishLeaderboardScope(local, config.scope,
      { formulaVersion: 2, params: { ...config, formula }, meta: {} }, initial.members, initial.orders, Date.now());
    const reader = createLeaderboardReader(local, "excluded_players");
    const ascending = (sort: "primary" | "score" | "kills" | "kd" | "killsPerMatch" | "hours", aid: number | null = null,
      candidate?: ReturnType<typeof materializeCandidate>) =>
      reader.readPage(config, sort, aid, aid == null ? 500 : 100, candidate, Date.now(), undefined, undefined, "asc")!;
    for (const sort of ["primary", "score", "kd", "kills", "killsPerMatch"] as const) {
      const page = ascending(sort);
      assert.equal(page.top.length, 500);
      assert.equal(page.top[0].aid, 620);
      assert.equal(page.top[0].position, 620);
      assert.equal(page.top.at(-1)?.aid, 121);
    }
    assert.equal(ascending("hours").top[0].aid, 1);
    // Hours have the opposite ordering from the performance rank.
    assert.equal(ascending("hours").top[0].primaryRank, 1);
    local.exec("INSERT INTO excluded_players VALUES (620)");
    assert.equal(ascending("kills").top[0].aid, 619);
    assert.equal(ascending("kills").top[0].position, 619);
    const banned = ascending("kills", 620);
    assert.equal(banned.subject?.status, "excluded");
    assert.equal(banned.top[0].aid, 619);
    const demoted = materializeCandidate({ ...rows[599], kills: 0, sourceUpdatedAt: 2 }, { config, formula });
    const low = ascending("kills", 600, demoted);
    assert.equal(low.top[0].aid, 600);
    assert.equal(low.subject?.position, 619);
    assert.equal(low.around?.filter((row) => row.aid === 600).length, 1);
    assert.ok(low.around?.every((row, i, all) => i === 0 || row.position! < all[i - 1].position!));
    const promoted = materializeCandidate({ ...rows[599], kills: 2000, sourceUpdatedAt: 2 }, { config, formula });
    const high = ascending("kills", 600, promoted);
    assert.equal(high.subject?.position, 1);
    assert.equal(high.top.some((row) => row.aid === 600), false);
    const inactive = materializeCandidate({ ...rows[599], activityAt: 99, sourceUpdatedAt: 2 }, { config, formula });
    const removed = ascending("kills", 600, inactive);
    assert.equal(removed.top.length, 100);
    assert.equal(removed.top.some((row) => row.aid === 600), false);
    assert.equal(removed.subject?.position, null);
    const saved = ascending("kills", 600);
    assert.equal(saved.around?.filter((row) => row.aid === 600).length, 1);
    assert.ok(saved.around?.every((row, i, all) => i === 0 || row.position! < all[i - 1].position!));
  } finally {
    local.close();
  }
});

test("BlastGang score ranks independently of ARP and responds to hours-only changes", () => {
  const local = new DatabaseSync(":memory:");
  try {
    local.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    publication.initializeLeaderboardSchema(local);
    const blast = { ...config, scope: "arena:blastGang:initial", mode: "arena" as const,
      arenaMode: "blastGang" as const, primaryMetric: "arp" as const,
      arpSeasonId: "initial", arpSourceConfirmed: true };
    const rows = [
      { ...source(1, 600), deaths: 1, matches: 6, hours: 3, bestArp: 2000 },
      { ...source(2, 400), deaths: 100, matches: 200, hours: 100, bestArp: 1500 },
    ];
    const candidates = rows.map((row) => materializeCandidate(row, { config: blast, formula }));
    const metadata = { formulaVersion: 3, params: { ...blast, formula }, meta: {} };
    publication.publishLeaderboardScope(local, blast.scope, metadata,
      candidates.map((candidate) => candidate.member), candidates.flatMap((candidate) => candidate.orders), 90, 100);
    const reader = createLeaderboardReader(local, "excluded_players");
    assert.equal(reader.readPage(blast, "primary", null, 100)?.top[0].aid, 1);
    assert.equal(reader.readPage(blast, "score", null, 100)?.top[0].aid, 2);
    assert.equal(reader.readPage(blast, "score", null, 100, null, Date.now(), undefined, undefined, "asc")?.top[0].aid, 1);
    const changed = materializeCandidate({ ...rows[0], hours: 1000, sourceUpdatedAt: 2 }, { config: blast, formula });
    assert.equal(reader.readPage(blast, "score", 1, 100, changed)?.subject?.position, 1);
    const generation = Number(local.prepare("SELECT generation FROM leaderboard_current").get()!.generation);
    publication.updateLeaderboardScope(local, blast.scope, generation, metadata, [{ aid: 1, ...changed }], 200);
    assert.equal(reader.readPage(blast, "score", null, 100)?.top[0].aid, 1);
    assert.equal(reader.readPage(blast, "primary", null, 100)?.top[0].aid, 1);
    const missing = materializeCandidate({ ...rows[0], hours: null, sourceUpdatedAt: 3 }, { config: blast, formula });
    publication.updateLeaderboardScope(local, blast.scope, generation, metadata, [{ aid: 1, ...missing }], 300);
    assert.deepEqual(reader.readPage(blast, "score", null, 100)?.top.map((row) => row.aid), [2]);
    assert.equal(reader.readPage(blast, "primary", null, 100)?.top[0].aid, 1);
  } finally {
    local.close();
  }
});

test("publication assigns stable ordinals, swaps atomically, and keeps the previous generation on failure", () => {
  const first = generation();
  publication.publishLeaderboardScope(db, config.scope, { formulaVersion: 2, params: { ...config, formula }, meta: {} },
    first.members, first.orders, 90, 100);
  const current = db.prepare("SELECT generation FROM leaderboard_current WHERE scope='regular'").get()!.generation;
  assert.equal(db.prepare("SELECT ordinal FROM leaderboard_order WHERE sort='primary' AND aid=1").get()!.ordinal, 1);
  db.exec(`CREATE TRIGGER fail_leaderboard_order BEFORE INSERT ON leaderboard_order
    WHEN NEW.aid=999 BEGIN SELECT RAISE(ABORT,'fixture failure'); END`);
  const failed = generation([source(999)]);
  assert.throws(() => publication.publishLeaderboardScope(db, config.scope,
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, failed.members, failed.orders, 101, 102));
  assert.equal(db.prepare("SELECT generation FROM leaderboard_current WHERE scope='regular'").get()!.generation, current);
  assert.equal(db.prepare("SELECT 1 FROM temp.sqlite_temp_master WHERE name='leaderboard_rank_work'").get(), undefined);
  db.exec("DROP TRIGGER fail_leaderboard_order");
});

test("live bans compress ranks and focused view keeps two independent 100-row lists", () => {
  db.exec("INSERT INTO excluded_players VALUES (1),(20)");
  const reader = createLeaderboardReader(db, "excluded_players");
  const rank = reader.readRank(config, 21);
  assert.equal(rank?.subject.primaryRank, 19);
  const page = reader.readPage(config, "primary", 60, 100);
  assert.equal(page?.top.length, 100);
  assert.equal(page?.around?.length, 100);
  assert.equal(page?.top.some((row) => row.aid === 1 || row.aid === 20), false);
  assert.equal(page?.around?.filter((row) => row.selected).length, 1);
});

test("fresh overlay replaces old self once and removal-only overlay cannot resurrect it", () => {
  const reader = createLeaderboardReader(db, "excluded_players");
  const promoted = materializeCandidate({ ...source(60, 10_000), sourceUpdatedAt: 2 }, { config, formula });
  const page = reader.readPage(config, "primary", 60, 100, promoted);
  assert.equal(page?.subject?.primaryRank, 1);
  assert.equal(page?.around?.filter((row) => row.aid === 60).length, 1);
  assert.equal(page?.top.filter((row) => row.aid === 60).length, 1);

  const inactive = materializeCandidate({ ...source(60), sourceUpdatedAt: 3, activityAt: 99 }, { config, formula });
  const removed = reader.readPage(config, "primary", 60, 100, inactive);
  assert.equal(removed?.subject?.status, "inactive");
  assert.equal(removed?.subject?.primaryRank, null);
  assert.equal(removed?.around, null);
  assert.equal(removed?.top.some((row) => row.aid === 60), false);
});

test("reader rejects mismatched generations/config and refreshes on metric-version changes", () => {
  const reader = createLeaderboardReader(db, "excluded_players");
  assert.equal(reader.snapshot({ ...config, minimumSample: 7 }), null);
  assert.equal(reader.readPage(config, "primary", 60, 100, null, Date.now(), 999), null);

  const changedMetric = materializeCandidate(source(60), { config, formula });
  changedMetric.member.metricVersion += 1;
  changedMetric.member.status = "inactive";
  changedMetric.member.score = null;
  changedMetric.orders = [];
  const removed = reader.readPage(config, "primary", 60, 100, changedMetric);
  assert.equal(removed?.subject?.status, "inactive");
  assert.equal(removed?.subject?.primaryRank, null);
  assert.equal(removed?.top.some((row) => row.aid === 60), false);
});

test("an excluded focused subject is never restored from its saved member", () => {
  db.exec("INSERT INTO excluded_players VALUES (60)");
  const reader = createLeaderboardReader(db, "excluded_players");
  const page = reader.readPage(config, "primary", 60, 100, materializeCandidate(source(60, 10_000), { config, formula }));
  assert.equal(page?.subject?.status, "excluded");
  assert.equal(page?.subject?.primaryRank, null);
  assert.equal(page?.around, null);
  assert.equal(page?.top.some((row) => row.aid === 60), false);
  const rank = reader.readRank(config, 60, materializeCandidate(source(60, 10_000), { config, formula }));
  assert.equal(rank?.subject.status, "excluded");
  db.exec("DELETE FROM excluded_players WHERE aid=60");
});

test("a current-cycle confirmed ban is excluded immediately from a Seasonal publication", () => {
  db.exec("INSERT INTO seasonal_profiles VALUES ('seasonal','s1',201,0),('seasonal','s1',202,0)");
  const seasonalConfig = { ...config, scope: "seasonal:s1", mode: "pvp-season" as const, cycleId: "s1" };
  const candidates = [source(201, 50), source(202, 40)].map((row) =>
    materializeCandidate(row, { config: seasonalConfig, formula }));
  publication.publishLeaderboardScope(db, seasonalConfig.scope,
    { formulaVersion: 2, params: { ...seasonalConfig, formula }, meta: {} },
    candidates.map((candidate) => candidate.member), candidates.flatMap((candidate) => candidate.orders), 90, 100);
  const reader = createLeaderboardReader(db, "excluded_players", "seasonal_excluded", "seasonal_profiles");
  db.exec("INSERT INTO seasonal_profiles VALUES ('seasonal','retired',201,1),('regular','persistent',202,1)");
  assert.equal(reader.excluded(seasonalConfig, 201), false, "an old cycle does not block this board");
  assert.equal(reader.excluded(seasonalConfig, 202), false, "a nonseasonal row does not qualify");
  assert.equal(reader.readRank(seasonalConfig, 201)?.subject.status, "ranked");
  db.prepare("UPDATE seasonal_profiles SET confirmed_banned=1 WHERE cycle_id='s1' AND aid=201").run();
  db.exec("INSERT INTO excluded_players VALUES (201); INSERT INTO seasonal_excluded VALUES (201)");
  assert.equal(reader.excluded(seasonalConfig, 201), true);
  assert.equal(reader.readRank(seasonalConfig, 201)?.subject.status, "excluded");
  const page = reader.readPage(seasonalConfig, "primary", null, 500);
  assert.equal(page?.meta.rankedCount, 1, "subtract the overlapping exclusion only once");
  assert.equal(page?.top.length, 1);
  assert.equal(page?.top[0]?.aid, 202);
  assert.equal(page?.top[0]?.position, 1);
});

test("a saved low-sample player keeps the shared group label in an alternate sort", () => {
  const reader = createLeaderboardReader(db, "excluded_players");
  const page = reader.readPage(config, "hours", 120, 100);
  assert.equal(page?.subject?.status, "insufficient_sample");
  assert.equal(page?.subject?.groupStart, (page?.meta.rankedCount ?? 0) + 1);
  for (const sort of ["kd", "kills", "hours"] as const) {
    const alternate = reader.readPage(config, sort, 120, 100);
    assert.equal(alternate?.subject?.status, "insufficient_sample");
    assert.equal(alternate?.subject?.groupStart, (alternate?.meta.rankedCount ?? 0) + 1);
    assert.equal(alternate?.subject?.selected, true);
    if (sort === "hours") {
      assert.ok(alternate?.subject?.position != null);
      assert.equal(alternate?.around?.length, 100);
    } else {
      assert.equal(alternate?.subject?.position, null);
      assert.equal(alternate?.subject?.primaryRank, null);
      assert.equal(alternate?.around, null);
    }
  }
});

test("incremental publication moves changed players both ways and skips ordinal work for a no-op", () => {
  const current = db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get()!;
  const high = materializeCandidate({ ...source(60, 10_000), sourceUpdatedAt: 2, sourceRevision: 1 }, { config, formula });
  const low = materializeCandidate({ ...source(2, 0), sourceUpdatedAt: 2, sourceRevision: 1 }, { config, formula });
  const updated = publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} },
    [{ aid: 60, ...high }, { aid: 2, ...low }], 200);
  assert.equal(updated.changedMembers, 2);
  assert.equal(updated.touchedSorts, 5);
  assert.equal(db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' AND aid=60").get()!.ordinal, 1);
  assert.ok(Number(db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' AND aid=2").get()!.ordinal) > 2);
  const reader = createLeaderboardReader(db, "excluded_players");
  assert.equal(reader.snapshot(config, Date.now(), Number(current.generation), Number(current.generated_at)), null);

  const unchanged = materializeCandidate({ ...source(3), sourceRevision: 9 }, { config, formula });
  const beforeOrdinal = db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' AND aid=3").get()!.ordinal;
  const noOp = publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 3, ...unchanged }], 201);
  assert.equal(noOp.changedMembers, 0);
  assert.equal(noOp.touchedSorts, 0);
  assert.equal(db.prepare("SELECT source_revision FROM leaderboard_members WHERE scope='regular' AND aid=3").get()!.source_revision, 9);
  assert.equal(db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' AND aid=3").get()!.ordinal, beforeOrdinal);

  const beforeRename = db.prepare("SELECT sort,ordinal FROM leaderboard_order WHERE scope='regular' AND aid=4 ORDER BY sort").all();
  const renamed = materializeCandidate({ ...source(4), nickname: "Renamed", sourceRevision: 10 }, { config, formula });
  const rename = publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 4, ...renamed }], 202);
  assert.equal(rename.changedMembers, 1);
  assert.equal(rename.touchedSorts, 0);
  assert.deepEqual(db.prepare("SELECT sort,ordinal FROM leaderboard_order WHERE scope='regular' AND aid=4 ORDER BY sort").all(), beforeRename);
  const renamedRank = createLeaderboardReader(db, "excluded_players").readRank(config, 4);
  assert.equal(renamedRank?.subject.nickname, "Renamed");
  assert.ok(renamedRank?.subject.primaryRank != null);

  const beforeHours = db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='hours' AND aid=5").get()!.ordinal;
  const killsOnly = materializeCandidate({ ...source(5), kills: 50_000, sourceRevision: 11 }, { config, formula });
  const subset = publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 5, ...killsOnly }], 203);
  assert.equal(subset.touchedSorts, 5);
  assert.equal(db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='hours' AND aid=5").get()!.ordinal, beforeHours);
  assert.equal(db.prepare("SELECT COUNT(*) count FROM leaderboard_order WHERE scope='regular' AND aid=5 AND ordinal IS NOT NULL").get()!.count, 6);
  const page = createLeaderboardReader(db, "excluded_players").readPage(config, "primary", 5, 100);
  assert.equal(page?.top.some((row) => row.aid === 5), true);

  publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [], 204, { mode: "pve", changeId: 0 });
  assert.deepEqual(publication.leaderboardSourceCursor(db, "pve"), { initialized: true, changeId: 0 });

  const removed = publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 120, member: null, orders: [] }], 205);
  assert.equal(removed.changedMembers, 1);
  assert.equal(db.prepare("SELECT 1 FROM leaderboard_members WHERE scope='regular' AND aid=120").get(), undefined);
  assert.equal(db.prepare("SELECT 1 FROM leaderboard_order WHERE scope='regular' AND aid=120").get(), undefined);
});

test("incremental failure rolls back member, order, publication token, and cursor for retry", () => {
  const current = db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get()!;
  const candidate = materializeCandidate({ ...source(61, 20_000), sourceUpdatedAt: 2, sourceRevision: 4 }, { config, formula });
  db.exec(`CREATE TRIGGER fail_incremental_order BEFORE INSERT ON leaderboard_order
    WHEN NEW.aid=61 BEGIN SELECT RAISE(ABORT,'incremental fixture failure'); END`);
  assert.throws(() => publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 61, ...candidate }], 300,
    { mode: "regular", changeId: 44 }));
  db.exec("DROP TRIGGER fail_incremental_order");
  assert.equal(db.prepare("SELECT generated_at FROM leaderboard_current WHERE scope='regular'").get()!.generated_at, current.generated_at);
  assert.equal(db.prepare("SELECT source_revision FROM leaderboard_members WHERE scope='regular' AND aid=61").get()!.source_revision, 0);
  assert.deepEqual(publication.leaderboardSourceCursor(db, "regular"), { initialized: false, changeId: 0 });
  assert.equal(db.prepare("SELECT 1 FROM temp.sqlite_temp_master WHERE name='leaderboard_rank_work'").get(), undefined);
});

test("a re-rank permutes ordinals without rebuilding the global unique index", () => {
  const schema = db.prepare("SELECT rootpage,sql FROM sqlite_master WHERE name='idx_leaderboard_order_ordinal'").get();
  const schemaVersion = db.prepare("PRAGMA schema_version").get();
  const current = db.prepare("SELECT generation FROM leaderboard_current WHERE scope='regular'").get()!;
  const candidate = materializeCandidate({ ...source(63, 40_000), sourceUpdatedAt: 2 }, { config, formula });
  const updated = publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 63, ...candidate }], 500);
  assert.ok(updated.touchedSorts > 0);
  assert.equal(db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' AND aid=63").get()!.ordinal, 1);
  assertOrdinalIndexEnforces();
  assert.deepEqual(db.prepare("SELECT rootpage,sql FROM sqlite_master WHERE name='idx_leaderboard_order_ordinal'").get(), schema);
  assert.deepEqual(db.prepare("PRAGMA schema_version").get(), schemaVersion);
});

test("rank swaps, ties, insertions and removals preserve other generations, scopes and sorts", () => {
  const initial = generation([source(1, 100), source(2, 50), source(3, 50)]);
  const metadata = { formulaVersion: 2, params: { ...config, formula }, meta: {} };
  publication.publishLeaderboardScope(db, "regular", metadata, initial.members, initial.orders, 90, 200);
  publication.publishLeaderboardScope(db, "other", metadata, initial.members, initial.orders, 90, 300);
  const untouched = () => db.prepare(`SELECT * FROM leaderboard_order
    WHERE scope!='regular' OR generation!=200 OR sort='hours' ORDER BY scope,generation,sort,aid`).all();
  const before = untouched();
  const candidates = [
    { aid: 1, ...materializeCandidate({ ...source(1, 50), sourceUpdatedAt: 2 }, { config, formula }) },
    { aid: 2, ...materializeCandidate({ ...source(2, 100), sourceUpdatedAt: 2 }, { config, formula }) },
  ];
  publication.updateLeaderboardScope(db, "regular", 200, metadata, candidates);
  assert.deepEqual(db.prepare(`SELECT aid,ordinal FROM leaderboard_order
    WHERE scope='regular' AND generation=200 AND sort='kills' ORDER BY ordinal`).all().map((row) => [row.aid, row.ordinal]),
  [[2, 1], [1, 2], [3, 3]]);
  assert.deepEqual(untouched(), before);
  publication.updateLeaderboardScope(db, "regular", 200, metadata, [
    { aid: 2, member: null, orders: [] },
    { aid: 4, ...materializeCandidate({ ...source(4, 75), sourceUpdatedAt: 3 }, { config, formula }) },
  ]);
  assert.deepEqual(db.prepare(`SELECT aid,ordinal FROM leaderboard_order
    WHERE scope='regular' AND generation=200 AND sort='kills' ORDER BY ordinal`).all().map((row) => [row.aid, row.ordinal]),
  [[4, 1], [1, 2], [3, 3]]);
  assert.equal(db.prepare("SELECT 1 FROM leaderboard_order WHERE ordinal IS NULL").get(), undefined);
  assertOrdinalIndexEnforces();
});

test("concurrent readers never observe intermediate NULL ranks", () => {
  const directory = mkdtempSync(join(tmpdir(), "leaderboard-rank-reader-"));
  const path = join(directory, "publication.db");
  const writer = new DatabaseSync(path);
  writer.exec("PRAGMA journal_mode=WAL");
  publication.initializeLeaderboardSchema(writer);
  const initial = generation([source(1), source(2), source(3)]);
  const metadata = { formulaVersion: 2, params: { ...config, formula }, meta: {} };
  publication.publishLeaderboardScope(writer, "regular", metadata, initial.members, initial.orders, 90, 100);
  const reader = new DatabaseSync(path, { readOnly: true });
  const read = () => reader.prepare("SELECT aid,ordinal FROM leaderboard_order WHERE sort='kills' ORDER BY ordinal").all();
  const before = read();
  let intermediateChecks = 0;
  const wrapped = new Proxy(writer, {
    get(target, property) {
      if (property === "exec") return (sql: string) => {
        const result = target.exec(sql);
        if (sql.startsWith("UPDATE leaderboard_order AS target SET ordinal=")) {
          intermediateChecks++;
          assert.deepEqual(read(), before);
        }
        return result;
      };
      const value = Reflect.get(target, property);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  try {
    publication.updateLeaderboardScope(wrapped, "regular", 100, metadata, [
      { aid: 3, ...materializeCandidate({ ...source(3, 500), sourceUpdatedAt: 2 }, { config, formula }) },
    ]);
    assert.ok(intermediateChecks >= 2);
    assert.equal(read()[0].aid, 3);
    assert.ok(read().every((row) => row.ordinal !== null));
  } finally {
    reader.close(); writer.close();
    assert.equal(dirname(resolve(directory)), resolve(tmpdir()));
    assert.ok(basename(directory).startsWith("leaderboard-rank-reader-"));
    rmSync(directory, { recursive: true, force: true });
  }
});

for (const phase of ["clearing", "assignment"]) test(`a failure during ordinal ${phase} rolls back the publication`, () => {
  const current = db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get()!;
  const candidate = materializeCandidate({ ...source(64, 50_000), sourceUpdatedAt: 2 }, { config, formula });
  const before = db.prepare("SELECT * FROM leaderboard_order ORDER BY scope,generation,sort,aid").all();
  db.exec(`CREATE TRIGGER fail_ordinal_swap BEFORE UPDATE OF ordinal ON leaderboard_order
    WHEN NEW.ordinal IS ${phase === "clearing" ? "NULL" : "NOT NULL"}
    BEGIN SELECT RAISE(ABORT,'ordinal swap fixture failure'); END`);
  try {
    assert.throws(() => publication.updateLeaderboardScope(db, config.scope, Number(current.generation),
      { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 64, ...candidate }], 501),
      /ordinal swap fixture failure/);
  } finally {
    db.exec("DROP TRIGGER fail_ordinal_swap");
  }
  assert.equal(db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get()!.generated_at, current.generated_at);
  // 50k kills would have taken the top primary rank if the swap had committed.
  assert.ok(Number(db.prepare("SELECT ordinal FROM leaderboard_order WHERE scope='regular' AND sort='primary' AND aid=64").get()!.ordinal) > 1);
  assert.deepEqual(db.prepare("SELECT * FROM leaderboard_order ORDER BY scope,generation,sort,aid").all(), before);
  assert.equal(db.prepare("SELECT 1 FROM temp.sqlite_temp_master WHERE name='leaderboard_rank_work'").get(), undefined);
  assertOrdinalIndexEnforces();
});

test("a stale publisher cannot overwrite a newer revision or advance its cursor", () => {
  const stale = db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get()!;
  const newer = materializeCandidate({ ...source(62, 30_000), nickname: "Newer", sourceUpdatedAt: 3,
    sourceRevision: 20 }, { config, formula });
  publication.updateLeaderboardScope(db, config.scope, Number(stale.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 62, ...newer }], 400,
    { mode: "regular", changeId: 50 }, Number(stale.generated_at));
  const current = db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get()!;

  const older = materializeCandidate({ ...source(62), nickname: "Older", sourceUpdatedAt: 2,
    sourceRevision: 19 }, { config, formula });
  assert.throws(() => publication.updateLeaderboardScope(db, config.scope, Number(stale.generation),
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 62, ...older }], 401,
    { mode: "regular", changeId: 51 }, Number(stale.generated_at)), /publication changed/);
  const staleFull = generation([{ ...source(62), nickname: "Older", sourceUpdatedAt: 2 }]);
  assert.throws(() => publication.publishLeaderboardScope(db, config.scope,
    { formulaVersion: 2, params: { ...config, formula }, meta: {} }, staleFull.members, staleFull.orders,
    402, undefined, { mode: "regular", changeId: 52 },
    { generation: Number(stale.generation), generatedAt: Number(stale.generated_at) }), /publication changed/);

  assert.deepEqual({ ...db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope='regular'").get() },
    { ...current });
  assert.equal(db.prepare("SELECT nickname FROM leaderboard_members WHERE scope='regular' AND aid=62").get()!.nickname, "Newer");
  assert.deepEqual(publication.leaderboardSourceCursor(db, "regular"), { initialized: true, changeId: 50 });
});

test("the implicit revision guard rejects a commit between the entry read and write lock", () => {
  const directory = mkdtempSync(join(tmpdir(), "leaderboard-cas-"));
  const path = join(directory, "publication.db");
  const primary = new DatabaseSync(path);
  const concurrent = new DatabaseSync(path);
  try {
    publication.initializeLeaderboardSchema(primary);
    const initial = generation([source(70)]);
    publication.publishLeaderboardScope(primary, config.scope,
      { formulaVersion: 2, params: { ...config, formula }, meta: {} }, initial.members, initial.orders, 90, 100);
    const generationId = Number(primary.prepare("SELECT generation FROM leaderboard_current WHERE scope='regular'").get()!.generation);
    let injected = false;
    const wrapped = new Proxy(primary, {
      get(target, property) {
        if (property !== "prepare") {
          const value = Reflect.get(target, property);
          return typeof value === "function" ? value.bind(target) : value;
        }
        return (sql: string) => {
          const statement = target.prepare(sql);
          if (injected || sql !== "SELECT generation,generated_at FROM leaderboard_current WHERE scope=?") return statement;
          return new Proxy(statement, {
            get(statementTarget, statementProperty) {
              if (statementProperty !== "get") {
                const value = Reflect.get(statementTarget, statementProperty);
                return typeof value === "function" ? value.bind(statementTarget) : value;
              }
              return (...args: import("node:sqlite").SQLInputValue[]) => {
                const row = statementTarget.get(...args);
                concurrent.prepare("UPDATE leaderboard_current SET generated_at=generated_at+1 WHERE scope=?").run(...args);
                injected = true;
                return row;
              };
            },
          });
        };
      },
    });
    const stale = materializeCandidate({ ...source(70), nickname: "Stale" }, { config, formula });
    assert.throws(() => publication.updateLeaderboardScope(wrapped, config.scope, generationId,
      { formulaVersion: 2, params: { ...config, formula }, meta: {} }, [{ aid: 70, ...stale }]), /publication changed/);
    assert.equal(primary.prepare("SELECT nickname FROM leaderboard_members WHERE aid=70").get()!.nickname, "P70");
  } finally {
    concurrent.close();
    primary.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

test("the predecessor lookup uses the comparator index", () => {
  const plan = db.prepare(`EXPLAIN QUERY PLAN SELECT ordinal FROM leaderboard_order
    WHERE scope=? AND generation=? AND sort=?
      AND (k1,k2,k3,k4,k5,stable_key)>(?,?,?,?,?,?)
    ORDER BY k1 ASC,k2 ASC,k3 ASC,k4 ASC,k5 ASC,stable_key ASC LIMIT 1`)
    .all("regular", 100, "primary", 10, -1, -1, -1, -1, -60)
    .map((row) => String(row.detail)).join("\n");
  assert.match(plan, /idx_leaderboard_order_comparator/);
  const memberOrders = db.prepare(`EXPLAIN QUERY PLAN SELECT * FROM leaderboard_order WHERE scope=? AND generation=?
    AND sort IN ('primary','kd','killsPerMatch','hours') AND aid=?`).all("regular", 100, 60)
    .map((row) => String(row.detail)).join("\n");
  assert.match(memberOrders, /sqlite_autoindex_leaderboard_order_1/);
  assert.doesNotMatch(memberOrders, /SCAN leaderboard_order/);
  const liveExclusions = db.prepare(`EXPLAIN QUERY PLAN SELECT o.ordinal FROM (
      SELECT aid FROM excluded_players UNION SELECT aid FROM seasonal_excluded
      UNION SELECT aid FROM seasonal_profiles WHERE mode='seasonal' AND cycle_id='s1' AND confirmed_banned=1
    ) x CROSS JOIN leaderboard_order o
      ON o.scope=? AND o.generation=? AND o.sort=? AND o.aid=x.aid ORDER BY o.ordinal`)
    .all("seasonal:s1", 100, "primary").map((row) => String(row.detail)).join("\n");
  assert.match(liveExclusions, /scope=\? AND generation=\? AND sort=\? AND aid=\?/);
  assert.doesNotMatch(liveExclusions, /SCAN o/);
  const liveCounts = db.prepare(`EXPLAIN QUERY PLAN SELECT COUNT(*) FROM (
      SELECT aid FROM excluded_players UNION SELECT aid FROM seasonal_excluded
      UNION SELECT aid FROM seasonal_profiles WHERE mode='seasonal' AND cycle_id='s1' AND confirmed_banned=1
    ) x CROSS JOIN leaderboard_members m
      ON m.scope=? AND m.generation=? AND m.aid=x.aid`).all("seasonal:s1", 100)
    .map((row) => String(row.detail)).join("\n");
  assert.match(liveCounts, /scope=\? AND generation=\? AND aid=\?/);
  assert.doesNotMatch(liveCounts, /SCAN m/);
});

test.after(() => db.close());
