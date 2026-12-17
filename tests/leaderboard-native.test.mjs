import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";

const binary = process.env.LEADERBOARD_RUST_BIN ??
  `rust/cohort-worker/target/release/tarkov-leaderboard${process.platform === "win32" ? ".exe" : ""}`;

for (const scope of ["regular", "pve"]) {
  test(`Rust ${scope} leaderboard CLI matches all published sorts on full and incremental builds`, {
    skip: !existsSync(binary) && "Build the release Rust worker with npm run rust:build",
  }, () => checkNativeMode(scope));
}

function checkNativeMode(scope) {
  const dir = mkdtempSync(join(tmpdir(), "rust-leaderboard-test-"));
  const sourcePath = join(dir, "players.db");
  const source = new DatabaseSync(sourcePath);
  try {
    source.exec(`
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,
        pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,last_played_at INTEGER,
        pvp_stats_known INTEGER,pvp_stats_version INTEGER);
      CREATE TABLE mode_players AS SELECT 'pve' mode, players.*, '{}'
        AS stats_json FROM players WHERE 0;
      CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kills INTEGER,deaths INTEGER,
        kills_per_match REAL,upstream_version INTEGER,parser_version INTEGER,raw_json TEXT,fetched_at INTEGER,best_arp INTEGER,
        PRIMARY KEY(aid,arena_mode));
      INSERT INTO players VALUES
        (1,'tie first',1,200,30,5,20,100,200,1,1),
        (2,'tie second',1,200,30,5,20,100,200,1,1),
        (3,'deathless',1,200,7,0,20,7.5,200,1,1),
        (4,'old',1,200,30,5,20,100,99,1,1),
        (5,'unknown',1,200,30,5,20,100,200,0,1),
        (6,'small sample',1,200,30,5,1,100,200,1,1),
        (7,'no hours',1,200,20,12,30,NULL,200,1,1),
        (8,'zero kills',1,200,0,5,25,90,200,1,1),
        (9,'no deaths',1,200,9,NULL,25,200,200,1,1),
        (10,'excluded',1,200,80,2,70,100,200,1,1);
      INSERT INTO excluded_players VALUES (10);
    `);
    const size = Number(process.env.LEADERBOARD_BENCH_ROWS || 512);
    const insert = source.prepare("INSERT INTO players VALUES (?,?,1,200,?,?,?,?,200,1,1)");
    source.exec("BEGIN");
    for (let aid = 11; aid <= size; aid++) {
      insert.run(aid, `P${aid}`, aid * 313 % 29011, aid * 121 % 4613, 5 + aid * 97 % 2206, aid * 17 % 12001 / 3);
    }
    source.exec("COMMIT");
    source.exec("ALTER TABLE players ADD COLUMN prestige INTEGER; ALTER TABLE mode_players ADD COLUMN prestige INTEGER");
    if (scope === "pve") {
      // Same accounts, different counters: a PvE publication cannot reuse Regular data.
      // stats_json intentionally contradicts the versioned exact PMC columns.
      source.exec(`INSERT INTO mode_players SELECT 'pve', aid, nickname, profile_updated_at, fetched_at,
        pmc_killed_pmc + 3, pmc_deaths, pmc_raids, hours, last_played_at, pvp_stats_known, pvp_stats_version,
        '{"pmcKilledPmc":999999,"pvpStatsVersion":0}', 2 FROM players;
        UPDATE mode_players SET pvp_stats_version=0 WHERE aid=9;`);
    }
    const run = (store, backend, executable = binary, args = []) => {
      const t = performance.now();
      const p = spawnSync(process.execPath, ["--experimental-strip-types", "scripts/materialize-leaderboards.mjs", ...args], {
        encoding: "utf8", env: { ...process.env, SQLITE_PATH: sourcePath, LEADERBOARD_SQLITE_PATH: join(dir, store),
          SEASONAL_ENABLED: "false", LEADERBOARD_ACTIVITY_CUTOFF_MS: "100",
          LEADERBOARD_REGULAR_BACKEND: scope === "regular" ? backend : "node",
          LEADERBOARD_PVE_BACKEND: scope === "pve" ? backend : "node",
          LEADERBOARD_RUST_BIN: executable },
      });
      const lines = p.stdout.trim().split("\n").filter(Boolean).map(JSON.parse);
      const selected = lines.find((line) => line.scope === scope);
      if (process.env.LEADERBOARD_BENCH_ROWS && p.status === 0)
        console.log(JSON.stringify({ size, backend, wallMs: Math.round(performance.now()-t), ...selected }));
      if (p.status === 0) assert.deepEqual(lines.filter((line) => line.backend === "rust").map((line) => line.scope),
        backend === "rust" ? [scope] : []);
      return { status: p.status, stderr: p.stderr, selected };
    };
    const parity = () => {
      const snapshot = (store) => {
        const db = new DatabaseSync(join(dir, store), { readOnly: true });
        try {
          const generation = db.prepare("SELECT generation FROM leaderboard_current WHERE scope=?").get(scope).generation;
          const ranks = db.prepare(`SELECT sort,aid,ordinal FROM leaderboard_order WHERE scope=?
            AND generation=? ORDER BY sort,ordinal`).all(scope, generation);
          const members = db.prepare(`SELECT aid,status,score,stats_json FROM leaderboard_members
            WHERE scope=? AND generation=? ORDER BY aid`).all(scope, generation)
            .map(({ stats_json, score, ...m }) => {
              const { performanceScore, ...stats } = JSON.parse(stats_json);
              assert.equal(performanceScore, score);
              return { ...m, stats, score };
            });
          const params = db.prepare("SELECT params_json FROM leaderboard_generations WHERE scope=? AND generation=?")
            .get(scope, generation);
          return { generation, members, ranks, formula: JSON.parse(params.params_json).formula };
        } finally { db.close(); }
      };
      const a = snapshot("node.db"), b = snapshot("rust.db");
      assert.deepEqual(b.formula, a.formula);
      assert.deepEqual(b.ranks, a.ranks);
      assert.equal(a.members.length, b.members.length);
      for (let i = 0; i < a.members.length; i++) {
        const { score: ts, ...expected } = a.members[i];
        const { score: rs, ...actual } = b.members[i];
        assert.deepEqual(actual, expected);
        if (ts === null) assert.equal(rs, null);
        else assert(Math.abs(rs - ts) <= Math.max(1, ts) * 1e-14);
      }
      return b.generation;
    };

    for (const [store, backend] of [["node.db", "node"], ["rust.db", "rust"]]) {
      const result = run(store, backend);
      assert.equal(result.status, 0, result.stderr);
      assert.equal(result.selected.kind, "full");
    }
    const initial = parity();
    if (scope === "regular" && process.platform !== "win32") {
      // The wrapper passes the scorer-version gate but fails only calibration.
      const brokenCalibration = join(dir, "reject-calibration");
      writeFileSync(brokenCalibration, '#!/bin/sh\n[ "$1" = "--score-version" ] && { echo 1; exit 0; }\nexit 42\n', { mode: 0o700 });
      const savedCursor = () => {
        const pub = new DatabaseSync(join(dir, "rust.db"), { readOnly: true });
        try { return pub.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode='regular'").get().change_id; }
        finally { pub.close(); }
      };
      const cursor = savedCursor();
      const failed = run("rust.db", "rust", brokenCalibration, ["--recalibrate"]);
      assert.equal(failed.status, 1);
      assert.match(failed.stderr, /Rust leaderboard reference calculation failed/);
      assert.equal(parity(), initial, "failed Rust calibration must not publish a new generation");
      assert.equal(savedCursor(), cursor, "failed Rust calibration must not advance the cursor");
    }
    if (scope === "pve") {
      const pub = new DatabaseSync(join(dir, "rust.db"), { readOnly: true });
      try {
        const rows = pub.prepare(`SELECT aid, status, stats_json FROM leaderboard_members
          WHERE scope='pve' AND generation=? AND aid IN (1,9,10) ORDER BY aid`).all(initial);
        assert.deepEqual(rows.map(({ aid, status, stats_json }) => {
          const stats = JSON.parse(stats_json);
          return [aid, status, stats.kills, stats.prestige];
        }), [[1, "ranked", 33, 2], [9, "missing_metrics", null, 2]]);
      } finally { pub.close(); }
    }
    if (process.env.LEADERBOARD_BENCH_ROWS) {
      // Second generation on databases with the same retained history, opposite order.
      for (const [store, backend] of [["rust.db", "rust"], ["node.db", "node"]]) {
        const result = run(store, backend, binary, ["--full"]);
        assert.equal(result.status, 0, result.stderr);
      }
      parity();
    }
    const beforeDelta = parity();
    const table = scope === "pve" ? "mode_players" : "players";
    source.exec(`UPDATE ${table} SET pmc_killed_pmc=109 WHERE aid IN (1,3);
      UPDATE ${table} SET pmc_deaths=0 WHERE aid=2; DELETE FROM ${table} WHERE aid=5;`);
    const failed = run("rust.db", "rust", join(dir, "missing-worker"));
    assert.notEqual(failed.status, 0);
    assert.equal(parity(), beforeDelta);
    for (const [store, backend] of [["node.db", "node"], ["rust.db", "rust"]]) {
      const result = run(store, backend);
      assert.equal(result.status, 0, result.stderr);
      assert.equal(result.selected.kind, "incremental");
      assert.equal(result.selected.changedMembers, 4);
    }
    assert.equal(parity(), beforeDelta);
    const switched = run("rust.db", "node");
    assert.equal(switched.status, 0, switched.stderr);
    assert.equal(switched.selected.fullReason, "backend");
    assert.notEqual(parity(), initial);
  } finally {
    source.close();
    try { rmSync(dir, { recursive: true, force: true }); } catch { }
  }
}

test("the Rust full-build path crosses the IPC row limit without restarting global ranks", {
  skip: !existsSync(binary) && "Build the release Rust worker with npm run rust:build",
}, () => {
  const dir = mkdtempSync(join(tmpdir(), "rust-leaderboard-large-cli-"));
  const sourcePath = join(dir, "players.db");
  const source = new DatabaseSync(sourcePath);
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
      WITH RECURSIVE ids(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM ids WHERE aid<200001)
      INSERT INTO players SELECT aid,'P'||aid,1,200,10+aid%50,4+aid%40,20,100+aid%100,
        CASE WHEN aid%401=0 OR aid IN (1,200001) THEN 200 ELSE 99 END,1,1,0 FROM ids;`);
    const run = (backend, executable = binary, args = []) => spawnSync(process.execPath,
      ["--experimental-strip-types", "scripts/materialize-leaderboards.mjs", ...args], {
        encoding: "utf8", env: { ...process.env, SQLITE_PATH: sourcePath, LEADERBOARD_SQLITE_PATH: join(dir, backend + ".db"),
          SEASONAL_ENABLED: "false", LEADERBOARD_ACTIVITY_CUTOFF_MS: "100", LEADERBOARD_REGULAR_BACKEND: backend,
          LEADERBOARD_PVE_BACKEND: "node", LEADERBOARD_ARENA_BACKEND: "node", LEADERBOARD_RUST_BIN: executable },
      });
    function read(backend) {
      const cli = run(backend);
      assert.equal(cli.status, 0, cli.stderr);
      const full = cli.stdout.trim().split("\n").map((line) => JSON.parse(line)).find((line) => line.scope === "regular");
      assert.equal(full.kind, "full");
      if (backend === "rust") assert.equal(full.backend, "rust");
      const db = new DatabaseSync(join(dir, backend + ".db"), { readOnly: true });
      try {
        const members = db.prepare("SELECT COUNT(*) count FROM leaderboard_members WHERE scope='regular' AND generation=?");
        assert.equal(members.get(full.generation).count, 200001, "full builds cannot omit a row beyond the old limit");
        return {
          full,
          orders: db.prepare(`SELECT sort,aid,ordinal,k1,k2,k3,k4,k5,stable_key FROM leaderboard_order
            WHERE scope='regular' AND generation=? ORDER BY sort,ordinal`).all(full.generation),
          cursor: db.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode='regular'").get(),
        };
      } finally {
        db.close();
      }
    }
    const ts = read("node");
    const rs = read("rust");
    assert.equal(rs.full.rankedCount, 500);
    assert.equal(rs.full.rankedCount, ts.full.rankedCount);
    assert.deepEqual(new Set(rs.orders.map(({ sort }) => sort)), new Set(["primary", "score", "kd", "killsPerMatch", "kills", "hours"]));
    assert.equal(rs.orders.length, ts.orders.length);
    for (const [index, row] of rs.orders.entries()) {
      const { k1, ...rest } = row;
      const { k1: expected, ...reference } = ts.orders[index];
      assert.deepEqual(rest, reference);
      if (row.sort === "primary" || row.sort === "score") {
        assert.ok(Math.abs(k1 - expected) <= Math.max(1, expected) * 1e-14);
      } else assert.equal(k1, expected);
    }
    const primary = rs.orders.filter(({ sort }) => sort === "primary");
    const first = primary.find(({ aid }) => aid === 1);
    const last = primary.find(({ aid }) => aid === 200001);
    assert.equal(first.k1, last.k1);
    assert.ok(first.ordinal < last.ordinal, "equal scores from different batches share the same global tie-break");
    const failed = run("rust", join(dir, "missing-worker"), ["--full"]);
    assert.equal(failed.status, 1, "a missing Rust worker must not fall back to Node");
    assert.match(failed.stderr, /Rust leaderboard batch failed/);
    const db = new DatabaseSync(join(dir, "rust.db"), { readOnly: true });
    try {
      assert.equal(db.prepare("SELECT generation FROM leaderboard_current WHERE scope='regular'").get().generation, rs.full.generation);
      assert.deepEqual(db.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode='regular'").get(), rs.cursor);
    } finally {
      db.close();
    }
  } finally {
    source.close();
    try { rmSync(dir, { recursive: true, force: true }); } catch { }
  }
});

test("Rust calibration matches the reference formula on an unbounded row stream", {
  skip: !existsSync(binary) && "Build the release Rust worker with npm run rust:build",
}, async () => {
  const { referenceFormula } = await import("../lib/leaderboard/materialize.ts");
  const { nativeLeaderboardReference } = await import("../scripts/leaderboard-native-reference.mjs");
  process.env.LEADERBOARD_RUST_BIN = binary;
  function fixture(count) {
    return {
      *[Symbol.iterator]() {
        for (let i = 1; i <= count; i++) {
          yield {
            activityAt: i % 21 ? 100 : null,
            matches: i % 24 ? 20 + i % 700 : 18, kills: i % 47 ? 1 + i % 2231 : 0,
            deaths: i % 33 ? 1 + i % 321 : null,
          };
        }
      },
    };
  }
  for (const rows of [[], [{ activityAt: 100, matches: 20, kills: 50, deaths: 0 }],
    fixture(1), fixture(2), fixture(40001), fixture(200001)]) {
    assert.deepEqual(await nativeLeaderboardReference(rows, 100), referenceFormula(rows, 100));
  }
});
