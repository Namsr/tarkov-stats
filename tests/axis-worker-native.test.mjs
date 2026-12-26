import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, readFileSync, realpathSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_SERVER_ID, AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { refreshAxisArchive } from "../lib/axis-history-sync.ts";
import { refreshAxisLeague } from "../lib/axis-league-sync.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const player = { id: "100", name: "Fixture standings", stats: {
  current_rank: 1, mmr: 1250, peak_mmr: 1300, totalgames: 9, wins: 6, losses: 3, winrate: 2 / 3,
  streak: 2, peak_streak: 3,
} };
const standings = { server_id: AXIS_SERVER_ID, channel_id: AXIS_CHANNEL_ID, display: "players",
  months: [{ month: "alltime", data: [player], pagination: { total_items: 1, total_pages: 1 } }] };
const history = { pagination: { current_page: 1, per_page: 50, total_items: 1, total_pages: 1 },
  data: [{ guild_id: AXIS_SERVER_ID, game_num: 2, queue_channel: AXIS_CHANNEL_ID,
    time: "2026-12-12T12:00:00Z", winner: 0, game: "Test queue",
    teams: [[{ id: "100", name: "Fixture standings", mmr: 1250 }], [{ id: "101", name: "Opponent", mmr: 1150 }]],
    matchdata: [["Map", ["Bowl"]]],
  }] };
const run = promisify(execFile);
async function provider(t, broken = false, cold = false) {
  // The initializer deliberately refuses paths under group/other-writable parents.
  const dir = mkdtempSync(join(cold ? realpathSync(process.cwd()) : tmpdir(), "axis-native-worker-"));
  const path = join(dir, "analytics.db");
  let db;
  let mock;
  t.after(async () => {
    try {
      mock?.closeAllConnections();
      if (mock?.listening) await new Promise(done => mock.close(done));
    } finally {
      try { db?.close(); } finally { removeClosedFixture(t, dir); }
    }
  });
  let store;
  if (!cold) {
    db = new DatabaseSync(path);
    store = createAxisLeagueStore(db);
  }
  const hits = [];
  mock = createServer((req, res) => {
    const query = new URL(req.url, "http://localhost");
    hits.push(query.pathname);
    if (broken && query.pathname === "/history") {
      res.writeHead(502).end();
      return;
    }
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify(query.pathname === "/history" ? history : standings));
  });
  await new Promise((done, reject) => { mock.once("error", reject); mock.listen(0, "127.0.0.1", done); });
  const server = `http://127.0.0.1:${mock.address().port}`;
  const urls = ["--archive-url", server + "/history", "--standings-url", server + "/standings"];
  const env = { ...process.env, PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path };
  const invoke = async (flags, sources = urls) => {
    const result = await run(rustBackendBinary(), ["run-axis-worker", ...flags, ...sources],
      { env, timeout: 12000, encoding: "utf8" });
    return JSON.parse(result.stdout);
  };
  return { hits, env, urls, path, store, invoke };
}

test("native AXIS worker combines both Rust collectors, while dry run leaves SQLite untouched", async (t) => {
  const f = await provider(t);
  const before = f.store.archiveState();
  const dry = await f.invoke(["--once", "--dry-run"]);
  assert.equal(dry.event, "axis_worker_cycle_v1");
  assert.equal(dry.state, "ok");
  assert.equal(dry.archive.state, "dry_run");
  assert.deepEqual(f.store.archiveState(), before);
  assert.equal(f.store.read().available, false);
  const reported = await f.invoke(["--once"]);
  assert.equal(reported.state, "ok");
  assert.equal(reported.archive.state, "published");
  assert.ok(f.store.archiveState().complete);
  assert.equal(f.store.read().players[0].id, "100");
  const seen = f.hits.length;
  const skipped = await f.invoke(["--once"]);
  assert.equal(skipped.state, "ok");
  assert.equal(skipped.archive.state, "skipped");
  assert.equal(f.hits.length, seen);
  await assert.rejects(f.invoke(["--once"], ["--archive-url", f.urls[1]]), /provide both/);
  await assert.rejects(f.invoke(["--once"], ["--archive-url", "https://not-loopback.invalid", ...f.urls.slice(2)]), /must be loopback/);
  assert.equal(f.hits.length, seen);
});

test("explicit AXIS bootstrap is cold-only and preserves Node rollback on the same database", { skip: process.platform === "win32" }, async (t) => {
  const f = await provider(t, false, true);
  const init = (path) => run(rustBackendBinary(), ["init-axis-worker-db", "--db", path],
    { env: f.env, timeout: 5000, encoding: "utf8" });
  const unrelated = join(dirname(f.path), "unrelated.db");
  await assert.rejects(init(unrelated), { code: 1 });
  assert.equal(existsSync(unrelated), false);
  writeFileSync(unrelated, "", { flag: "wx", mode: 0o600 });
  const other = new DatabaseSync(unrelated);
  try { other.exec("CREATE TABLE unrelated (id INTEGER PRIMARY KEY); INSERT INTO unrelated VALUES (1)"); }
  finally { other.close(); }
  const foreignBytes = readFileSync(unrelated);
  await assert.rejects(init(unrelated), { code: 1 });
  assert.deepEqual(readFileSync(unrelated), foreignBytes);

  writeFileSync(f.path, "", { flag: "wx", mode: 0o600 });
  const identity = () => {
    const stat = statSync(f.path);
    return [stat.dev, stat.ino];
  };
  const inode = identity();
  for (const suffix of ["-journal", "-wal", "-shm"]) {
    const sidecar = f.path + suffix;
    writeFileSync(sidecar, "private fixture marker", { flag: "wx", mode: 0o600 });
    await assert.rejects(init(f.path), { code: 1 });
    assert.equal(statSync(f.path).size, 0);
    assert.equal(readFileSync(sidecar, "utf8"), "private fixture marker");
    unlinkSync(sidecar);
  }
  assert.deepEqual(JSON.parse((await init(f.path)).stdout), { event: "axis_worker_db_init_v1", state: "initialized" });
  const initialized = readFileSync(f.path);
  assert.deepEqual(JSON.parse((await init(f.path)).stdout), { event: "axis_worker_db_init_v1", state: "unchanged" });
  assert.deepEqual(readFileSync(f.path), initialized);
  assert.deepEqual(identity(), inode);

  // The first real Rust tick must succeed before the old Node store is opened.
  const refreshed = await f.invoke(["--once"]);
  assert.equal(refreshed.state, "ok");
  assert.equal(refreshed.archive.state, "published");
  assert.deepEqual(f.hits.sort(), ["/history", "/standings"]);
  const warmed = readFileSync(f.path);
  await assert.rejects(init(f.path), { code: 1 });
  assert.deepEqual(readFileSync(f.path), warmed);

  const db = new DatabaseSync(f.path);
  try {
    const store = createAxisLeagueStore(db);
    assert.equal(store.read().players[0].mmr, 1250);
    assert.deepEqual(store.archiveMatchNumbers(), [2]);
    const now = Math.max(store.archiveState().attempted_at,
      db.prepare("SELECT attempted_at FROM axis_league_snapshot WHERE id=1").get().attempted_at) + 360_000;
    const updatedStandings = { ...standings, months: [{ ...standings.months[0],
      data: [{ ...player, stats: { ...player.stats, mmr: 1280 } }] }] };
    const updatedHistory = { ...history, pagination: { ...history.pagination, total_items: 2 },
      data: [{ ...history.data[0], game_num: 3, time: "2026-12-12T13:00:00Z" }, ...history.data] };
    const requested = [];
    const fixtureRequest = async (target) => {
      const path = new URL(target).pathname;
      const archive = path.startsWith("/api/v1/history/");
      assert(archive || path.startsWith("/api/v2/leaderboard/"));
      requested.push(archive ? "history" : "standings");
      return Response.json(archive ? updatedHistory : updatedStandings);
    };
    store.preparePlayerProfiles();
    await Promise.all([refreshAxisLeague(store, fixtureRequest, now), refreshAxisArchive(store, fixtureRequest, now)]);
    assert.deepEqual(requested.sort(), ["history", "standings"]);
    assert.equal(store.read().players[0].mmr, 1280);
    assert.deepEqual(store.archiveMatchNumbers().sort((a, b) => a - b), [2, 3]);
    assert.ok(store.archiveState().complete);
    assert.equal(db.prepare("PRAGMA integrity_check").get().integrity_check, "ok");
    assert.deepEqual(identity(), inode);
  } finally { db.close(); }
});

test("one failed upstream doesn't prevent the other Rust collector from publishing", async (t) => {
  const f = await provider(t, true);
  await assert.rejects(f.invoke(["--once"]), (error) => {
    assert.equal(error.code, 1);
    const state = JSON.parse(error.stdout);
    assert.equal(state.state, "degraded");
    assert.equal(state.archive.state, "failed");
    return true;
  });
  assert.equal(f.store.read().players[0].id, "100");
  assert.equal(f.store.archiveState().last_error, 1);
  assert.equal(f.store.archiveState().updated_at, null);
});

test("native worker processes a tick and gracefully exits on SIGTERM", { skip: process.platform === "win32" }, async (t) => {
  const f = await provider(t);
  const child = spawn(rustBackendBinary(), ["run-axis-worker", ...f.urls],
    { env: f.env, stdio: ["ignore", "pipe", "pipe"] });
  t.after(() => { if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL"); });
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  const [raw] = await once(lines, "line", { signal: AbortSignal.timeout(8000) });
  assert.equal(JSON.parse(raw).state, "ok");
  const quit = once(child, "exit", { signal: AbortSignal.timeout(3000) });
  child.kill("SIGTERM");
  assert.deepEqual(await quit, [0, null]);
});
