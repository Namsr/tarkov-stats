import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import "./fixtures/rust-cohort-data.mjs";
import { startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

const ranker = process.env.LEADERBOARD_RUST_BIN ??
  `rust/cohort-worker/target/release/tarkov-leaderboard${process.platform === "win32" ? ".exe" : ""}`;

const wasm = process.env.LEADERBOARD_RUST_WASM_PATH ??
  "rust/leaderboard-wasm/target/wasm32-unknown-unknown/release/tarkov_leaderboard_wasm.wasm";

test("the fresh rank overlay uses the published Rust scorer without falling back to TypeScript", {
  skip: ![ranker, wasm].every(existsSync) && "Build the release Rust worker and WASM scorer first",
}, async () => {
  const dir = mkdtempSync(join(tmpdir(), "leaderboard-fresh-rust-"));
  Object.assign(process.env, {
    SQLITE_PATH: join(dir, "players.db"), LEADERBOARD_SQLITE_PATH: join(dir, "leaderboards.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), AVERAGE_PUBLICATION_SQLITE_PATH: join(dir, "averages.db"),
    ADMIN_ANALYTICS_SQLITE_PATH: join(dir, "admin.db"), LEADERBOARD_RUST_WASM_PATH: wasm,
    SEASONAL_ENABLED: "false", LEADERBOARD_ACTIVITY_CUTOFF_MS: "100", LEADERBOARD_REGULAR_BACKEND: "rust",
    LEADERBOARD_PVE_BACKEND: "node", LEADERBOARD_ARENA_BACKEND: "node", LEADERBOARD_RUST_BIN: ranker,
  });
  const source = new DatabaseSync(process.env.SQLITE_PATH);
  let api;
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
    const publish = () => {
      const output = spawnSync(process.execPath, ["--experimental-strip-types", "scripts/materialize-leaderboards.mjs"], {
        encoding: "utf8", env: process.env,
      });
      assert.equal(output.status, 0, output.stderr);
      const result = output.stdout.trim().split("\n").map(JSON.parse).find(({ scope }) => scope === "regular");
      assert.equal(result.backend, "rust");
      return result;
    };
    const generation = publish();

    const { GET: rank } = await import("../app/api/leaderboard/rank/route.ts");
    const { GET: page } = await import("../app/api/leaderboard/route.ts");
    const { NextRequest } = await import("next/server");
    api = await startTsGetAdapter((request) => request.nextUrl.pathname.endsWith("/rank") ? rank(request) : page(request), NextRequest);
    const get = async (path) => {
      const response = await fetch(api.base + path);
      return { status: response.status, json: await response.json() };
    };

    assert.equal((await get("/api/leaderboard/rank?aid=1")).json.subject.primaryRank, 25);
    source.exec("UPDATE players SET pmc_killed_pmc=1000, hours=130 WHERE aid=1");
    const fresh = await get("/api/leaderboard/rank?aid=1");
    assert.equal(fresh.status, 200, JSON.stringify(fresh.json));
    assert.equal(fresh.json.subject.primaryRank, 1);
    assert.equal(fresh.json.subject.stats.kills, 1000);
    const personalized = await get("/api/leaderboard?aid=1");
    assert.equal(personalized.status, 200);
    assert.equal(personalized.json.top[0].aid, 1);
    assert.equal(personalized.json.subject.score, fresh.json.subject.score);

    const { leaderboardScope } = await import("../lib/leaderboard/config.ts");
    const { leaderboardSourceRows } = await import("../lib/leaderboard/source.ts");
    const { openLeaderboardDatabase } = await import("../lib/leaderboard/publication.ts");
    const { nativeCandidates } = await import("../scripts/leaderboard-native.mjs");
    const board = await openLeaderboardDatabase();
    const config = leaderboardScope("regular", null);
    const { formula } = JSON.parse(board.prepare("SELECT params_json FROM leaderboard_generations WHERE scope='regular'").get().params_json);
    const row = [...leaderboardSourceRows(source, config, 1)];
    const [sameWorker] = nativeCandidates(row, { config, formula }, false);
    assert.equal(fresh.json.subject.score, sameWorker.member.score, "the fresh score must exactly match the published scorer");

    process.env.LEADERBOARD_RUST_WASM_PATH = join(dir, "missing.wasm");
    assert.equal((await get("/api/leaderboard/rank?aid=1")).status, 503,
      "a changed player cannot switch back to the old scorer when Rust is unavailable");
    assert.equal((await get("/api/leaderboard?aid=1")).status, 503);
    const savedSubject = await get("/api/leaderboard/rank?aid=2");
    assert.equal(savedSubject.status, 200);
    assert.equal(savedSubject.json.subject.stats.kills, 22);
    const savedTop = await get("/api/leaderboard?limit=1");
    assert.equal(savedTop.status, 200);
    assert.equal(savedTop.json.top[0].aid, 25);

    process.env.LEADERBOARD_RUST_WASM_PATH = wasm;
    board.prepare(`UPDATE leaderboard_generations
      SET params_json=json_remove(params_json, '$.nativeScoreVersion') WHERE scope='regular' AND generation=?`)
      .run(generation.generation);
    assert.equal((await get("/api/leaderboard/rank?aid=1")).status, 503, "do not overlay a score from another Rust implementation");
    const rebuilt = publish();
    assert.equal(rebuilt.kind, "full");
    assert.equal(rebuilt.fullReason, "native_scorer");
    const recovered = await get("/api/leaderboard/rank?aid=1");
    assert.equal(recovered.status, 200);
    assert.equal(recovered.json.subject.primaryRank, 1);
    assert.notEqual(recovered.json.meta.generation, generation.generation);
  } finally {
    await api?.stop();
    const { resetLeaderboardRuntimeForTests } = await import("../lib/leaderboard/runtime.ts");
    const { openLeaderboardDatabase } = await import("../lib/leaderboard/publication.ts");
    resetLeaderboardRuntimeForTests();
    if (existsSync(process.env.LEADERBOARD_SQLITE_PATH)) (await openLeaderboardDatabase()).close();
    source.close();
    try { rmSync(dir, { recursive: true, force: true }); } catch { }
  }
});

test("the same Rust math gives bit-for-bit scores in the CLI and server WASM", {
  skip: ![ranker, wasm].every(existsSync) && "Build the release Rust worker and WASM scorer first",
}, async () => {
  process.env.LEADERBOARD_RUST_WASM_PATH = wasm;
  process.env.LEADERBOARD_RUST_BIN = ranker;
  const { leaderboardScope } = await import("../lib/leaderboard/config.ts");
  const { nativeLeaderboardScore } = await import("../lib/leaderboard/native-score.ts");
  const { nativeCandidates } = await import("../scripts/leaderboard-native.mjs");
  const config = leaderboardScope("regular", null);
  const rows = Array.from({ length: 10000 }, (_, i) => {
    const j = i % 9331;
    return { aid: i + 1, nickname: "fixture", sourceUpdatedAt: 1, parserVersion: 3, sourceRevision: 0,
      activityAt: j % 17 ? config.activityCutoffMs : null, activitySource: "skill",
      matches: j % 37 === 0 ? 5 : 20 + j % 1300,
      kills: j % 29 === 0 ? 0 : 15 + j * 37 % 92000,
      deaths: j % 31 === 0 ? 0 : 1 + j * 7 % 800,
      hours: j % 11 === 0 ? null : j % 97 === 0 ? 1e-11 : 50 + j * 3 % 90000, currentArp: null, bestArp: null,
    };
  });
  for (const weights of [[0.4, 0.3, 0.3], [1, 0, 0], [0, 0.5, 0.5]]) {
    const [killsWeight, kdWeight, killsPerMatchWeight] = weights;
    const formula = { killsWeight, kdWeight, killsPerMatchWeight, smoothing: 20,
      referenceTotalKills: 412, referenceKillsPerMatch: 1.233, referenceDeathsPerMatch: 0.6595 };
    const results = [...nativeCandidates(rows, { config, formula }, false)];
    for (const [index, row] of rows.entries()) {
      assert.ok(Object.is(await nativeLeaderboardScore(row, config, formula), results[index].member.stats.performanceScore),
        `account ${row.aid}: the candidate scorer cannot differ from the native publication scorer`);
    }
  }
});
