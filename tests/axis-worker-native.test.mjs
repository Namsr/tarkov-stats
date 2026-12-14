import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_SERVER_ID, AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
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
async function provider(t, broken = false) {
  const dir = mkdtempSync(join(tmpdir(), "axis-native-worker-"));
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
  db = new DatabaseSync(path);
  const store = createAxisLeagueStore(db);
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
  return { hits, env, urls, store, invoke };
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
