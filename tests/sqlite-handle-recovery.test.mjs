import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    // The seasonal openers import their siblings without an extension, which the
    // bundler resolves but the ESM resolver does not.
    if (/^\.{1,2}\//.test(specifier) && !/\.[cm]?[jt]sx?$/.test(specifier)) {
      return { shortCircuit: true, url: new URL(`${specifier}.ts`, context.parentURL).href };
    }
    return nextResolve(specifier, context);
  },
});

const directory = mkdtempSync(join(tmpdir(), "sqlite-handle-recovery-"));
const playersPath = join(directory, "players.db");
const progressionPath = join(directory, "progression.db");
const helperProgressionPath = join(directory, "helper-progression.db");
const leaderboardPath = join(directory, "leaderboards.db");
const bansPath = join(directory, "bans.db");
const adminPath = join(directory, "admin.db");

// Every opener under test reads its path at call time, so each case gets its own
// file. Sharing one would let a poisoned handle left cached by an earlier case
// decide a later case's outcome.
const environment = {
  SQLITE_PATH: playersPath,
  PROGRESSION_SQLITE_PATH: progressionPath,
  LEADERBOARD_SQLITE_PATH: leaderboardPath,
  BANS_SQLITE_PATH: bansPath,
  REPORTS_SQLITE_PATH: join(directory, "community-reports.db"),
  ADMIN_ANALYTICS_SQLITE_PATH: adminPath,
};
const previousEnvironment = Object.fromEntries(
  Object.keys(environment).map((key) => [key, process.env[key]]),
);
Object.assign(process.env, environment);

const { getArenaBackend, getStore } = await import("../lib/db.ts");
const { parseProfileStats } = await import("../lib/tarkov-api.ts");
const { getSeasonalStore } = await import("../lib/seasonal/storage.ts");
const { getHelperStore } = await import("../lib/seasonal/helper-storage.ts");
const { openLeaderboardDatabase } = await import("../lib/leaderboard/publication.ts");
const { getBanStore } = await import("../lib/ban-db.ts");
const { getModerationStore } = await import("../lib/admin/moderation-db.ts");
const { getProgressionStore } = await import("../lib/progression-db.ts");
const { prepareLeaderboardCandidate, resetLeaderboardRuntimeForTests } = await import("../lib/leaderboard/runtime.ts");
const { LEADERBOARD_METRIC_VERSION } = await import("../lib/leaderboard/ranking.ts");

test.after(() => {
  for (const [key, value] of Object.entries(previousEnvironment)) {
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  // The directories are left behind: the openers cache their handle for the life
  // of the process, and Windows refuses to delete an open database file.
});

// A file that is not a SQLite database: the constructor opens it lazily, so the
// handle is created and the failure lands in the schema initialization instead.
function poison(path) {
  writeFileSync(path, "this is not a sqlite database");
}

// Windows keeps a leaked poisoned handle locked, so replacing the file can fail
// with EPERM even where the opener is correct. Swallow the unlink failure so the
// assertion after it reports the real defect, a handle that never recovered,
// instead of the locked file.
function replace(path) {
  try {
    rmSync(path, { force: true });
  } catch {
    /* still locked: the retry is expected to keep failing */
  }
}

async function observeExecHandles(work) {
  const handles = new Set();
  const nativeExec = DatabaseSync.prototype.exec;
  DatabaseSync.prototype.exec = function(sql) {
    handles.add(this);
    return nativeExec.call(this, sql);
  };
  try { return { result: await work(), handles }; }
  finally { DatabaseSync.prototype.exec = nativeExec; }
}

function useEnvironment(overrides) {
  const previous = Object.fromEntries(Object.keys(overrides).map((key) => [key, process.env[key]]));
  Object.assign(process.env, overrides);
  return () => {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  };
}

test("the player database opener retries initialization instead of serving a poisoned handle", async () => {
  poison(playersPath);
  assert.equal(await getArenaBackend(), null, "a failed schema init reports unavailable");

  replace(playersPath);
  // An actual pre-PMC schema: the current cohort indexes mention columns
  // which do not exist yet. The opener must migrate before creating them.
  const legacy = new DatabaseSync(playersPath);
  const columns = `nickname TEXT, side TEXT, prestige INTEGER DEFAULT 0, level INTEGER DEFAULT 0,
    experience INTEGER DEFAULT 0, hours REAL DEFAULT 0, bracket_key TEXT,
    total_raids INTEGER DEFAULT 0, pmc_raids INTEGER DEFAULT 0, scav_raids INTEGER DEFAULT 0,
    survived INTEGER DEFAULT 0, deaths INTEGER DEFAULT 0, pmc_deaths INTEGER DEFAULT 0,
    total_kills INTEGER DEFAULT 0, killed_pmc INTEGER DEFAULT 0, run_through INTEGER DEFAULT 0,
    longest_win_streak INTEGER DEFAULT 0, kd_ratio REAL DEFAULT 0, pmc_kd_ratio REAL DEFAULT 0,
    survival_rate REAL DEFAULT 0, kills_per_raid REAL DEFAULT 0,
    achv_count INTEGER DEFAULT 0, achievements TEXT, fetched_at INTEGER NOT NULL`;
  legacy.exec(`CREATE TABLE players(aid INTEGER PRIMARY KEY, ${columns});
    CREATE TABLE mode_players(mode TEXT NOT NULL, aid INTEGER NOT NULL, ${columns}, stats_json TEXT NOT NULL, PRIMARY KEY(mode,aid));
    INSERT INTO players(aid,nickname,killed_pmc,fetched_at) VALUES(17,'Legacy',5,1);
    INSERT INTO mode_players(mode,aid,nickname,killed_pmc,fetched_at,stats_json) VALUES('pve',18,'Legacy PvE',5,1,'{}');`);
  legacy.close();
  const backend = await getArenaBackend();
  assert.ok(backend, "the next call reopens and initializes the database");
  const tables = backend.db
    .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
    .all()
    .map((row) => row.name);
  assert.ok(tables.includes("arena_mode_stats"), "the arena schema was applied on the retry");
  assert.ok(tables.includes("players"), "the player schema was applied on the retry");
  assert.equal(backend.db.prepare("SELECT nickname FROM players WHERE aid=17").get().nickname, "Legacy");
  assert.equal(backend.db.prepare("SELECT nickname FROM mode_players WHERE mode='pve' AND aid=18").get().nickname, "Legacy PvE");
  for (const index of ["idx_players_cohort", "idx_mode_players_cohort", "idx_players_cohort_regular"]) {
    assert.ok(backend.db.prepare("SELECT 1 FROM sqlite_master WHERE name=?").get(index), index);
    assert.ok(backend.db.prepare(`PRAGMA index_info(${index})`).all().some(column => column.name === "pvp_stats_known"));
  }
});

test("rejecting an older exact-counter version preserves profile and search nickname", async () => {
  const backend = await getArenaBackend();
  assert.ok(backend);
  for (const [mode, aid] of [["regular", 91], ["pve", 92]]) {
    const store = await getStore(mode);
    const stats = parseProfileStats({ aid, updated: 1_800_000_000_000,
      info: { nickname: "Accepted" }, achievements: {},
      pmcStats: { eft: { totalInGameTime: 360000, overAllCounters: { Items: [] } } } });
    const sql = mode === "regular" ? "players" : "mode_players";
    const index = mode === "regular" ? "player_index" : "pve_player_index";
    // Create the index if the normal initialization did not already provide it.
    assert.ok(backend.db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?").get(index));
    await store.upsert(aid, { ...stats, nickname: "Accepted", pvpStatsVersion: 1 }, []);
    await store.upsert(aid, { ...stats, nickname: "Rejected", pvpStatsVersion: 0 }, []);
    assert.equal(backend.db.prepare(`SELECT nickname FROM ${sql} WHERE aid=?`).get(aid).nickname, "Accepted");
    assert.equal(backend.db.prepare(`SELECT nickname FROM ${index} WHERE aid=?`).get(aid).nickname, "Accepted");
    await store.upsert(aid, { ...stats, nickname: "EqualVersion", pvpStatsVersion: 1 }, []);
    assert.equal(backend.db.prepare(`SELECT nickname FROM ${index} WHERE aid=?`).get(aid).nickname, "EqualVersion");
  }
});

test("a profile write yields during a real competing SQLite writer and then saves atomically", async () => {
  const store = await getStore();
  assert.ok(store);
  const writer = new DatabaseSync(playersPath);
  writer.exec("BEGIN IMMEDIATE");
  let released = false;
  const release = setTimeout(() => { writer.exec("COMMIT"); released = true; }, 10);
  try {
    const stats = parseProfileStats({ aid: 101, updated: 1_800_000_000_000,
      info: { nickname: "busy-fixture" }, achievements: {},
      pmcStats: { eft: { totalInGameTime: 360000, overAllCounters: { Items: [] } } } });
    await store.upsert(101, stats, ["fixture-achievement"]);
    assert.equal(released, true, "the competing writer gets an event-loop turn before the retry");
    assert.equal(writer.prepare("SELECT nickname FROM players WHERE aid = 101").get().nickname, "busy-fixture");
    assert.equal(writer.prepare("SELECT COUNT(*) n FROM regular_risk_achievement_owners WHERE aid = 101").get().n, 1);
    assert.equal((await getArenaBackend()).db.prepare("PRAGMA busy_timeout").get().timeout, 5000,
      "the short profile attempt must not change other operations' lock policy");
  } finally {
    clearTimeout(release);
    if (writer.isTransaction) writer.exec("ROLLBACK");
    writer.close();
  }
});

test("the seasonal store opener retries initialization instead of serving a poisoned handle", async () => {
  poison(progressionPath);
  assert.equal(await getSeasonalStore(), null, "a failed schema init reports unavailable");

  replace(progressionPath);
  const { result: stores, handles } = await observeExecHandles(() =>
    Promise.all(Array.from({ length: 6 }, () => getSeasonalStore())));
  assert.equal(handles.size, 1, "concurrent cold callers must initialize only one seasonal handle");
  for (const store of stores) {
    assert.ok(store, "the next call reopens and initializes the database");
    assert.deepEqual(await store.getCycle("cycle-missing"), null, "the seasonal schema is queryable");
  }
});

test("concurrent Seasonal index openers share one SQLite handle", async () => {
  const { getSeasonalPlayerIndexStore } = await import("../lib/seasonal/search-index.ts");
  const { result: stores, handles } = await observeExecHandles(() =>
    Promise.all(Array.from({ length: 6 }, () => getSeasonalPlayerIndexStore("cycle-fixture"))));
  assert.equal(handles.size, 1);
  assert.ok(stores.every(Boolean));
});

test("the leaderboard publication opener retries initialization instead of serving a poisoned handle", async () => {
  poison(leaderboardPath);
  await assert.rejects(() => openLeaderboardDatabase(), "a failed schema init is reported");

  replace(leaderboardPath);
  const db = await openLeaderboardDatabase();
  assert.ok(db, "the next call reopens and initializes the database");
  const tables = db
    .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
    .all()
    .map((row) => row.name);
  assert.ok(tables.includes("leaderboard_current"), "the leaderboard schema was applied on the retry");
});

test("the seasonal helper store opener retries initialization instead of serving a poisoned handle", async () => {
  const restore = useEnvironment({ PROGRESSION_SQLITE_PATH: helperProgressionPath });
  try {
    poison(helperProgressionPath);
    assert.equal(await getHelperStore(), null, "a failed schema init reports unavailable");

    replace(helperProgressionPath);
    const store = await getHelperStore();
    assert.ok(store, "the next call reopens and initializes the database");
    store.touchSession("helper-recovery");
    assert.ok(store.getSession("helper-recovery"), "the helper schema was applied on the retry");
  } finally {
    restore();
  }
});

test("the ban store opener retries initialization instead of serving a poisoned handle", async () => {
  poison(bansPath);
  assert.equal(await getBanStore(), null, "a failed schema init reports unavailable");

  replace(bansPath);
  const store = await getBanStore();
  assert.ok(store, "the next call reopens and initializes the database");
  assert.equal(await store.isBanned(1), false, "the ban schema was applied on the retry");
});

test("the moderation store opener retries initialization instead of serving a poisoned handle", async () => {
  // The moderation store attaches the ban, player, progression and report
  // databases, so give this case its own copies and leave the other cases alone.
  const restore = useEnvironment({
    BANS_SQLITE_PATH: join(directory, "moderation-bans.db"),
    REPORTS_SQLITE_PATH: join(directory, "moderation-reports.db"),
    SQLITE_PATH: join(directory, "moderation-players.db"),
    PROGRESSION_SQLITE_PATH: join(directory, "moderation-progression.db"),
  });
  try {
    poison(adminPath);
    await assert.rejects(() => getModerationStore(), "a failed schema init is reported");

    replace(adminPath);
    const { result: stores, handles } = await observeExecHandles(() =>
      Promise.all(Array.from({ length: 6 }, () => getModerationStore())));
    assert.equal(handles.size, 1, "concurrent cold moderation requests share one initialized handle");
    const store = stores[0];
    assert.ok(stores.every(candidate => candidate === store));
    store.saveRisk({
      aid: 12345, mode: "regular", cycleId: "", score: 40, tier: "medium",
      factors: [], scoreVersion: 1, profileUpdatedAt: 1, evaluatedAt: 1,
    });
    assert.equal(store.riskFor({ aid: 12345, mode: "regular", cycleId: "" })?.aid, 12345,
      "the moderation schema was applied on the retry");
  } finally {
    restore();
  }
});

test("the progression store opener closes a handle whose initialization failed", async () => {
  // This store is asked for on every player profile request, so a handle left
  // open here is a leaked descriptor per request until the process hits EMFILE.
  const storeProgressionPath = join(directory, "progression-store.db");
  const restore = useEnvironment({
    PROGRESSION_SQLITE_PATH: storeProgressionPath,
    SQLITE_PATH: join(directory, "progression-store-players.db"),
  });
  try {
    poison(storeProgressionPath);
    // A poisoned database still reports unavailable whether its handle was closed
    // or leaked, so the leak has to be counted rather than inferred from the
    // return value. The openers reach node:sqlite through the same module this
    // file imports, so patching the prototype sees every handle they construct.
    // That keeps the real namespace intact for every other import, and it needs
    // no hook for a version the documentation does not promise.
    const { close, exec, prepare } = DatabaseSync.prototype;
    const seen = new WeakSet();
    const opened = [];
    const closed = [];
    const track = (handle) => {
      if (!seen.has(handle)) {
        seen.add(handle);
        opened.push(handle);
      }
    };
    // Any statement marks the handle live, so the open count does not depend on
    // which of the two the opener happens to reach first.
    DatabaseSync.prototype.close = function (...args) {
      closed.push(this);
      return close.apply(this, args);
    };
    DatabaseSync.prototype.exec = function (...args) {
      track(this);
      return exec.apply(this, args);
    };
    DatabaseSync.prototype.prepare = function (...args) {
      track(this);
      return prepare.apply(this, args);
    };
    try {
      for (let attempt = 0; attempt < 3; attempt += 1) {
        assert.equal(await getProgressionStore("regular"), null, "a failed schema init reports unavailable");
      }
      assert.equal(opened.length, 3, "each attempt opens a handle, the failed one being left uncached");
      assert.equal(closed.length, opened.length, "every handle a failed initialization opened is closed again");
    } finally {
      DatabaseSync.prototype.close = close;
      DatabaseSync.prototype.exec = exec;
      DatabaseSync.prototype.prepare = prepare;
    }

    replace(storeProgressionPath);
    const store = await getProgressionStore("regular");
    assert.ok(store, "the next call reopens and initializes the database");
    assert.equal(await store.latest(1), null, "the progression schema is queryable on the retry");
  } finally {
    restore();
  }
});

test("the leaderboard runtime source opener closes a handle whose player attach failed", async () => {
  // The runtime source opener reads both paths at call time and caches the handle
  // for the life of the process, so this case owns its own pair of files and
  // leaves every other case alone.
  const runtimeProgressionPath = join(directory, "runtime-progression.db");
  const runtimePlayersPath = join(directory, "runtime-players.db");
  const restore = useEnvironment({
    SQLITE_PATH: runtimePlayersPath,
    PROGRESSION_SQLITE_PATH: runtimeProgressionPath,
  });
  new DatabaseSync(runtimeProgressionPath).close();
  poison(runtimePlayersPath);
  // The library loads node:sqlite dynamically, which yields this same class
  // object, so wrapping the prototype counts the handles the opener closes.
  const nativeClose = DatabaseSync.prototype.close;
  let closed = 0;
  DatabaseSync.prototype.close = function countedClose(...args) {
    closed += 1;
    return nativeClose.apply(this, args);
  };
  // A pvp-season scope with no cycle still attaches the player database but
  // stops before reading a table, so the case needs no schema on either file.
  const config = {
    scope: "seasonal:recovery", mode: "pvp-season", arenaMode: null, cycleId: null,
    primaryMetric: "performance", minimumSample: 6, activityCutoffMs: 1,
    arpSeasonId: null, arpSourceConfirmed: false,
  };
  const reader = {
    snapshot: () => ({ generation: 1, generatedAt: 2, params: { metricVersion: LEADERBOARD_METRIC_VERSION } }),
  };
  try {
    await assert.rejects(
      () => prepareLeaderboardCandidate(reader, config, 1),
      "a failed player attach is reported",
    );
    assert.equal(closed, 1, "the source handle is closed when its attach fails");

    await assert.rejects(
      () => prepareLeaderboardCandidate(reader, config, 1),
      "the retry reports the failure again",
    );
    assert.equal(closed, 2, "the retry closes its own handle instead of reusing the failed one");

    replace(runtimePlayersPath);
    new DatabaseSync(runtimePlayersPath).close();
    const nativePrepare = DatabaseSync.prototype.prepare;
    const attached = new Set();
    DatabaseSync.prototype.prepare = function(sql) {
      if (/^ATTACH DATABASE/.test(sql)) attached.add(this);
      return nativePrepare.call(this, sql);
    };
    try {
      const results = await Promise.all(Array.from({ length: 6 }, () => prepareLeaderboardCandidate(reader, config, 1)));
      assert.equal(attached.size, 1, "cold callers share the same attached source");
      for (const result of results) assert.deepEqual(result, { generation: 1, generatedAt: 2, candidate: null });
    } finally { DatabaseSync.prototype.prepare = nativePrepare; }
  } finally {
    DatabaseSync.prototype.close = nativeClose;
    resetLeaderboardRuntimeForTests();
    restore();
  }
});

test("concurrent cold-start callers share one player database open", async () => {
  const racePath = join(directory, "cold-start-race.db");
  const restore = useEnvironment({ SQLITE_PATH: racePath });
  try {
    // Migrate the file first, through a throwaway module instance: the one this
    // file imported at the top already memoized a handle on the player database,
    // and its opener never re-reads SQLITE_PATH, so calling it here would report
    // success while leaving the race database unmigrated. The instance below has
    // its own memo, so this call really does create and migrate the file. On an
    // already-migrated database initializeSqliteSchema is almost entirely
    // IF NOT EXISTS no-ops, so every racing opener succeeds and the extra handles
    // are lost silently instead of failing loudly — which is exactly the
    // cold-start shape to guard.
    const base = pathToFileURL(resolve("lib/db.ts")).href;
    const warm = await import(`${base}?migrate=1`);
    assert.ok(await warm.getArenaBackend(), "the database is created and migrated first");
    assert.ok(existsSync(racePath), "the warm call migrated the file, not the player database");

    // The opener memoizes its in-flight promise, and that memo is per module
    // instance. A second instance of lib/db.ts is what a process that has not
    // warmed the module yet looks like, and it lets this case race without a
    // child process. The query is part of the cache key, so the sibling imports
    // the instance already loaded are still shared and only this module is new.
    const coldStart = await import(`${base}?cold-start=1`);

    // Counting the handles the openers touch is the only way to see the leak: the
    // losing racers are indistinguishable from the winner at the call site. The
    // openers reach node:sqlite through the same module this file imports, so
    // patching the prototype sees every handle they construct and leaves the real
    // namespace intact for every other import.
    const { exec, prepare } = DatabaseSync.prototype;
    const seen = new WeakSet();
    const opened = [];
    const track = (handle) => {
      if (!seen.has(handle)) {
        seen.add(handle);
        opened.push(handle);
      }
    };
    DatabaseSync.prototype.exec = function (...args) {
      track(this);
      return exec.apply(this, args);
    };
    DatabaseSync.prototype.prepare = function (...args) {
      track(this);
      return prepare.apply(this, args);
    };
    let callers;
    try {
      callers = await Promise.all(
        Array.from({ length: 5 }, () => coldStart.getArenaBackend()),
      );
    } finally {
      DatabaseSync.prototype.exec = exec;
      DatabaseSync.prototype.prepare = prepare;
    }

    assert.ok(callers.every(Boolean), "every racing caller gets a working backend");
    assert.equal(opened.length, 1, "five concurrent cold-start callers open one handle, not five");
    assert.equal(
      new Set(callers.map((backend) => backend.db)).size,
      1,
      "every racing caller is handed the same handle",
    );
    const after = await coldStart.getArenaBackend();
    assert.equal(after?.db, callers[0].db, "the handle stays cached for later callers");
  } finally {
    restore();
  }
});
