import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { ARENA_LEADERBOARD_MODES, ARENA_PVE_SCAN_CUTOFF_MS, leaderboardScope } from "../lib/leaderboard/config.ts";
import { createLeaderboardReader } from "../lib/leaderboard/service.ts";

test("materializer CLI performs an initial build, a persisted delta, and a no-op", () => {
  const directory = mkdtempSync(join(tmpdir(), "leaderboard-cli-"));
  const sourcePath = join(directory, "players.db");
  const progressionPath = join(directory, "progression.db");
  const publicationPath = join(directory, "leaderboards.db");
  try {
    const db = new DatabaseSync(sourcePath);
    db.exec(`
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,
        pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,last_played_at INTEGER,
        pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER DEFAULT 0);
      CREATE TABLE mode_players(mode TEXT,aid INTEGER,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,
        pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,last_played_at INTEGER,
        pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER DEFAULT 0,stats_json TEXT,PRIMARY KEY(mode,aid));
      CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kills INTEGER,deaths INTEGER,
        kills_per_match REAL,upstream_version INTEGER,parser_version INTEGER,raw_json TEXT,fetched_at INTEGER,best_arp INTEGER,
        PRIMARY KEY(aid,arena_mode));
      INSERT INTO players VALUES(1,'Regular',1,200,30,5,20,100,200,1,1,0);
      INSERT INTO mode_players VALUES('pve',2,'PvE',1,200,40,4,20,120,200,1,1,0,'{}');
      INSERT INTO mode_players VALUES('arena',3,'Arena',1,200,NULL,NULL,NULL,NULL,NULL,0,0,NULL,'{}');
      INSERT INTO arena_mode_stats VALUES(3,'overall',50,NULL,NULL,NULL,NULL,1,2,'{}',200,1500);
      INSERT INTO arena_mode_stats VALUES(3,'blastGang',50,20,25,5,1.25,1,2,'{}',200,NULL);
      INSERT INTO arena_mode_stats VALUES(3,'teamFight',50,20,25,5,1.25,1,2,'{}',200,NULL);
      INSERT INTO arena_mode_stats VALUES(3,'lastHero',50,20,25,5,1.25,1,2,'{}',200,NULL);
      INSERT INTO arena_mode_stats VALUES(3,'checkpoint',50,20,25,5,1.25,1,2,'{}',200,NULL);
      INSERT INTO arena_mode_stats VALUES(3,'shootOutDuo',50,20,25,5,1.25,1,2,'{}',200,NULL);
      CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats;
    `);
    db.close();
    new DatabaseSync(progressionPath).close();

    const run = () => {
      const child = spawnSync(process.execPath, ["--experimental-strip-types", "--experimental-sqlite",
        "scripts/materialize-leaderboards.mjs"], { cwd: process.cwd(), encoding: "utf8", env: {
          ...process.env, SQLITE_PATH: sourcePath, PROGRESSION_SQLITE_PATH: progressionPath,
          LEADERBOARD_SQLITE_PATH: publicationPath, SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "s1",
          SEASONAL_STARTS_AT: "100", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
          LEADERBOARD_ACTIVITY_CUTOFF_MS: "100", LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100",
        } });
      assert.equal(child.status, 0, child.stderr);
      return child.stdout.trim().split("\n").map((line) => JSON.parse(line));
    };

    const initial = run();
    assert.equal(initial.length, 13);
    assert.ok(initial.every((row) => row.kind === "full" && row.fullReason === "journal_initialized"));

    const changed = new DatabaseSync(sourcePath);
    changed.exec(`BEGIN;
      UPDATE players SET nickname='Regular2',pmc_killed_pmc=31 WHERE aid=1;
      UPDATE mode_players SET pmc_killed_pmc=41 WHERE mode='pve' AND aid=2;
      UPDATE arena_mode_stats SET
        kills=CASE WHEN arena_mode='overall' THEN NULL ELSE 26 END, hours=55, upstream_version=2,
        fetched_at=${ARENA_PVE_SCAN_CUTOFF_MS}
        WHERE aid=3;
      UPDATE arena_mode_stats SET best_arp=1600 WHERE aid=3 AND arena_mode='overall';
      UPDATE mode_players SET stats_json='updated',fetched_at=${ARENA_PVE_SCAN_CUTOFF_MS} WHERE mode='arena' AND aid=3;
      INSERT INTO mode_players SELECT mode,5,'After only',profile_updated_at,fetched_at,pmc_killed_pmc,pmc_deaths,
        pmc_raids,hours,last_played_at,pvp_stats_known,pvp_stats_version,prestige,stats_json
        FROM mode_players WHERE mode='arena' AND aid=3;
      INSERT INTO arena_mode_stats SELECT 5,arena_mode,hours,games_count,kills,deaths,kills_per_match,
        upstream_version,parser_version,raw_json,fetched_at,best_arp FROM arena_mode_stats WHERE aid=3;
      INSERT INTO mode_players SELECT mode,6,'Before only',profile_updated_at,201,pmc_killed_pmc,pmc_deaths,
        pmc_raids,hours,last_played_at,pvp_stats_known,pvp_stats_version,prestige,stats_json
        FROM mode_players WHERE mode='arena' AND aid=3;
      INSERT INTO arena_mode_stats SELECT 6,arena_mode,hours,games_count,kills,deaths,kills_per_match,
        upstream_version,parser_version,raw_json,${ARENA_PVE_SCAN_CUTOFF_MS - 1},best_arp
        FROM arena_mode_stats WHERE aid=3;
      COMMIT;`);
    changed.close();
    const seasonal = new DatabaseSync(progressionPath);
    seasonal.prepare(`INSERT INTO player_profiles
      (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
       experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,
       first_seen_at,last_seen_at,pmc_killed_pmc,pvp_stats_version,pvp_stats_parser_version,leaderboard_activity_at)
      VALUES ('seasonal','s1',4,'Season',200000,200000,50,1000,20,0,10,4,30,16,200000,200000,16,1,1,200000)`).run();
    seasonal.close();

    const delta = run();
    assert.ok(delta.filter((row) => row.scope.startsWith("arena:")).every((row) =>
      row.sourceChanges === 3 && row.kind === (row.scope.endsWith(":after-pve") ? "full" : "incremental")));
    assert.ok(delta.filter((row) => row.scope === "regular" || row.scope === "pve")
      .every((row) => row.kind === "incremental" && row.sourceChanges === 1), JSON.stringify(delta));
    assert.equal(delta.find((row) => row.scope === "seasonal:s1")?.kind, "full");
    const seasonalUpdate = new DatabaseSync(progressionPath);
    seasonalUpdate.prepare(`UPDATE player_profiles SET profile_updated_at=200001,pmc_killed_pmc=17
      WHERE mode='seasonal' AND cycle_id='s1' AND aid=4`).run();
    seasonalUpdate.close();
    const seasonalDelta = run();
    assert.ok(seasonalDelta.filter((row) => row.scope !== "seasonal:s1")
      .every((row) => row.kind === "incremental" && row.sourceChanges === 0));
    assert.deepEqual(Object.fromEntries(Object.entries(seasonalDelta.find((row) => row.scope === "seasonal:s1"))
      .filter(([key]) => ["kind", "sourceChanges", "changedMembers"].includes(key))),
    { kind: "incremental", sourceChanges: 1, changedMembers: 1 });
    const idle = run();
    assert.ok(idle.every((row) => row.kind === "incremental" && row.sourceChanges === 0 && row.changedMembers === 0));

    const published = new DatabaseSync(publicationPath);
    published.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    const reader = createLeaderboardReader(published, "excluded_players");
    for (const [period, expected] of [["before-pve", [3, 6]], ["after-pve", [3, 5]]]) {
      for (const mode of ARENA_LEADERBOARD_MODES) {
        const config = { ...leaderboardScope("arena", mode, period), activityCutoffMs: 100 };
        const page = reader.readPage(config, "primary", 3, 100);
        assert.deepEqual(page.top.map((row) => row.aid).sort(), expected);
        assert.equal(page.meta.arenaPeriod, period);
        assert.equal(page.subject.stats.kills, period === "before-pve" ? 25 : 26);
        assert.ok(page.meta.arenaTabs.every((tab) => tab.knownMatchProfiles === 2));
      }
    }
    const scores = published.prepare(`SELECT m.scope,m.score,m.stats_json,o.k1 FROM leaderboard_members m
      JOIN leaderboard_current c ON c.scope=m.scope AND c.generation=m.generation
      JOIN leaderboard_order o ON o.scope=m.scope AND o.generation=m.generation AND o.aid=m.aid AND o.sort='score'`).all();
    assert.equal(scores.length, 23);
    assert.ok(scores.every((row) => row.k1 > 0 && row.k1 === JSON.parse(row.stats_json).performanceScore));
    const blast = scores.find((row) => row.scope === 'arena:blastGang:initial');
    assert.equal(blast.score, 1500); // Primary ARP stays independent from the composite score.
    assert.notEqual(blast.k1, blast.score);
    assert.ok(scores.filter((row) => row.scope === 'regular' || row.scope === 'pve' || row.scope === 'seasonal:s1')
      .every((row) => row.k1 === row.score));
    const beforeUnavailable = published.prepare("SELECT scope,generation,generated_at FROM leaderboard_current ORDER BY scope").all();
    published.close();
    const unavailable = spawnSync(process.execPath, ["--experimental-strip-types", "--experimental-sqlite",
      "scripts/materialize-leaderboards.mjs"], { cwd: process.cwd(), encoding: "utf8", env: {
        ...process.env, SQLITE_PATH: sourcePath, PROGRESSION_SQLITE_PATH: join(directory, "missing.db"),
        LEADERBOARD_SQLITE_PATH: publicationPath, SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "s1",
        SEASONAL_STARTS_AT: "100", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
        LEADERBOARD_ACTIVITY_CUTOFF_MS: "100", LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100",
      } });
    assert.notEqual(unavailable.status, 0);
    const unchanged = new DatabaseSync(publicationPath);
    assert.deepEqual(unchanged.prepare("SELECT scope,generation,generated_at FROM leaderboard_current ORDER BY scope").all(),
      beforeUnavailable);
    unchanged.close();
  } finally {
    // Best-effort cleanup: a bare rmSync that throws here replaces the real
    // assertion failure with an EPERM.
    try { rmSync(directory, { recursive: true, force: true }); } catch { /* SQLite may retain the adapter briefly. */ }
  }
});
