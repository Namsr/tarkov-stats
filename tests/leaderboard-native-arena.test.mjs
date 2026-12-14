import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { ARENA_LEADERBOARD_MODES, ARENA_PVE_SCAN_CUTOFF_MS as cutoff } from "../lib/leaderboard/config.ts";

const binary = process.env.LEADERBOARD_RUST_BIN ??
  `rust/cohort-worker/target/release/tarkov-leaderboard${process.platform === "win32" ? ".exe" : ""}`;
const skip = !existsSync(binary) && "Build the release Rust worker with npm run rust:build";
const closeScore = (actual, expected) => {
  if (expected == null) assert.equal(actual, expected);
  else assert(Math.abs(actual - expected) <= Math.max(1, expected) * 1e-14, `${actual} != ${expected}`);
};

function snapshot(file) {
  const db = new DatabaseSync(file, { readOnly: true });
  try {
    return db.prepare("SELECT scope,generation FROM leaderboard_current WHERE scope LIKE 'arena:%' ORDER BY scope").all()
      .map(({ scope, generation }) => {
        // The stored member rank is only a build-time hint; the public reader
        // uses the current ordinal in leaderboard_order, also after deltas.
        const members = db.prepare(`SELECT aid,nickname,status,score,source_fingerprint,stats_json
          FROM leaderboard_members WHERE scope=? AND generation=? ORDER BY aid`).all(scope, generation)
          .map(({ stats_json, ...row }) => ({ ...row, stats: JSON.parse(stats_json) }));
        const orders = db.prepare(`SELECT sort,aid,ordinal,k1,k2,k3,k4,k5,stable_key FROM leaderboard_order
          WHERE scope=? AND generation=? ORDER BY sort,ordinal`).all(scope, generation);
        const meta = db.prepare(`SELECT meta_json FROM leaderboard_generations WHERE scope=? AND generation=?`).get(scope, generation);
        return { scope, generation, members, orders, meta: JSON.parse(meta.meta_json) };
      });
  } finally { db.close(); }
}

function equivalent(native, node) {
  assert.deepEqual(native.map((b) => b.scope), node.map((b) => b.scope));
  for (const [index, board] of node.entries()) {
    const actual = native[index];
    const scalarPrimary = !board.scope.startsWith("arena:blastGang") && !board.scope.startsWith("arena:lastHero");
    assert.deepEqual(actual.meta, board.meta);
    assert.equal(actual.members.length, board.members.length);
    board.members.forEach(({ score, stats: { performanceScore, ...stats }, ...member }, i) => {
      const { score: candidate, stats: { performanceScore: nativeScore, ...nativeStats }, ...nativeMember } = actual.members[i];
      assert.deepEqual({ ...nativeMember, stats: nativeStats }, { ...member, stats });
      closeScore(nativeScore, performanceScore);
      if (scalarPrimary) closeScore(candidate, score);
      else assert.equal(candidate, score);
    });
    assert.equal(actual.orders.length, board.orders.length);
    board.orders.forEach(({ k1, ...order }, i) => {
      const { k1: key, ...nativeOrder } = actual.orders[i];
      assert.deepEqual(nativeOrder, order, `${board.scope} ${order.sort} #${order.ordinal}`);
      if (order.sort === "score" || (order.sort === "primary" && scalarPrimary)) closeScore(key, k1);
      else assert.equal(key, k1);
    });
  }
}

test("Arena Rust leaderboard preserves every period, composite key and mixed incremental order", { skip }, () => {
  const dir = mkdtempSync(join(tmpdir(), "rust-arena-leaderboard-"));
  const sourcePath = join(dir, "players.db");
  const source = new DatabaseSync(sourcePath);
  try {
    source.exec(`CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,fetched_at INTEGER,
        pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,last_played_at INTEGER,
        pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER);
      CREATE TABLE mode_players AS SELECT 'pve' mode, players.*, '{}' AS stats_json FROM players WHERE 0;
      CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,hours REAL,games_count INTEGER,kills INTEGER,deaths INTEGER,
        upstream_version INTEGER,parser_version INTEGER,raw_json TEXT,fetched_at INTEGER,best_arp REAL,current_arp REAL,
        gameplay_activity_at INTEGER,PRIMARY KEY(aid,arena_mode));
      CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats WHERE 0;
      CREATE INDEX arena_fixture_history_lookup ON arena_mode_stats_history(aid,arena_mode,upstream_version DESC,parser_version DESC);
      INSERT INTO excluded_players VALUES (12);`);
    const fixture = [ // aid, matches, kills, deaths, current ARP, best ARP
      [1,20,100,5,1700,1900], [2,20,10,5,1600,2000], [3,30,10,10,null,1700],
      [4,20,1,0,1700,null], [5,20,1,0,1700,null], [6,20,200,null,1700,null],
      [7,0,0,0,0,2000], [8,2,5,2,null,null], [9,40,40,3,2000,null],
      [10,null,null,null,1700,null], [11,21,30,4,null,null], [12,25,40,3,2500,null],
      [13,20,24,4,900,null], [14,20,26,4,800,null],
      [15,20,45,9,1750,null], [16,20,40,8,1750,null], // tied ARP, matches and K/D; KPM decides
      [17,20,50,5,1650,null], [18,20,20,5,1650,null], // equal ARP/matches/class; K/D decides
    ];
    const more = Number(process.env.LEADERBOARD_ARENA_BENCH_ROWS || fixture.length);
    for (let aid = fixture.length + 1; aid <= more; aid++) {
      fixture.push([aid, 20 + aid * 97 % 2206, aid * 313 % 29011, aid * 121 % 4613,
        1000 + (aid % 600), null]);
    }
    const profile = source.prepare(`INSERT INTO mode_players(mode,aid,nickname,profile_updated_at,fetched_at,stats_json)
      VALUES ('arena',?, ?,2,?, '{}')`);
    const latest = source.prepare("INSERT INTO arena_mode_stats VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const history = source.prepare("INSERT INTO arena_mode_stats_history VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)");
    source.exec("BEGIN");
    for (const [aid, matches, kills, deaths, current, best] of fixture) {
      const fetched = aid === 13 ? cutoff - 10 : cutoff + 10;
      profile.run(aid, `Arena ${aid}`, fetched);
      for (const mode of ["overall", ...ARENA_LEADERBOARD_MODES]) {
        const overall = mode === "overall";
        const raw = aid === 8 && overall ? '{"sourceCounters":{"BestArp":1500}}' : '{}';
        const row = [aid, mode, aid === 10 ? null : 50, overall ? null : matches, overall ? null : kills,
          overall ? null : deaths, 2, 5, raw, fetched, overall ? best : null, overall ? current : null,
          aid === 9 ? 1 : aid === 8 ? null : cutoff - 100];
        latest.run(...row);
        if (aid !== 13 && aid !== 14) {
          row[6] = 1; row[9] = cutoff - 10;
          history.run(...row);
        }
      }
    }
    source.exec("COMMIT");
    const file = (backend) => join(dir, `${backend}.db`);
    const run = (store, backend, { season = "initial", executable = binary, args = [] } = {}) => {
      const result = spawnSync(process.execPath, ["--experimental-strip-types", "--experimental-sqlite", "scripts/materialize-leaderboards.mjs", ...args], {
        encoding: "utf8", env: { ...process.env, SQLITE_PATH: sourcePath, LEADERBOARD_SQLITE_PATH: file(store),
          SEASONAL_ENABLED: "false", LEADERBOARD_ARP_SEASON_ID: season, LEADERBOARD_ARP_SEASON_CONFIRMED: "false",
          LEADERBOARD_ACTIVITY_CUTOFF_MS: "100", LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100",
          LEADERBOARD_ARENA_MINIMUM_MATCHES: "6", LEADERBOARD_LAST_HERO_MINIMUM_MATCHES: "20",
          LEADERBOARD_REGULAR_BACKEND: "node", LEADERBOARD_PVE_BACKEND: "node", LEADERBOARD_SEASONAL_BACKEND: "node",
          LEADERBOARD_ARENA_BACKEND: backend, LEADERBOARD_RUST_BIN: executable },
      });
      const rows = result.stdout.trim().split("\n").filter(Boolean).map(JSON.parse);
      const boards = rows.filter(({ scope }) => scope.startsWith("arena:"));
      if (process.env.LEADERBOARD_ARENA_BENCH_ROWS && result.status === 0) {
        console.log(JSON.stringify({ kind: "arena_leaderboard", backend, rows: fixture.length,
          totalScopeMs: boards.reduce((n, r) => n + r.durationMs, 0), operation: boards[0]?.kind }));
      }
      return { result, boards, rows };
    };
    const runOk = (...args) => {
      const { result, boards, rows } = run(...args);
      assert.equal(result.status, 0, result.stderr);
      assert.equal(boards.length, 10);
      assert.ok(rows.filter((r) => !r.scope.startsWith("arena:")).every((r) => r.backend == null));
      return boards;
    };
    for (const backend of ["", "rust"]) {
      const boards = runOk(backend || "node", backend);
      assert.ok(boards.every((r) => r.kind === "full" && r.backend === (backend || undefined)));
    }
    if (process.env.LEADERBOARD_ARENA_BENCH_ROWS) {
      equivalent(snapshot(file("rust")), snapshot(file("node")));
      // Repeat full rebuilds in opposite order on equal publication history.
      for (const backend of ["rust", "node"]) runOk(backend, backend, { args: ["--full"] });
    }
    const initial = snapshot(file("rust"));
    equivalent(initial, snapshot(file("node")));
    for (const board of initial.filter((entry) => entry.scope.includes("blastGang"))) {
      assert.deepEqual(board.orders.filter(({ sort, aid }) => sort === "primary" && aid <= 18).map(({ aid }) => aid),
        [15,16,3,4,5,1,6,10,17,18,2,8,board.scope.endsWith(":after-pve") ? 14 : 13,7]);
    }
    for (const board of initial.filter((entry) => entry.scope.includes("lastHero"))) {
      const list = (sort) => board.orders.filter((r) => r.sort === sort).map(({ aid, ordinal }) => [aid, ordinal]);
      assert.deepEqual(list("primary"), list("killsPerMatch"));
      assert.notDeepEqual(list("primary"), list("score"));
    }

    source.exec(`UPDATE arena_mode_stats SET current_arp=2700 WHERE aid=2 AND arena_mode='overall';
      UPDATE arena_mode_stats_history SET current_arp=2700 WHERE aid=2 AND arena_mode='overall';
      UPDATE arena_mode_stats SET kills=10, deaths=0 WHERE aid=6 AND arena_mode='lastHero';
      DELETE FROM arena_mode_stats WHERE aid=7 AND arena_mode='overall';
      UPDATE mode_players SET stats_json='changed' WHERE aid IN (2,6,7);`);
    assert.notEqual(run("rust", "rust", { executable: join(dir, "missing-worker") }).result.status, 0);
    assert.deepEqual(snapshot(file("rust")), initial, "worker failure must not advance any Arena generation");
    for (const backend of ["node", "rust"]) {
      const delta = runOk(backend, backend);
      assert.ok(delta.every((r) => r.kind === "incremental" && r.sourceChanges === 3));
    }
    const final = snapshot(file("rust"));
    equivalent(final, snapshot(file("node")));
    assert.deepEqual(final.map((r) => r.generation), initial.map((r) => r.generation));
    assert.ok(final.filter(({ scope }) => scope.includes("blastGang")).every(({ orders }) =>
      orders.find(({ sort }) => sort === "primary").aid === 2));

    assert.ok(runOk("rust", "node").every((r) => r.kind === "full" && r.fullReason === "backend"));
    equivalent(snapshot(file("rust")), snapshot(file("node")));
    for (const backend of ["node", "rust"]) runOk(`unconfirmed-${backend}`, backend, { season: "unconfirmed" });
    const unconfirmed = snapshot(file("unconfirmed-rust"));
    equivalent(unconfirmed, snapshot(file("unconfirmed-node")));
    for (const { orders, members } of unconfirmed.filter(({ scope }) => scope.includes("blastGang"))) {
      assert.ok(!orders.some(({ sort }) => sort === "primary"));
      assert.ok(orders.some(({ sort }) => sort === "score"));
      assert.ok(members.some(({ status }) => status === "season_unverified"));
    }
  } finally {
    source.close();
    try { rmSync(dir, { recursive: true, force: true }); } catch { }
  }
});

test("the Arena IPC rejects unsupported and malformed keys without publishing", { skip }, () => {
  const encode = (values) => {
    const bytes = Buffer.alloc(values.length * 8);
    values.forEach((value, i) => bytes.writeDoubleLE(value, i * 8));
    return bytes;
  };
  const header = [2, 6, 1, ...Array(7).fill(NaN), 1, 1];
  const row = [1, 1, 25, 30, 2, 100, 1500, 1700];
  const valid = spawnSync(binary, [], { input: encode([...header, ...row]) });
  assert.equal(valid.status, 0, String(valid.stderr));
  assert.equal(valid.stdout.readUInt32LE(8), 1);
  const variants = [[header.with(10, 4), row], [header.with(11, 2), row],
    [header, row.with(0, 1.5)], [header, row.with(6, Infinity)], [header, row.with(5, -1)]];
  for (const [invalidHeader, invalidRow] of variants) {
    const rejected = spawnSync(binary, [], { input: encode([...invalidHeader, ...invalidRow]) });
    assert.notEqual(rejected.status, 0);
    assert.equal(rejected.stdout.length, 0);
  }
});
