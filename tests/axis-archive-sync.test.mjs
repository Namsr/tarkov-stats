import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { promisify } from "node:util";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID, AXIS_SERVER_ID } from "../lib/axis-league.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const item = (n) => ({
  guild_id: AXIS_SERVER_ID, game_num: n, queue_channel: AXIS_CHANNEL_ID, game: "Blast Gang", winner: n % 2,
  time: new Date(Date.UTC(2026, 11, 12, 5, n)).toISOString(),
  matchdata: [["Map", [n % 2 ? "Bowl" : "Air Pit"]]],
  teams: [[{ id: "1", name: "One", mmr: 1200 + n, mmr_change: 10 }],
    [{ id: "2", name: "Two", mmr: 1100, mmr_change: -10 }]],
});
const invoke = promisify(execFile);
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-history-sync-"));
  const path = join(dir, "analytics.db");
  let db;
  let server;
  t.after(async () => {
    try {
      server?.closeAllConnections();
      if (server?.listening) await new Promise(done => server.close(done));
    } finally {
      try { db?.close(); } finally { removeClosedFixture(t, dir); }
    }
  });
  db = new DatabaseSync(path);
  const legacy = createAxisLeagueStore(db);
  let mode = "normal";
  let failInitial = false;
  const seen = [];
  server = createServer((req, res) => {
    const url = new URL(req.url, "http://localhost");
    const page = Number(url.searchParams.get("page"));
    const size = Number(url.searchParams.get("page_size"));
    seen.push({ path: url.pathname, page, size, order: url.searchParams.get("order"),
      authorization: req.headers.authorization ?? null });
    if (failInitial) {
      failInitial = false;
      req.socket.destroy();
      return;
    }
    if (mode === "unavailable" || mode === "partial" && page === 2) {
      res.writeHead(502).end();
      return;
    }
    if (mode === "superseded" && page === 1) {
      db.prepare("UPDATE axis_archive_state SET attempted_at=?").run(Date.now() + 10_000);
    }
    const total = mode === "partial" ? 53 : mode === "superseded" ? 54 : 52;
    const numbers = Array.from({ length: total }, (_, i) => total - i);
    const data = numbers.slice((page - 1) * 50, page * 50).map(item);
    res.setHeader("content-type", "application/json");
    res.end(JSON.stringify({ pagination: { total_items: total, total_pages: Math.ceil(total / 50), current_page: page, per_page: size }, data }));
  });
  await new Promise((done, reject) => { server.once("error", reject); server.listen(0, "127.0.0.1", done); });
  const origin = `http://127.0.0.1:${server.address().port}/archive`;
  const sync = async (flags = [], location = path) => {
    const result = await invoke(rustBackendBinary(), ["sync-axis-archive", "--url", origin, ...flags],
      { env: { ...process.env, PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: location }, timeout: 12000, encoding: "utf8" });
    return JSON.parse(result.stdout);
  };
  return { dir, db, legacy, seen, sync, use: (value) => { mode = value; }, interrupt: () => { failInitial = true; } };
}

test("native archive sync plans, retries, resumes and publishes a complete archive without Node", async (t) => {
  const f = await fixture(t);
  const initial = f.legacy.archiveState();
  f.interrupt();
  const readOnly = await f.sync(["--dry-run"]);
  assert.deepEqual(readOnly, { state: "dry_run", pages: 2, matches: 52, complete: true, nextPage: 2 });
  assert.deepEqual(f.legacy.archiveState(), initial);
  assert.equal(f.legacy.archiveMatchNumbers().length, 0);
  assert.deepEqual(f.seen.map((request) => request.page), [1, 1, 2]);

  const result = await f.sync();
  assert.equal(result.state, "published");
  assert.equal(result.changed, 52);
  assert.equal(result.pages, 2);
  assert.equal(result.complete, true);
  assert.equal(f.legacy.archiveMatchNumbers().length, 52);
  assert.equal(f.legacy.readSeasonHistory(1, "current").available, true);
  assert.equal(f.db.prepare("SELECT COUNT(*) AS n FROM axis_match_predictions").get().n, 52);
  const count = f.seen.length;
  assert.deepEqual(await f.sync(), { state: "skipped" });
  assert.equal(f.seen.length, count);
  assert.ok(f.seen.every((r) => r.path === "/archive" && r.size === 50 && r.order === "desc" && r.authorization === null));
  const missing = join(f.dir, "absent.db");
  await assert.rejects(f.sync([], missing));
  assert.equal(existsSync(missing), false);
  assert.equal(f.seen.length, count);
});

test("a good first page survives later failure as stale, but a lost lease cannot alter SQLite", async (t) => {
  const f = await fixture(t);
  await f.sync();
  const age = () => f.db.prepare("UPDATE axis_archive_state SET attempted_at=?").run(Date.now() - 600_000);
  age();
  f.use("partial");
  const partial = await f.sync();
  assert.equal(partial.state, "partial");
  assert.equal(partial.pages, 1);
  assert.equal(partial.changed, 1);
  assert.equal(f.legacy.archiveState().last_error, 1);
  assert.ok(f.legacy.archiveMatchNumbers().includes(53));
  assert.equal(f.legacy.readMatchHistory(53).stale, true);

  const previous = f.legacy.archiveMatchNumbers();
  const last = f.legacy.archiveState().updated_at;
  age();
  f.use("superseded");
  await assert.rejects(f.sync(), /lease lost/);
  assert.deepEqual(f.legacy.archiveMatchNumbers(), previous);
  assert.equal(f.legacy.archiveState().updated_at, last);
  age();
  f.use("unavailable");
  await assert.rejects(f.sync(), /upstream returned HTTP error/);
  assert.deepEqual(f.legacy.archiveMatchNumbers(), previous);
  assert.equal(f.legacy.archiveState().updated_at, last);
  assert.equal(f.legacy.archiveState().last_error, 1);
});
