import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { initializeSeasonalSchema } from "../lib/seasonal/storage.ts";

const binary = process.env.LEADERBOARD_RUST_BIN ??
  `rust/cohort-worker/target/release/tarkov-leaderboard${process.platform === "win32" ? ".exe" : ""}`;
const activeScope = "seasonal:s1";

test("Seasonal Rust CLI keeps cycle, cutoff, exclusions and published ranks on full and delta jobs", {
  skip: !existsSync(binary) && "Build the release Rust worker with npm run rust:build",
}, () => {
  const dir = mkdtempSync(join(tmpdir(), "seasonal-leaderboard-native-"));
  const playersPath = join(dir, "players.db");
  const progressionPath = join(dir, "progression.db");
  const players = new DatabaseSync(playersPath);
  const progression = new DatabaseSync(progressionPath);
  try {
    players.exec(`
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,
        pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,last_played_at INTEGER,
        pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER);
      CREATE TABLE mode_players AS SELECT 'pve' mode, players.*, '{}' AS stats_json FROM players WHERE 0;
      CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kills INTEGER,deaths INTEGER,
        kills_per_match REAL,upstream_version INTEGER,parser_version INTEGER,raw_json TEXT,fetched_at INTEGER,best_arp INTEGER,
        PRIMARY KEY(aid,arena_mode));
      INSERT INTO excluded_players VALUES (10);
    `);
    initializeSeasonalSchema(progression);
    const insert = progression.prepare(`
      INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,
        experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at,
        pmc_killed_pmc,pvp_stats_version,pvp_stats_parser_version,leaderboard_activity_at,confirmed_banned)
      VALUES ('seasonal',$cycle,$aid,$name,205000,205000,$hours,1000,$raids,0,10,$deaths,94,83,195000,205000,
        $kills,$known,3,$activity,$banned)`);
    const add = (aid, values = {}) => insert.run({ cycle: "s1", aid, name: `S${aid}`, hours: 45.25, raids: 22,
      deaths: 5, kills: 16, known: 1, activity: 200000, banned: 0, ...values });
    add(1);
    add(2);
    add(3, { deaths: 0, kills: 6 });
    add(4, { activity: 99999 }); // Before the season, despite the lower regular cutoff.
    add(5, { known: 0 });
    add(6, { raids: 5 });
    add(7, { hours: null });
    add(8, { banned: 1 });
    add(9);
    add(10);
    add(1, { cycle: "archived", name: "Do not replace S1", kills: 800, activity: 300000 });
    add(200, { cycle: "archived", activity: 300000 });
    progression.exec("INSERT INTO excluded_players VALUES (9,'admin_manual',200000)");

    const run = (store, backend, worker = binary, cycle = "s1") => {
      const result = spawnSync(process.execPath, ["--experimental-strip-types", "scripts/materialize-leaderboards.mjs"], {
        encoding: "utf8", env: { ...process.env, SQLITE_PATH: playersPath, PROGRESSION_SQLITE_PATH: progressionPath,
          LEADERBOARD_SQLITE_PATH: join(dir, store), LEADERBOARD_ACTIVITY_CUTOFF_MS: "1000",
          SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: cycle, SEASONAL_STARTS_AT: "100", SEASONAL_ENDS_AT: "",
          SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_COLLECTION_SOURCE: "operator",
          LEADERBOARD_REGULAR_BACKEND: "", LEADERBOARD_PVE_BACKEND: "", LEADERBOARD_ARENA_BACKEND: "",
          LEADERBOARD_SEASONAL_BACKEND: backend, LEADERBOARD_SEASONAL_MINIMUM_RAIDS: "6", LEADERBOARD_RUST_BIN: worker },
      });
      const lines = result.stdout.trim().split("\n").filter(Boolean).map(JSON.parse);
      return { result, lines, seasonal: lines.find((line) => line.scope === `seasonal:${cycle}`) };
    };
    const snapshot = (store) => {
      const db = new DatabaseSync(join(dir, store), { readOnly: true });
      try {
        const { generation, generated_at: generatedAt } =
          db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope=?").get(activeScope);
        const members = db.prepare(`SELECT aid,nickname,status,score,stats_json FROM leaderboard_members
          WHERE scope=? AND generation=? ORDER BY aid`).all(activeScope, generation).map(({ stats_json, score, ...member }) => {
          const { performanceScore, ...stats } = JSON.parse(stats_json);
          assert.equal(performanceScore, score);
          return { ...member, score, stats };
        });
        const ranks = db.prepare(`SELECT sort,aid,ordinal FROM leaderboard_order WHERE scope=?
          AND generation=? ORDER BY sort,ordinal`).all(activeScope, generation);
        const cursors = db.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode=?").get(activeScope);
        const scopes = db.prepare("SELECT scope FROM leaderboard_current ORDER BY scope").all().map(({ scope }) => scope);
        return { generation, generatedAt, members, ranks, cursors, scopes };
      } finally { db.close(); }
    };
    const parity = () => {
      const expected = snapshot("node.db");
      const actual = snapshot("rust.db");
      for (const key of ["ranks", "cursors", "scopes"]) assert.deepEqual(actual[key], expected[key]);
      assert.equal(actual.members.length, expected.members.length);
      actual.members.forEach(({ score, ...member }, i) => {
        const { score: reference, ...referenceMember } = expected.members[i];
        assert.deepEqual(member, referenceMember);
        if (reference === null) assert.equal(score, null);
        else assert(Math.abs(score - reference) <= Math.max(1, Math.abs(reference)) * 1e-14);
      });
      return actual;
    };

    // Invalid native binary proves the default never attempts the Rust worker.
    const node = run("node.db", "", join(dir, "missing-worker"));
    const rust = run("rust.db", "rust");
    for (const { result, seasonal } of [node, rust]) {
      assert.equal(result.status, 0, result.stderr);
      assert.equal(seasonal.kind, "full");
    }
    assert.equal(node.seasonal.backend, undefined);
    assert.deepEqual(rust.lines.filter(({ backend }) => backend === "rust").map(({ scope }) => scope), [activeScope]);
    const initial = parity();
    assert.equal(initial.scopes.includes("seasonal:archived"), false);
    assert.deepEqual(initial.members.map(({ aid, status }) => [aid, status]), [
      [1, "ranked"], [2, "ranked"], [3, "ranked"], [4, "inactive"],
      [5, "missing_metrics"], [6, "insufficient_sample"], [7, "missing_metrics"],
    ]);
    assert.equal(initial.members[0].nickname, "S1");
    assert.equal(initial.members[0].stats.kills, 16); // Exact PMC kills, not all kills.
    assert.deepEqual(initial.ranks.filter(({ sort }) => sort === "kills").slice(0, 2).map(({ aid }) => aid), [1, 2]);

    progression.exec(`
      UPDATE player_profiles SET pmc_killed_pmc=39 WHERE cycle_id='s1' AND aid=1;
      DELETE FROM player_profiles WHERE cycle_id='s1' AND aid=5;
      UPDATE player_profiles SET pmc_killed_pmc=999 WHERE cycle_id='archived' AND aid=1;`);
    const failed = run("rust.db", "rust", join(dir, "missing-worker"));
    assert.notEqual(failed.result.status, 0);
    assert.deepEqual(snapshot("rust.db"), initial);
    for (const [store, backend] of [["node.db", ""], ["rust.db", "rust"]]) {
      const { result, seasonal } = run(store, backend);
      assert.equal(result.status, 0, result.stderr);
      assert.equal(seasonal.kind, "incremental");
      assert.equal(seasonal.changedMembers, 2);
      assert.equal(seasonal.sourceChanges, 2);
    }
    const updated = parity();
    assert.equal(updated.generation, initial.generation);
    assert.equal(updated.members[0].stats.kills, 39);

    const next = run("rust.db", "rust", binary, "archived");
    assert.equal(next.result.status, 0, next.result.stderr);
    assert.equal(next.seasonal.kind, "full");
    assert.equal(next.seasonal.sourceChanges, 2);
    const afterSwitch = snapshot("rust.db");
    const { scopes, ...oldBoard } = afterSwitch;
    const { scopes: oldScopes, ...beforeSwitch } = updated;
    assert.deepEqual(scopes, [...oldScopes, "seasonal:archived"].sort());
    assert.deepEqual(oldBoard, beforeSwitch);
  } finally {
    progression.close();
    players.close();
    try { rmSync(dir, { recursive: true, force: true }); } catch { /* Do not hide assertion errors on Windows. */ }
  }
});
