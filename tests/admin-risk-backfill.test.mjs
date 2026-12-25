import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { initializeSeasonalSchema } from "../lib/seasonal/storage.ts";

// Every store the script opens is redirected into the fixture directory. A path that is
// absent is then absent only there, and a run that wrongly carries on can never reach the
// real /data tree.
const runBackfill = (directory, overrides = {}) => spawnSync(process.execPath, ["--experimental-strip-types",
  "--experimental-sqlite", "scripts/backfill-admin-risk.mjs"], { cwd: process.cwd(), encoding: "utf8", env: {
    ...process.env,
    SQLITE_PATH: join(directory, "players.db"),
    PROGRESSION_SQLITE_PATH: join(directory, "progression.db"),
    PROGRESSION_DB_PATH: "",
    ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "admin.db"),
    BANS_SQLITE_PATH: join(directory, "bans.db"),
    REPORTS_SQLITE_PATH: join(directory, "reports.db"),
    ...overrides,
  } });

// A players store the script can actually score. It matters that this is a real schema:
// the unfixed script scores these rows before it re-checks the progression path, so the
// side effect under test is only reachable from a fixture the scoring loop survives.
const createScorablePlayers = (directory, rows) => {
  const players = new DatabaseSync(join(directory, "players.db"));
  try {
    players.exec(`
      CREATE TABLE players (
        aid INTEGER PRIMARY KEY,
        nickname TEXT,
        hours REAL,
        pmc_raids INTEGER,
        total_raids INTEGER,
        kd_ratio REAL,
        pmc_kd_ratio REAL,
        pmc_kills_per_raid REAL,
        pmc_survival_rate REAL,
        longest_win_streak INTEGER,
        level INTEGER,
        prestige INTEGER,
        pvp_stats_known INTEGER,
        profile_updated_at INTEGER,
        achievements TEXT,
        stats_json TEXT
      );
      CREATE TABLE mode_players (mode TEXT, aid INTEGER, stats_json TEXT);
      CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY, reason TEXT, created_at INTEGER);
    `);
    const insert = players.prepare(`INSERT INTO players
      (aid, nickname, hours, pmc_raids, total_raids, kd_ratio, pmc_kd_ratio,
       pmc_kills_per_raid, pmc_survival_rate, longest_win_streak, level, prestige,
       pvp_stats_known, profile_updated_at, achievements, stats_json)
      VALUES (?, ?, 100, 100, 100, 1, 1, 2, 50, 10, 20, 0, 1, ?, NULL, '{}')`);
    const now = Date.now();
    for (let aid = 1; aid <= rows; aid += 1) insert.run(aid, `p${aid}`, now);
  } finally {
    players.close();
  }
};

test("admin risk backfill refuses a missing database instead of reporting an empty success", async (t) => {
  // A path that is present only has to survive `existsSync`: the guard runs before any
  // handle is opened, so an empty file is enough to stand in for a real database.
  const scenarios = [
    { label: "both databases missing", playersRows: 0, present: [] },
    { label: "progression database missing", playersRows: 3, present: ["players"] },
    { label: "players database missing", playersRows: 0, present: ["progression"] },
  ];

  for (const { label, playersRows, present } of scenarios) {
    await t.test(label, () => {
      const directory = mkdtempSync(join(tmpdir(), "admin-risk-backfill-"));
      try {
        if (playersRows > 0) createScorablePlayers(directory, playersRows);
        else if (present.includes("players")) writeFileSync(join(directory, "players.db"), "");
        if (present.includes("progression")) writeFileSync(join(directory, "progression.db"), "");

        const child = runBackfill(directory);
        const missing = present.includes("players") ? "progression.db" : "players.db";
        const subject = present.includes("players") ? "progression" : "players";
        const missingPath = join(directory, missing);

        assert.notEqual(child.status, 0, "a missing database must fail the run");
        assert.ok(child.stderr.includes(`Error: ${subject} database does not exist: ${missingPath}`),
          `expected a "${subject} database does not exist" error, got: ${child.stderr}`);
        assert.doesNotMatch(child.stdout, /"scored":/, "must not report a score at all");
        // The side effect the old tolerant skip allowed. Scoring the players rows reaches
        // `initializeAttachedSchemas`, which runs `ATTACH DATABASE ?` for the progression
        // path, and SQLite creates a missing file on attach. So a typo there did not just
        // skip a source: the run left an empty progression.db behind that every later run
        // then found, which is how the seasonal rows stayed unscored indefinitely.
        assert.equal(existsSync(missingPath), false, "the script must not create the database");
      } finally {
        rmSync(directory, { recursive: true, force: true });
      }
    });
  }
});

test("admin risk backfill still scores a run whose databases are both present", () => {
  const directory = mkdtempSync(join(tmpdir(), "admin-risk-backfill-ok-"));
  try {
    createScorablePlayers(directory, 3);
    // The seasonal source needs the file itself: an empty store has no `player_profiles`
    // table, so it contributes nothing and every scored row comes from the players table.
    for (const path of ["progression.db", "bans.db", "reports.db"]) {
      new DatabaseSync(join(directory, path)).close();
    }

    const child = runBackfill(directory);
    assert.equal(child.status, 0, child.stderr);
    const summary = JSON.parse(child.stdout.trim());
    assert.equal(summary.scored, 3, "the guard must not fire on a valid run");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

function seedSeasonalBackfill(directory, players) {
  const progression = new DatabaseSync(join(directory, "progression.db"));
  const startsAt = Date.now() - 7 * 86_400_000;
  const updatedAt = startsAt + 5 * 86_400_000;
  try {
    initializeSeasonalSchema(progression);
    progression.prepare(`INSERT INTO season_cycles(mode,cycle_id,starts_at,enabled,upstream_contract)
      VALUES ('seasonal','audit',?,1,'direct_profile')`).run(startsAt);
    const profile = progression.prepare(`INSERT INTO player_profiles
      (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
       experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,
       first_seen_at,last_seen_at,linked_pvp_profile_updated_at,linked_pvp_achievements,linked_pvp_achievement_count)
      VALUES ('seasonal','audit',?,'Fixture',?,?,?,100,100,0,90,10,500,100,?,?,?,'["old"]',1)`);
    const snapshot = progression.prepare(`INSERT INTO progression_snapshots
      (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,
       hours,prestige,pmc_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,longest_win_streak,achievements,stats_json)
      VALUES ('seasonal','audit',?,?,?,?,'2026-12-01',NULL,0,100,90,10,500,100,30,?,'{"pvpStatsVersion":4,"selectedSeasonalPerkIds":[]}')`);
    for (const [aid, hours, achievements, linked] of players) {
      profile.run(aid, updatedAt, updatedAt, hours, startsAt, updatedAt, linked ?? null);
      snapshot.run(aid, updatedAt, updatedAt, updatedAt, JSON.stringify(achievements));
    }
    return { startsAt, updatedAt };
  } finally { progression.close(); }
}

test("Seasonal risk backfill reads linked lifetime hours and both achievement representations", () => {
  const directory = mkdtempSync(join(tmpdir(), "admin-risk-backfill-seasonal-"));
  try {
    createScorablePlayers(directory, 0);
    seedSeasonalBackfill(directory, [
      [101, 100, ["audit-achievement"]],
      [102, 100, [{ id: "audit-achievement", unlockedAt: Date.now() - 3 * 86_400_000 }]],
      [103, 0, []],
      [104, null, []],
      [105, 100, []],
    ]);
    const child = runBackfill(directory);
    assert.equal(child.status, 0, child.stderr);
    assert.equal(JSON.parse(child.stdout.trim()).scored, 5);
    const admin = new DatabaseSync(join(directory, "admin.db"), { readOnly: true });
    try {
      const row = aid => admin.prepare("SELECT score,factors_json FROM risk_evaluations WHERE mode='seasonal' AND cycle_id='audit' AND aid=?").get(aid);
      assert.ok(row(101).score > 0, "native snapshot has no hours field; lifetime hours enable Seasonal scoring");
      assert.equal(row(102).score, row(101).score);
      assert.equal(row(103).score, 0, "true zero hours must not be manufactured into a positive sample");
      assert.equal(row(104).score, 0, "unknown hours must remain unscorable");
      const factor = aid => JSON.parse(row(aid).factors_json).find(entry => entry.key === "ach_early");
      assert.equal(factor(101).available, false, "known non-event achievement, but unproven unlock signal");
      assert.deepEqual(factor(102), factor(101), "object-form ownership is not silently discarded");
      assert.equal(factor(105).available, true, "absence of owned IDs differs from unavailable unlock evidence");
    } finally { admin.close(); }
  } finally { rmSync(directory, { recursive: true, force: true }); }
});

test("Seasonal average backfill counts only accepted linked profile versions", () => {
  const directory = mkdtempSync(join(tmpdir(), "seasonal-average-backfill-"));
  try {
    createScorablePlayers(directory, 2);
    const { startsAt, updatedAt } = seedSeasonalBackfill(directory, [
      [1, 200, [], Date.now()],
      [2, 300, [], null],
    ]);
    const players = new DatabaseSync(join(directory, "players.db"));
    try {
      players.prepare("UPDATE players SET hours=50,achievements='[\"new\"]',profile_updated_at=?").run(updatedAt);
    } finally { players.close(); }
    const seeded = new DatabaseSync(join(directory, "progression.db"));
    try {
      // Same-version rows may need genuine repairs; only identical/staler data is a no-op.
      seeded.prepare("UPDATE player_profiles SET linked_pvp_profile_updated_at=? WHERE aid=2").run(updatedAt);
    } finally { seeded.close(); }
    const run = () => spawnSync(process.execPath, ["--experimental-strip-types", "--experimental-sqlite",
      "scripts/backfill-seasonal-average.mjs"], { cwd: process.cwd(), encoding: "utf8", env: {
        ...process.env, SQLITE_PATH: join(directory, "players.db"), PROGRESSION_SQLITE_PATH: join(directory, "progression.db"),
        PROGRESSION_DB_PATH: "", SEASONAL_CYCLE_ID: "audit", SEASONAL_STARTS_AT: String(startsAt),
        SEASONAL_ENDS_AT: "", SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_COLLECTION_SOURCE: "json_feed",
        SEASONAL_BACKFILL_FETCH: "false", SEASONAL_BACKFILL_LIMIT: "0",
      } });
    const child = run();
    assert.equal(child.status, 0, child.stderr);
    assert.equal(JSON.parse(child.stdout.trim()).enriched, 1);
    const replay = run();
    assert.equal(replay.status, 0, replay.stderr);
    assert.equal(JSON.parse(replay.stdout.trim()).enriched, 0, "identical accepted values are not new enrichments");
    const db = new DatabaseSync(join(directory, "progression.db"), { readOnly: true });
    try {
      const rows = db.prepare(`SELECT aid,lifetime_pvp_hours,linked_pvp_achievements FROM player_profiles ORDER BY aid`).all();
      assert.deepEqual(rows.map(row => ({ ...row })), [
        { aid: 1, lifetime_pvp_hours: 200, linked_pvp_achievements: '["old"]' },
        { aid: 2, lifetime_pvp_hours: 50, linked_pvp_achievements: '["new"]' },
      ]);
      assert.equal(db.prepare("SELECT count(*) n FROM scan_tasks WHERE cycle_id='audit'").get().n, 4);
    } finally { db.close(); }
  } finally { rmSync(directory, { recursive: true, force: true }); }
});
