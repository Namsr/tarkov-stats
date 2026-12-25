import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { mkdtempSync } from "node:fs";
import { mkdtemp, readFile, readdir, rm, stat } from "node:fs/promises";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";

const execFileAsync = promisify(execFile);

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const previousSqlitePath = process.env.SQLITE_PATH;
const limitDirectory = mkdtempSync(join(tmpdir(), "player-index-limit-"));
const limitDbPath = join(limitDirectory, "players.db");
process.env.SQLITE_PATH = limitDbPath;

const { getPlayerIndexStore } = await import("../lib/db.ts");

function launch(dbPath, url, ...args) {
  return execFileAsync(process.execPath, [
    "--experimental-strip-types", "--experimental-sqlite",
    "scripts/sync-player-index.mjs", "--db", dbPath, "--url", url, ...args,
  ], { cwd: process.cwd(), env: { ...process.env, NODE_NO_WARNINGS: "1" } });
}

test("regular index streams, keeps validators and rejects a truncated replacement", async () => {
  const directory = await mkdtemp(join(tmpdir(), "player-index-sync-"));
  const dbPath = join(directory, "players.db");
  let body = JSON.stringify({ "1": "Alpha", "2": "Beta", "3": "Gamma", "4": "Delta" });
  let etag = '"regular-v1"';
  const lastModified = "Mon, 24 Aug 2026 00:00:00 GMT";
  const requests = [];
  let terminateOnce = false;
  const server = createServer((request, response) => {
    requests.push({
      etag: request.headers["if-none-match"] ?? null,
      lastModified: request.headers["if-modified-since"] ?? null,
    });
    if (request.headers["if-none-match"] === etag) return response.writeHead(304).end();
    if (terminateOnce) {
      terminateOnce = false;
      response.writeHead(200, { etag: '"unaccepted-partial"' });
      response.write('{"999":"Partial",');
      setTimeout(() => response.destroy(), 20);
      return;
    }
    response.setHeader("etag", etag);
    response.setHeader("last-modified", lastModified);
    for (const character of body) response.write(character);
    response.end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${server.address().port}/index.json`;

  try {
    await launch(dbPath, url);
    const db = new DatabaseSync(dbPath);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM player_index").get().n, 4);
    const metadata = Object.fromEntries(db.prepare(
      "SELECT key, value FROM player_index_meta",
    ).all().map(({ key, value }) => [key, value]));
    assert.deepEqual(
      Object.fromEntries(["row_count", "source_rows", "skipped", "last_status", "etag", "last_modified"]
        .map((key) => [key, metadata[key]])),
      {
        row_count: "4",
        source_rows: "4",
        skipped: "0",
        last_status: "updated",
        etag,
        last_modified: lastModified,
      },
    );
    assert.ok(Number(metadata.bytes) > 0);
    assert.ok(Number(metadata.duration_ms) >= 0);
    db.close();

    await launch(dbPath, url);
    assert.deepEqual(requests[1], { etag, lastModified });

    body = JSON.stringify({ "5": "Partial" });
    etag = '"regular-v2"';
    await assert.rejects(launch(dbPath, url, "--force"), /appears truncated/);
    const afterRejected = new DatabaseSync(dbPath);
    assert.equal(afterRejected.prepare("SELECT COUNT(*) AS n FROM player_index").get().n, 4);
    afterRejected.exec("CREATE TABLE players (aid INTEGER PRIMARY KEY); INSERT INTO players VALUES (1)");
    afterRejected.close();

    body = JSON.stringify({ "5": "Replacement", "6": "Next" });
    etag = '"regular-v3"';
    terminateOnce = true;
    await launch(dbPath, url, "--force");
    const replaced = new DatabaseSync(dbPath);
    assert.equal(replaced.prepare("SELECT COUNT(*) AS n FROM player_index_previous").get().n, 4);
    assert.deepEqual(replaced.prepare("SELECT aid, nickname FROM player_index ORDER BY aid").all()
      .map((row) => ({ ...row })), [
      { aid: 1, nickname: "Alpha" },
      { aid: 5, nickname: "Replacement" },
      { aid: 6, nickname: "Next" },
    ]);
    replaced.close();
    assert.equal(requests.length, 5, "one interrupted stream is retried from a fresh staging table");
  } finally {
    await new Promise((resolve) => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* SQLite keeps the adapter open. */ }
  }
});

test("legacy index dry-runs preserve missing paths, SQLite bytes and saved validators", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "legacy-index-dry-run-"));
  let body = JSON.stringify({ 1: "One", 2: "Two", 3: "Three", 4: "Four", 5: "Five" });
  const requests = [];
  let etag = '"fixture-v1"';
  const server = createServer((request, response) => {
    requests.push(request.headers["if-none-match"]);
    if (request.headers["if-none-match"] === etag) return response.writeHead(304).end();
    response.writeHead(200, { etag, "content-type": "application/json" });
    for (const character of body) response.write(character);
    response.end();
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${server.address().port}/index.json`;
  try {
    for (const mode of ["player", "pve", "arena"]) {
      await t.test(mode, async () => {
        const run = (file, ...flags) => execFileAsync(process.execPath, [
          "--experimental-strip-types", "--experimental-sqlite",
          `scripts/sync-${mode}-index.mjs`, "--db", file, "--url", url, ...flags,
        ], { cwd: process.cwd(), env: { ...process.env, NODE_NO_WARNINGS: "1" } });
        const missing = join(directory, mode, "missing.db");
        await run(missing, "--dry-run");
        await assert.rejects(stat(join(directory, mode)), { code: "ENOENT" });

        const file = join(directory, mode + ".db");
        const seed = new DatabaseSync(file);
        try {
          seed.exec("PRAGMA journal_mode=DELETE; CREATE TABLE sentinel(marker TEXT); INSERT INTO sentinel VALUES ('keep')");
        } finally { seed.close(); }
        const original = await readFile(file);
        const originalFiles = (await readdir(directory)).sort();
        await run(file, "--dry-run");
        assert.deepEqual(await readFile(file), original);
        assert.deepEqual((await readdir(directory)).sort(), originalFiles);

        await run(file);
        const snapshot = new DatabaseSync(file, { readOnly: true });
        const table = mode === "player" ? "player_index" : mode + "_player_index";
        let rows;
        try {
          rows = snapshot.prepare(`SELECT aid,nickname FROM ${table} ORDER BY aid`).all();
        } finally { snapshot.close(); }
        const before = await readFile(file);
        const unchanged = await run(file, "--dry-run");
        assert.match(unchanged.stdout, /unchanged/);
        assert.equal(requests.at(-1), etag);
        assert.deepEqual(await readFile(file), before);

        body = '{"9":"Short"}';
        await assert.rejects(run(file, "--dry-run", "--force"), /truncated/);
        assert.deepEqual(await readFile(file), before);
        body = '{"1":"One","2":"Two","3":"Three","4":"Four","5":"Five",}';
        await assert.rejects(run(file, "--force"), /JSON string/);
        const after = new DatabaseSync(file, { readOnly: true });
        try {
          assert.deepEqual(after.prepare(`SELECT aid,nickname FROM ${table} ORDER BY aid`).all(), rows);
          assert.equal(after.prepare(`SELECT value FROM ${table}_meta WHERE key='etag'`).get().value, etag);
        } finally { after.close(); }
        body = JSON.stringify({ 1: "One", 2: "Two", 3: "Three", 4: "Four", 5: "Five" });
      });
    }
  } finally {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    try { await rm(directory, { recursive: true, force: true }); } catch { /* Windows SQLite fixture cleanup policy */ }
  }
});

test("index search stops at the limit once the exact matches fill the page", async () => {
  const index = await getPlayerIndexStore("regular");
  assert.ok(index, "the sqlite index store is unavailable");
  const db = new DatabaseSync(limitDbPath);
  try {
    // A full page of identical nicknames, plus one prefix match behind them.
    const insert = db.prepare(
      "INSERT INTO player_index (aid, nickname, nickname_lower, synced_at) VALUES (?, ?, ?, ?)"
    );
    for (let aid = 1; aid <= 12; aid += 1) insert.run(aid, "Dup", "dup", 1_800_000_000_000);
    insert.run(99, "Duplex", "duplex", 1_800_000_000_000);

    const rows = await index.search("Dup", 12);
    assert.equal(rows.length, 12);
    assert.ok(rows.every((row) => row.name === "Dup"));
  } finally {
    db.close();
    if (previousSqlitePath === undefined) delete process.env.SQLITE_PATH;
    else process.env.SQLITE_PATH = previousSqlitePath;
    // limitDirectory is left behind: lib/db.ts caches its handle for the life of
    // the process, and Windows refuses to delete an open database file.
  }
});

test("Rust Regular sync streams a disk-spooled index and matches Node while preserving the previous directory", async t => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { gzipSync } = await import("node:zlib");
  const { existsSync, readdirSync } = await import("node:fs");
  const directory = await mkdtemp(join(tmpdir(), "rust-regular-index-"));
  const file = join(directory, "native.db"), old = join(directory, "reference.db");
  let raw = JSON.stringify(Object.fromEntries(Array.from({ length: 60_000 }, (_, i) => [i+1, "Nickname_" + (i+1)])));
  let etag = '"fixture-v1"', encoding = "gzip", terminate = false;
  const lastModified = "Mon, 24 Aug 2026 00:00:00 GMT";
  const requests = [];
  const server = createServer((request, response) => {
    requests.push(request.headers);
    if (request.headers["if-none-match"] === etag) { response.writeHead(304); response.end(); return; }
    response.writeHead(200, {
      etag, "last-modified": lastModified, "content-type": "application/json",
      ...(encoding === "gzip" ? { "content-encoding": "gzip" } : {}),
    });
    if (terminate) {
      response.write('{"1":"Partial",');
      setTimeout(() => response.destroy(), 10);
      return;
    }
    const body = encoding === "gzip" ? gzipSync(raw) : Buffer.from(raw);
    for (let offset = 0; offset < body.length; offset += 64 * 1024) response.write(body.subarray(offset, offset + 64 * 1024));
    response.end();
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(async () => { server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); try { await rm(directory, { recursive: true, force: true }); } catch { /* Windows */ } });
  const url = "http://127.0.0.1:" + server.address().port + "/profile/index.json";
  async function run(...flags) {
    const child = await execFileAsync(rustBackendBinary(), ["sync-nickname-index", "regular", ...flags], { env: {
      ...process.env, SQLITE_PATH: file, PLAYER_INDEX_URL: url, SQLITE_TMPDIR: directory,
    }, timeout: 15000 });
    assert.ok(!readdirSync(directory).some(p => p.endsWith(".part")));
    return JSON.parse(child.stdout);
  }
  const count = (db, table) => db.prepare("SELECT count(*) n FROM " + table).get().n;
  const metadata = (db, key) => db.prepare("SELECT value FROM player_index_meta WHERE key=?").get(key)?.value;
  const fields = ["row_count", "source_rows", "skipped", "etag", "last_modified", "last_status", "bytes"];
  const dry = await run("--dry-run");
  assert.equal(dry.inserted, 60_000);
  assert.equal(dry.bytes, Buffer.byteLength(raw));
  assert.equal(dry.lastPollAt, null);
  assert.equal(dry.publishedAt, null);
  assert.equal(existsSync(file), false);
  await launch(old, url, "--force");
  const ts = new DatabaseSync(old, { readOnly: true });
  const first = await run("--force");
  assert.equal(first.inserted, 60_000);
  const db = new DatabaseSync(file);
  t.after(() => { db.close(); ts.close(); });
  const saved = db.prepare("SELECT aid,nickname,nickname_lower FROM player_index ORDER BY aid").all();
  assert.deepEqual(saved, ts.prepare("SELECT aid,nickname,nickname_lower FROM player_index ORDER BY aid").all());
  assert.deepEqual(fields.map(key => metadata(db,key)), fields.map(key => metadata(ts,key)));
  assert.equal(first.mode, "regular");
  assert.equal(first.cycleId, null);
  assert.ok(first.publishedAt > 0);
  assert.equal(first.publishedAt, Number(metadata(db, "synced_at")));
  assert.equal(first.lastPollAt, Number(metadata(db, "last_poll_at")));
  const dryPoll = await run("--dry-run");
  assert.equal(dryPoll.unchanged, true);
  assert.equal(dryPoll.lastPollAt, null);
  assert.equal(dryPoll.publishedAt, null);
  assert.equal(Number(metadata(db, "last_poll_at")), first.lastPollAt);
  const poll = await run();
  assert.equal(poll.unchanged, true);
  assert.equal(poll.publishedAt, null);
  assert.equal(poll.lastPollAt, Number(metadata(db, "last_poll_at")));
  assert.equal(Number(metadata(db, "synced_at")), first.publishedAt);
  assert.equal(requests.at(-1)["if-none-match"], etag);
  assert.equal(requests.at(-1)["if-modified-since"], lastModified);

  const priorEtag = etag;
  etag = '"fixture-v2"'; encoding = "identity"; terminate = true;
  await assert.rejects(run("--force"));
  terminate = false;
  raw = JSON.stringify({ "1": "Tiny" });
  await assert.rejects(run("--force"), /truncated/);
  raw = JSON.stringify({ "1": "bad".repeat(9000) });
  await assert.rejects(run("--force"), /string exceeds 16 KiB/);
  assert.equal(count(db, "player_index"), 60_000);
  assert.equal(metadata(db, "etag"), priorEtag);
  assert.ok(!readdirSync(directory).some(p => p.endsWith(".part")));

  db.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY); INSERT INTO players VALUES(60000)");
  raw = JSON.stringify(Object.fromEntries(Array.from({ length: 30_000 }, (_, i) => [i+1, "New_" + (i+1)])));
  await run("--force");
  assert.equal(count(db, "player_index_previous"), 60_000);
  assert.equal(count(db, "player_index"), 30_001);
  assert.equal(db.prepare("SELECT nickname FROM player_index WHERE aid=60000").get().nickname, "Nickname_60000");
  assert.deepEqual(db.prepare("SELECT name FROM sqlite_schema WHERE name IN ('idx_player_index_nickname_lower','idx_player_index_previous_nickname_lower') ORDER BY name").all().map(row => row.name),
    ["idx_player_index_nickname_lower", "idx_player_index_previous_nickname_lower"]);
  assert.equal(db.prepare("SELECT COUNT(*) n FROM sqlite_schema WHERE name LIKE '%pve_player_index%'").get().n, 0);
});
