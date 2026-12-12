import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import "./fixtures/rust-cohort-data.mjs";
import { startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

test("repeated leaderboard GETs see new profile snapshots on the cached SQLite connection", async () => {
  const dir = mkdtempSync(join(tmpdir(), "leaderboard-live-profile-"));
  Object.assign(process.env, {
    SQLITE_PATH: join(dir, "players.db"), LEADERBOARD_SQLITE_PATH: join(dir, "leaderboards.db"),
    SEASONAL_ENABLED: "false", LEADERBOARD_ACTIVITY_CUTOFF_MS: "100", LEADERBOARD_ENABLED: "true",
  });
  const source = new DatabaseSync(process.env.SQLITE_PATH);
  let server;
  try {
    source.exec(`
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,
        pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,last_played_at INTEGER,
        pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER);
      CREATE TABLE mode_players AS SELECT 'pve' mode, players.*, '{}' AS stats_json FROM players WHERE 0;
      CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kills INTEGER,deaths INTEGER,
        kills_per_match REAL,upstream_version INTEGER,parser_version INTEGER,raw_json TEXT,fetched_at INTEGER,best_arp INTEGER,
        PRIMARY KEY(aid,arena_mode));
      WITH RECURSIVE ids(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM ids WHERE aid<25)
      INSERT INTO players SELECT aid,'P'||aid,1,200,20+aid,10,25,50,200,1,1,0 FROM ids;
    `);
    const initial = spawnSync(process.execPath, ["--experimental-strip-types", "scripts/materialize-leaderboards.mjs"], {
      encoding: "utf8", env: process.env,
    });
    assert.equal(initial.status, 0, initial.stderr);
    const { GET: rank } = await import("../app/api/leaderboard/rank/route.ts");
    const { GET: page } = await import("../app/api/leaderboard/route.ts");
    const { NextRequest } = await import("next/server");
    server = await startTsGetAdapter((request) => request.nextUrl.pathname.endsWith("/rank") ? rank(request) : page(request), NextRequest);
    async function get(path) {
      const response = await fetch(server.base + path);
      assert.equal(response.status, 200);
      return response.json();
    }

    const path = "/api/leaderboard/rank?aid=1";
    const first = await get(path);
    assert.equal(first.subject.primaryRank, 25);
    assert.equal(first.subject.stats.kills, 21);
    source.exec("UPDATE players SET pmc_killed_pmc=1000, hours=130, profile_updated_at=2 WHERE aid=1");
    const second = await get(path);
    assert.equal(second.meta.generation, first.meta.generation, "the live overlay must work before the next publication");
    assert.equal(second.subject.primaryRank, 1);
    assert.equal(second.subject.stats.kills, 1000);
    const top = await get("/api/leaderboard?aid=1");
    assert.equal(top.top[0].aid, 1);
    assert.equal(top.subject.primaryRank, 1);

    source.exec("UPDATE players SET pmc_killed_pmc=21, hours=50, profile_updated_at=3 WHERE aid=1");
    const third = await get(path);
    assert.equal(third.meta.generation, first.meta.generation);
    assert.equal(third.subject.primaryRank, 25);
    assert.equal(third.subject.stats.kills, 21);
  } finally {
    await server?.stop();
    const { resetLeaderboardRuntimeForTests } = await import("../lib/leaderboard/runtime.ts");
    const { openLeaderboardDatabase } = await import("../lib/leaderboard/publication.ts");
    resetLeaderboardRuntimeForTests();
    if (existsSync(process.env.LEADERBOARD_SQLITE_PATH)) (await openLeaderboardDatabase()).close();
    source.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
