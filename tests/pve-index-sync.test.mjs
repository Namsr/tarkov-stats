import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const execFileAsync = promisify(execFile);

function launch(dbPath, url, ...args) {
  return execFileAsync(process.execPath, [
    "--experimental-strip-types",
    "--experimental-sqlite",
    "scripts/sync-pve-index.mjs",
    "--db",
    dbPath,
    "--url",
    url,
    ...args,
  ], {
    cwd: process.cwd(),
    env: { ...process.env, NODE_NO_WARNINGS: "1" },
  });
}

// The deadline is only a backstop: the script is expected to give up on its own
// well before it, so a hang is reported as a failed assertion instead of a
// killed process with an empty stderr. 60s against the script's own 30s bound
// leaves enough slack that a loaded or 2-core runner still asserts cleanly
// instead of reporting a confusing `killed: true`.
function launchStalled(dbPath, url, deadlineMs = 60_000) {
  return execFileAsync(process.execPath, [
    "--experimental-strip-types",
    "--experimental-sqlite",
    "scripts/sync-pve-index.mjs",
    "--db",
    dbPath,
    "--url",
    url,
  ], {
    cwd: process.cwd(),
    env: { ...process.env, NODE_NO_WARNINGS: "1" },
    timeout: deadlineMs,
  });
}

test("a stalled PvE index download aborts instead of holding the data-sync lock", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-index-timeout-"));
  // ops/systemd runs the sync under /run/tarkovstats-data-sync.lock and
  // ops/deploy.sh probes that same lock with -n, so an unbounded download
  // defers every deploy. The upstream stalls in two distinguishable ways and
  // both have to end: an accepted connection that never answers, and a body
  // that keeps trickling. The fetch signal bounds both, because undici attaches
  // it to the response body stream as well as to the connection, so this test
  // covers the signal and not the script's in-loop check, which is only
  // defence-in-depth.
  const server = createServer((request, response) => {
    if (request.url?.startsWith("/trickle")) {
      response.writeHead(200, { "content-type": "application/json" });
      const trickle = setInterval(() => response.write(" "), 200);
      response.on("close", () => clearInterval(trickle));
      return;
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const abortedItself = (error) => {
    assert.equal(error.killed, false, "the sync must abort on its own, not be killed by the harness");
    assert.equal(error.code, 1, "the sync must exit non-zero");
    assert.match(error.stderr, /aborted|TimeoutError|timed out/i);
    return true;
  };

  try {
    await Promise.all([
      assert.rejects(launchStalled(join(directory, "silent.db"), `http://127.0.0.1:${port}/silent`), abortedItself),
      assert.rejects(launchStalled(join(directory, "trickle.db"), `http://127.0.0.1:${port}/trickle`), abortedItself),
    ]);
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* the aborted sync can still hold the database open. */ }
  }
});

test("PvE index validates a streamed payload and swaps it atomically", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-index-sync-"));
  const dbPath = join(directory, "players.db");
  let payload = JSON.stringify({
    "42": "Valid_Player",
    "43": "Second",
    "0": "Zero",
    "-2": "Negative",
    nope: "BadAid",
    "44": "bad nickname!",
    "45": "",
    "46": "Third",
    "47": "Fourth",
  });
  let etag = '"pve-v1"';
  let lastModified = "Sun, 23 Aug 2026 12:00:00 GMT";
  const requests = [];
  const server = createServer(async (request, response) => {
    requests.push({
      etag: request.headers["if-none-match"] ?? null,
      lastModified: request.headers["if-modified-since"] ?? null,
    });
    if (request.headers["if-none-match"] === etag) {
      response.writeHead(304);
      response.end();
      return;
    }
    response.setHeader("content-type", "application/json");
    response.setHeader("etag", etag);
    response.setHeader("last-modified", lastModified);
    for (const character of payload) response.write(character);
    response.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const url = `http://127.0.0.1:${port}/pve/index.json`;

  try {
    const first = await launch(dbPath, url);
    assert.match(first.stdout, /"inserted":4/);
    const db = new DatabaseSync(dbPath);
    assert.deepEqual(db.prepare(
      "SELECT mode, aid, nickname, nickname_lower FROM pve_player_index ORDER BY aid"
    ).all().map((row) => ({ ...row })), [
      { mode: "pve", aid: 42, nickname: "Valid_Player", nickname_lower: "valid_player" },
      { mode: "pve", aid: 43, nickname: "Second", nickname_lower: "second" },
      { mode: "pve", aid: 46, nickname: "Third", nickname_lower: "third" },
      { mode: "pve", aid: 47, nickname: "Fourth", nickname_lower: "fourth" },
    ]);
    assert.equal(db.prepare(
      "SELECT value FROM pve_player_index_meta WHERE key = 'etag'"
    ).get().value, etag);
    assert.equal(db.prepare(
      "SELECT value FROM pve_player_index_meta WHERE key = 'last_modified'"
    ).get().value, lastModified);
    assert.equal(db.prepare(
      "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'player_index'"
    ).get(), undefined);
    const metadata = Object.fromEntries(db.prepare(
      "SELECT key, value FROM pve_player_index_meta"
    ).all().map(({ key, value }) => [key, value]));
    assert.deepEqual(
      Object.fromEntries(["row_count", "source_rows", "skipped", "last_status"]
        .map((key) => [key, metadata[key]])),
      { row_count: "4", source_rows: "9", skipped: "5", last_status: "updated" },
    );
    assert.ok(Number(metadata.bytes) > 0);
    assert.ok(Number(metadata.duration_ms) >= 0);
    db.close();

    await launch(dbPath, url);
    assert.deepEqual(requests, [
      { etag: null, lastModified: null },
      { etag, lastModified },
    ]);

    payload = JSON.stringify({ "48": "Partial" });
    etag = '"pve-v2"';
    lastModified = "Sun, 23 Aug 2026 12:15:00 GMT";
    await assert.rejects(launch(dbPath, url, "--force"), /appears truncated/);
    const afterRejected = new DatabaseSync(dbPath);
    assert.equal(afterRejected.prepare("SELECT COUNT(*) AS n FROM pve_player_index").get().n, 4);
    afterRejected.exec("CREATE TABLE mode_players (mode TEXT, aid INTEGER); INSERT INTO mode_players VALUES ('pve', 43)");
    afterRejected.close();

    payload = JSON.stringify({ "42": "Changed", "46": "New" });
    etag = '"pve-v3"';
    await launch(dbPath, url, "--force");
    const after = new DatabaseSync(dbPath);
    assert.equal(after.prepare("SELECT COUNT(*) AS n FROM pve_player_index_previous").get().n, 4);
    assert.deepEqual(after.prepare(
      "SELECT aid, nickname FROM pve_player_index ORDER BY aid"
    ).all().map((row) => ({ ...row })), [
      { aid: 42, nickname: "Changed" },
      { aid: 43, nickname: "Second" },
      { aid: 46, nickname: "New" },
    ]);
    after.close();
  } finally {
    await new Promise((resolve) => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* SQLite keeps the adapter open. */ }
  }
});

test("malformed PvE index leaves the last committed table untouched", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-index-rollback-"));
  const dbPath = join(directory, "players.db");
  let body = '{"42":"Stable"}';
  const server = createServer((_request, response) => {
    response.setHeader("content-type", "application/json");
    response.end(body);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const url = `http://127.0.0.1:${port}/pve/index.json`;

  try {
    await launch(dbPath, url);
    body = '{"42":"Replacement",';
    await assert.rejects(launch(dbPath, url, "--force"), /truncated or invalid index JSON/);
    const db = new DatabaseSync(dbPath);
    assert.deepEqual(db.prepare("SELECT aid, nickname FROM pve_player_index").all()
      .map((row) => ({ ...row })), [{ aid: 42, nickname: "Stable" }]);
    db.close();
  } finally {
    await new Promise((resolve) => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* SQLite keeps the adapter open. */ }
  }
});

test("Rust PvE/Arena sync matches Node output and rolls back malformed or truncated rotations", async t => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { gzipSync } = await import("node:zlib");
  const { existsSync } = await import("node:fs");
  const directory = await mkdtemp(join(tmpdir(), "rust-nickname-sync-"));
  const file = join(directory, "native.db");
  const old = join(directory, "reference.db");
  let body = '{"42":"Raven","43":"First","42":"Raven_2","46":"Other","47":"Fourth","-5":"Bad","last":"Invalid"}';
  let etag = '"fixture-v1"', encoding = "identity";
  const updated = "Sun, 23 Aug 2026 12:00:00 GMT";
  const requests = [];
  const server = createServer((request, response) => {
    requests.push(request.headers);
    if (request.headers["if-none-match"] === etag) {
      response.writeHead(304); response.end(); return;
    }
    response.writeHead(200, {
      "content-type": "application/json", "etag": etag, "last-modified": updated,
      ...(encoding === "gzip" ? { "content-encoding": "gzip" } : {}),
    });
    response.end(encoding === "gzip" ? gzipSync(body) : body);
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(async () => { server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); removeClosedFixture(t, directory); });
  const url = "http://127.0.0.1:" + server.address().port + "/index.json";
  async function run(mode, ...flags) {
    const { stdout } = await execFileAsync(rustBackendBinary(), ["sync-nickname-index", mode, ...flags], { env: {
      ...process.env, SQLITE_PATH: file, PVE_PLAYER_INDEX_URL: url, ARENA_PLAYER_INDEX_URL: url,
    }, timeout: 5000 });
    return JSON.parse(stdout);
  }
  async function compareReference(mode, ...flags) {
    const result = await execFileAsync(process.execPath, ["--experimental-strip-types", "--experimental-sqlite",
      "scripts/sync-" + mode + "-index.mjs", "--db", old, "--url", url, ...flags], {
      env: { ...process.env, NODE_NO_WARNINGS: "1" }, timeout: 5000,
    });
    return JSON.parse(result.stdout);
  }
  function rows(path, table) {
    const db = new DatabaseSync(path, { readOnly: true });
    try { return db.prepare("SELECT mode,aid,nickname,nickname_lower FROM " + table + " ORDER BY aid").all(); }
    finally { db.close(); }
  }
  for (const mode of ["pve", "arena"]) {
    const dry = await run(mode, "--dry-run");
    assert.equal(dry.dryRun, true); assert.equal(dry.inserted, 5);
    assert.deepEqual([dry.mode,dry.cycleId,dry.lastPollAt,dry.publishedAt], [mode,null,null,null]);
    assert.equal(existsSync(file), false);
  }
  for (const mode of ["pve", "arena"]) {
    const expected = await compareReference(mode, "--force");
    const result = await run(mode, "--force");
    for (const key of ["inserted", "skipped", "sourceRows", "bytes", "url"]) assert.equal(result[key], expected[key], mode + ":" + key);
    assert.deepEqual(rows(file, mode + "_player_index"), rows(old, mode + "_player_index"));
    const verify = new DatabaseSync(file, { readOnly: true });
    try {
      const metadata = key => Number(verify.prepare("SELECT value FROM "+mode+"_player_index_meta WHERE key=?").get(key).value);
      assert.equal(result.mode, mode);
      assert.equal(result.publishedAt, metadata("synced_at"));
      assert.equal(result.lastPollAt, metadata("last_poll_at"));
      const dryPoll = await run(mode, "--dry-run");
      assert.deepEqual([dryPoll.unchanged,dryPoll.lastPollAt,dryPoll.publishedAt], [true,null,null]);
      assert.equal(metadata("last_poll_at"), result.lastPollAt);
      const poll = await run(mode);
      assert.equal(poll.unchanged, true);
      assert.equal(poll.publishedAt, null);
      assert.equal(poll.lastPollAt, metadata("last_poll_at"));
      assert.equal(result.publishedAt, metadata("synced_at"));
    } finally { verify.close(); }
    assert.equal(requests.at(-1)["if-none-match"], etag);
    assert.equal(requests.at(-1)["if-modified-since"], updated);
  }

  const db = new DatabaseSync(file);
  t.after(() => db.close());
  db.exec("CREATE TABLE mode_players(mode TEXT,aid INTEGER); INSERT INTO mode_players VALUES('pve',43),('arena',47)");
  const pveBefore = rows(file, "pve_player_index");
  const arenaBefore = rows(file, "arena_player_index");
  for (const [invalid, error] of [['{"42":"Replacement",', /EOF/], ['{"42":"Tiny"}', /appears truncated/], ['{"42":123}', /expected a string/]]) {
    body = invalid;
    await assert.rejects(run("pve", "--force"), error);
    assert.deepEqual(rows(file, "pve_player_index"), pveBefore);
    assert.equal(db.prepare("SELECT value FROM pve_player_index_meta WHERE key='etag'").get().value, etag);
    assert.equal(db.prepare("SELECT count(*) n FROM sqlite_schema WHERE name='pve_player_index_next'").get().n, 0);
  }
  etag = '"fixture-v2"'; encoding = "gzip"; body = '{"42":"Changed","46":"New"}';
  await run("pve", "--force");
  assert.deepEqual(rows(file, "pve_player_index_previous"), pveBefore);
  assert.deepEqual(rows(file, "arena_player_index"), arenaBefore);
  assert.deepEqual(rows(file, "pve_player_index").map(r => r.aid), [42,43,46]);
  assert.equal(db.prepare("SELECT value FROM pve_player_index_meta WHERE key='row_count'").get().value, "3");
  assert.deepEqual(db.prepare("SELECT name FROM sqlite_schema WHERE type='index' AND name LIKE 'idx_pve_player_index%' ORDER BY name").all().map(row => row.name),
    ["idx_pve_player_index_nickname_lower", "idx_pve_player_index_previous_nickname_lower"]);
});
