import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { mkdtempSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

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
  assert.equal((await run()).unchanged, true);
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

test("Rust Regular retries only transient pre-write failures within one invocation", { timeout: 20000 }, async (t) => {
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { readdirSync } = await import("node:fs");
  const directory = await mkdtemp(join(tmpdir(), "rust-regular-retry-"));
  const file = join(directory, "players.db");
  let scenario = "seed";
  let calls = [];
  const names = (name) => JSON.stringify({ 1: name, 2: "Second", 3: "Third", 4: "Fourth" });
  const server = createServer((request, response) => {
    calls.push(request.headers["if-none-match"] ?? null);
    if (scenario === "retry-503-then-304" && calls.length === 2) {
      response.writeHead(304).end();
    } else if (scenario === "retry-503-then-304" || scenario === "always-503" ||
               scenario === "retry-after") {
      response.writeHead(503, scenario === "retry-after" ? { "retry-after": "120" } : {}).end();
    } else if (scenario === "404" || scenario === "429") {
      response.writeHead(Number(scenario)).end();
    } else if (scenario === "partial-then-good" && calls.length === 1) {
      response.writeHead(200, { etag: '"discarded"', "content-length": 200 });
      response.write('{"1":"Cut');
      setTimeout(() => response.destroy(), 8);
    } else if (scenario === "malformed") {
      response.writeHead(200, { etag: '"malformed"' }).end('{"1":');
    } else if (scenario === "too-few") {
      response.writeHead(200, { etag: '"truncate"' }).end('{"1":"Tiny"}');
    } else {
      const first = scenario === "seed";
      response.writeHead(200, { etag: first ? '"old"' : '"new"' }).end(names(first ? "OldName" : "NewName"));
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(async () => {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    removeClosedFixture(t, directory);
  });
  const url = "http://127.0.0.1:" + server.address().port + "/profile/index.json";
  const run = async (label, ...args) => {
    scenario = label;
    calls = [];
    const { stdout } = await execFileAsync(rustBackendBinary(), ["sync-nickname-index", "regular", ...args], {
      env: { ...process.env, SQLITE_PATH: file, PLAYER_INDEX_URL: url, SQLITE_TMPDIR: directory },
      timeout: 6000,
    });
    return JSON.parse(stdout);
  };
  await run("seed");
  const db = new DatabaseSync(file);
  const witness = () => ({
    row: db.prepare("SELECT nickname FROM player_index WHERE aid=1").get().nickname,
    etag: db.prepare("SELECT value FROM player_index_meta WHERE key='etag'").get().value,
    commits: db.prepare("SELECT status FROM test_publication_commit ORDER BY rowid").all().map(row => row.status),
  });
  try {
    db.exec(`CREATE TABLE test_publication_commit(status TEXT);
       CREATE TRIGGER test_publication_commit AFTER UPDATE ON player_index_meta WHEN NEW.key='last_status'
       BEGIN INSERT INTO test_publication_commit VALUES(NEW.value); END;`);
    assert.equal((await run("retry-503-then-304")).unchanged, true);
    assert.deepEqual(calls, ['"old"', '"old"']);
    assert.deepEqual(witness(), { row: "OldName", etag: '"old"', commits: ["unchanged"] });
    assert.equal((await run("partial-then-good", "--force")).inserted, 4);
    assert.deepEqual(calls, [null, null]);
    assert.deepEqual(witness(), { row: "NewName", etag: '"new"', commits: ["unchanged", "updated"] });
    assert.equal(db.prepare("SELECT nickname FROM player_index_previous WHERE aid=1").get().nickname, "OldName");
    for (const [label, expectedCalls] of [["always-503", 3], ["retry-after", 1], ["404", 1], ["429", 1], ["malformed", 1], ["too-few", 1]]) {
      await assert.rejects(run(label, "--force"));
      assert.deepEqual(calls, Array(expectedCalls).fill(null), label);
      assert.deepEqual(witness(), { row: "NewName", etag: '"new"', commits: ["unchanged", "updated"] });
      assert.ok(!readdirSync(directory).some(name => name.endsWith(".part")));
    }
  } finally { db.close(); }
});
