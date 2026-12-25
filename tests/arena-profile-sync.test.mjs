import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { parseArenaProfileStats } from "../lib/tarkov-api.ts";
import { ARENA_PARSER_VERSION, initializeArenaSchema, upsertArenaSqlite } from "../lib/arena/storage.ts";
const execFileAsync = promisify(execFile);
const secret = "test-secret-that-is-at-least-32-characters";

function launch(dbPath, baseUrl, feedUrl, maxCompleted = null, concurrency = 1, environment = {}, options = {}) {
  return execFileAsync(process.execPath, [
    "--experimental-strip-types", "--experimental-sqlite", "scripts/sync-arena-profiles.mjs",
  ], {
    cwd: process.cwd(),
    ...options,
    env: {
      ...process.env,
      NODE_NO_WARNINGS: "1",
      SQLITE_PATH: dbPath,
      PROFILE_REFRESH_SECRET: secret,
      ARENA_PROFILE_UPDATED_URL: feedUrl,
      ARENA_PLAYER_INDEX_URL: new URL("/arena/index.json", feedUrl).href,
      ARENA_PROFILE_SYNC_BASE_URL: baseUrl,
      ARENA_PROFILE_SYNC_RPS: "20",
      ARENA_PROFILE_SYNC_CONCURRENCY: String(concurrency),
      ARENA_PROFILE_SYNC_MAX_RETRIES: "0",
      ARENA_PROFILE_SYNC_MAX_COMPLETED: maxCompleted == null ? "" : String(maxCompleted),
      ...environment,
    },
  });
}

function summaryFrom(stdout) {
  const line = stdout.split("\n").find((entry) => entry.includes(" SUMMARY "));
  assert.ok(line, "collector emits its summary");
  return JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
}

function migrationSummaryFrom(stdout) {
  const line = stdout.split("\n").find((entry) => entry.includes(" MIGRATION_SUMMARY "));
  assert.ok(line, "collector emits its migration summary");
  return JSON.parse(line.slice(line.indexOf(" MIGRATION_SUMMARY ") + " MIGRATION_SUMMARY ".length));
}

test("Arena profile sync queues index gaps and updated-feed accounts without a total cap", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-"));
  const dbPath = join(directory, "players.db");
  const initial = Date.now() - 60_000;
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL,
      arena_mode TEXT NOT NULL,
      upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL,
      PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
  `);
  players.prepare(`
    INSERT INTO mode_players (mode, aid, profile_updated_at, fetched_at, stats_json, achievements)
    VALUES ('arena', 2, ?, ?, '{}', '')
  `).run(initial, Date.now());
  for (const mode of ["overall", "teamFight", "lastHero", "checkpoint", "blastGang", "shootOutDuo"]) {
    players.prepare(`INSERT INTO arena_mode_stats
      (aid, arena_mode, upstream_version, parser_version) VALUES (2, ?, ?, ?)`)
      .run(mode, initial, ARENA_PARSER_VERSION);
  }
  const insertIndex = players.prepare(`
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
    VALUES ('arena', ?, ?, ?, ?)
  `);
  for (const [aid, nickname] of [[1, "One"], [2, "Two"], [3, "Three"], [4, "Four"]]) {
    insertIndex.run(aid, nickname, nickname.toLowerCase(), Date.now());
  }

  let feed = { 2: initial + 100, 3: initial + 200, 5: initial + 300, 99: initial - 25 * 3_600_000 };
  const calls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify(feed));
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    calls.push(body.aid);
    if (body.aid === 7) return response.writeHead(400).end("permanent failure");
    if (body.aid === 8) return response.writeHead(503).end("retry exhausted");
    if (body.aid === 3) {
      response.writeHead(404, { "content-type": "application/json" });
      response.end(JSON.stringify({ state: "not_found" }));
      return;
    }
    players.prepare(`
      INSERT INTO mode_players (mode, aid, profile_updated_at, fetched_at, stats_json, achievements)
      VALUES ('arena', ?, ?, ?, '{}', '')
      ON CONFLICT(mode, aid) DO UPDATE SET profile_updated_at = excluded.profile_updated_at,
        fetched_at = excluded.fetched_at
    `).run(body.aid, body.expectedUpdatedAt, Date.now());
    for (const mode of ["overall", "teamFight", "lastHero", "checkpoint", "blastGang", "shootOutDuo"]) {
      players.prepare(`INSERT INTO arena_mode_stats
        (aid, arena_mode, upstream_version, parser_version) VALUES (?, ?, ?, ?)
        ON CONFLICT(aid, arena_mode) DO UPDATE SET upstream_version = excluded.upstream_version,
          parser_version = excluded.parser_version
      `).run(body.aid, mode, body.expectedUpdatedAt, body.schemaVersion);
    }
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const feedUrl = `${baseUrl}/arena/updated.json`;

  try {
    const firstRun = await launch(dbPath, baseUrl, feedUrl);
    const firstSummary = summaryFrom(firstRun.stdout);
    assert.equal(firstSummary.indexCurrent, 3, "only all six current-parser rows count as covered");
    assert.equal(firstSummary.indexMissing, 1, "not-found indexed accounts remain outside coverage");
    assert.deepEqual(calls.sort((a, b) => a - b), [1, 2, 3, 4, 5]);
    assert.deepEqual(players.prepare(
      "SELECT aid, status FROM arena_profile_sync_queue ORDER BY aid"
    ).all().map((row) => ({ aid: Number(row.aid), status: row.status })), [
      { aid: 1, status: "completed" },
      { aid: 2, status: "completed" },
      { aid: 3, status: "not_found" },
      { aid: 4, status: "completed" },
      { aid: 5, status: "completed" },
    ]);

    const callsAfterFirstRun = calls.length;
    players.prepare("UPDATE arena_mode_stats SET parser_version = 0 WHERE aid = 2").run();
    feed = { ...feed, 6: initial + 400 };
    const secondRun = await launch(dbPath, baseUrl, feedUrl);
    const secondSummary = summaryFrom(secondRun.stdout);
    assert.deepEqual(calls.slice(callsAfterFirstRun), [6, 2]);
    assert.equal(secondSummary.deferredOldParser, 1);
    assert.equal(players.prepare(
      "SELECT status FROM arena_profile_sync_queue WHERE aid = 3"
    ).get().status, "not_found");

    feed = { ...feed, 7: initial + 500 };
    await launch(dbPath, baseUrl, feedUrl, null, 1, { ARENA_PROFILE_SYNC_MAX_RETRIES: "3" });
    const permanent = players.prepare("SELECT status, attempts, http_status FROM arena_profile_sync_queue WHERE aid=7").get();
    assert.deepEqual({ ...permanent }, { status: "error", attempts: 1, http_status: 400 });
    assert.equal(calls.filter(aid => aid === 7).length, 1);

    feed = { ...feed, 8: initial + 600 };
    await launch(dbPath, baseUrl, feedUrl, null, 1, { ARENA_PROFILE_SYNC_MAX_RETRIES: "1" });
    const exhausted = players.prepare("SELECT status, attempts, http_status FROM arena_profile_sync_queue WHERE aid=8").get();
    assert.deepEqual({ ...exhausted }, { status: "error", attempts: 2, http_status: 503 });
    assert.equal(calls.filter(aid => aid === 8).length, 2);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena profile sync refreshes a stale index before reading updated.json", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-daily-index-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL, arena_mode TEXT NOT NULL, upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL, PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
      VALUES ('arena', 1, 'OldName', 'oldname', 1);
  `);
  let indexRequests = 0;
  let updatedRequests = 0;
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/index.json")) {
      indexRequests += 1;
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify({ 1: "CurrentName", 2: "NewName" }));
      return;
    }
    if (request.url?.startsWith("/arena/updated.json")) {
      updatedRequests += 1;
      response.setHeader("content-type", "application/json");
      response.end("{}");
      return;
    }
    if (request.url === "/api/operator/profile-refresh/sync") {
      response.writeHead(404, { "content-type": "application/json" });
      response.end(JSON.stringify({ state: "not_found" }));
      return;
    }
    response.writeHead(404).end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  try {
    const run = await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`);
    const summary = summaryFrom(run.stdout);
    assert.equal(summary.index.checked, true);
    assert.equal(indexRequests, 1);
    assert.equal(updatedRequests, 1);
    assert.deepEqual(players.prepare("SELECT aid, nickname FROM arena_player_index ORDER BY aid").all()
      .map((row) => ({ ...row })), [
      { aid: 1, nickname: "CurrentName" },
      { aid: 2, nickname: "NewName" },
    ]);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena profile sync aborts a stalled index on the request timeout, not the run budget", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-index-stall-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL, arena_mode TEXT NOT NULL, upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL, PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
      VALUES ('arena', 1, 'OldName', 'oldname', 1);
  `);
  let indexRequests = 0;
  const server = createServer((request, response) => {
    if (request.url?.startsWith("/arena/index.json")) {
      indexRequests += 1;
      // Headers, then a body that stops mid-object: the collector waits in
      // reader.read() instead of parsing.
      response.writeHead(200, { "content-type": "application/json" });
      response.write('{"1":"');
      return;
    }
    if (request.url?.startsWith("/arena/updated.json")) {
      response.setHeader("content-type", "application/json");
      response.end("{}");
      return;
    }
    if (request.url === "/api/operator/profile-refresh/sync") {
      response.writeHead(404, { "content-type": "application/json" });
      response.end(JSON.stringify({ state: "not_found" }));
      return;
    }
    response.writeHead(404).end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  try {
    const startedAt = Date.now();
    const run = await launch(
      dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 1,
      {
        // The smallest bound envInteger accepts, against the largest run
        // budget: an operator lowering the request timeout has to contain a
        // stalled upstream, whatever the run budget is.
        ARENA_PROFILE_SYNC_TIMEOUT_MS: "1000",
        ARENA_PROFILE_SYNC_MAX_RUN_MS: String(12 * 60 * 60_000),
      },
      // The collector traps SIGTERM, so the harness deadline has to be fatal.
      { timeout: 20_000, killSignal: "SIGKILL" },
    ).then((result) => result, (error) => error);
    assert.equal(run.killed ?? false, false,
      "the collector must abort the stalled index on the request timeout, not wait out its run budget");
    assert.ok(Date.now() - startedAt < 10_000,
      "the abort must land near the 1s request bound, not near the harness deadline");
    assert.equal(indexRequests, 1);
    assert.match(run.stdout, /INDEX_FAILED/);
    const summary = summaryFrom(run.stdout);
    assert.match(summary.index.error, /abort|timed out/i);
    assert.equal(summary.attempted, 1, "the run keeps going after the index abort");
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena profile sync caps successful completions, not errors, and resumes", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-cap-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL,
      arena_mode TEXT NOT NULL,
      upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL,
      PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
  `);
  const insertIndex = players.prepare(`
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
    VALUES ('arena', ?, ?, ?, ?)
  `);
  for (const aid of [1, 2, 3, 4]) {
    const nickname = `Player${aid}`;
    insertIndex.run(aid, nickname, nickname.toLowerCase(), Date.now());
  }

  let failingAid = 1;
  const calls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      response.setHeader("content-type", "application/json");
      response.end("{}");
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    calls.push(body.aid);
    if (body.aid === failingAid) {
      response.writeHead(500).end("temporary failure");
      return;
    }
    players.prepare(`
      INSERT INTO mode_players (mode, aid, profile_updated_at, fetched_at, stats_json, achievements)
      VALUES ('arena', ?, ?, ?, '{}', '')
      ON CONFLICT(mode, aid) DO UPDATE SET profile_updated_at = excluded.profile_updated_at,
        fetched_at = excluded.fetched_at
    `).run(body.aid, body.expectedUpdatedAt, Date.now());
    for (const mode of ["overall", "teamFight", "lastHero", "checkpoint", "blastGang", "shootOutDuo"]) {
      players.prepare(`INSERT INTO arena_mode_stats
        (aid, arena_mode, upstream_version, parser_version) VALUES (?, ?, ?, ?)`)
        .run(body.aid, mode, body.expectedUpdatedAt, body.schemaVersion);
    }
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const feedUrl = `${baseUrl}/arena/updated.json`;

  try {
    const cappedRun = await launch(dbPath, baseUrl, feedUrl, 2);
    const cappedSummary = summaryFrom(cappedRun.stdout);
    assert.equal(cappedSummary.attempted, 3);
    assert.equal(cappedSummary.completed, 2);
    assert.equal(cappedSummary.errors, 1, "the failed profile does not consume the completion cap");
    assert.equal(cappedSummary.stopReason, "max_completed");
    assert.deepEqual(calls, [1, 2, 3]);
    assert.deepEqual(players.prepare(
      "SELECT aid, status FROM arena_profile_sync_queue ORDER BY aid"
    ).all().map((row) => ({ aid: Number(row.aid), status: row.status })), [
      { aid: 1, status: "error" },
      { aid: 2, status: "completed" },
      { aid: 3, status: "completed" },
      { aid: 4, status: "pending" },
    ]);

    failingAid = null;
    const resumedRun = await launch(dbPath, baseUrl, feedUrl, 2);
    const resumedSummary = summaryFrom(resumedRun.stdout);
    assert.equal(resumedSummary.completed, 2);
    assert.equal(resumedSummary.stopReason, "max_completed");
    assert.deepEqual(calls.slice(3), [4, 1]);
    assert.deepEqual(players.prepare(
      "SELECT aid, status FROM arena_profile_sync_queue ORDER BY aid"
    ).all().map((row) => ({ aid: Number(row.aid), status: row.status })), [
      { aid: 1, status: "completed" },
      { aid: 2, status: "completed" },
      { aid: 3, status: "completed" },
      { aid: 4, status: "completed" },
    ]);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena collector runs bounded concurrent refreshes", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-concurrency-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL,
      arena_mode TEXT NOT NULL,
      upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL,
      PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
  `);
  const insert = players.prepare(`
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
    VALUES ('arena', ?, ?, ?, ?)
  `);
  for (let aid = 1; aid <= 4; aid += 1) insert.run(aid, `Player${aid}`, `player${aid}`, Date.now());

  let active = 0;
  let maxActive = 0;
  let calls = 0;
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      response.end("{}");
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    for (const mode of ["overall", "teamFight", "lastHero", "checkpoint", "blastGang", "shootOutDuo"]) {
      players.prepare(`INSERT INTO arena_mode_stats (aid, arena_mode, upstream_version, parser_version)
        VALUES (?, ?, ?, ?) ON CONFLICT (aid, arena_mode) DO UPDATE SET
        upstream_version = excluded.upstream_version, parser_version = excluded.parser_version`)
        .run(body.aid, mode, body.expectedUpdatedAt, body.schemaVersion);
    }
    calls += 1;
    active += 1;
    maxActive = Math.max(maxActive, active);
    await new Promise((resolve) => setTimeout(resolve, 75));
    active -= 1;
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  try {
    const capped = summaryFrom((await launch(
      dbPath, baseUrl, `${baseUrl}/arena/updated.json`, 1, 2
    )).stdout);
    assert.equal(capped.completed, 1, JSON.stringify(capped));
    assert.equal(capped.stopReason, "max_completed");
    assert.equal(calls, 1);
    const run = await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 2);
    const summary = summaryFrom(run.stdout);
    assert.equal(summary.completed, 3);
    assert.equal(calls, 4);
    assert.equal(maxActive, 2);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena collector waits for every worker after a fatal error", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-fatal-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL,
      arena_mode TEXT NOT NULL,
      upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL,
      PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
    VALUES ('arena', 1, 'One', 'one', 1), ('arena', 2, 'Two', 'two', 1);
  `);
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      response.end("{}");
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    if (Number(body.aid) === 1) {
      response.writeHead(401).end("unauthorized");
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 150));
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  try {
    const startedAt = Date.now();
    let failure;
    try {
      await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 2);
    } catch (error) {
      failure = error;
    }
    assert.ok(failure);
    assert.ok(Date.now() - startedAt >= 140);
    assert.doesNotMatch(String(failure.stderr ?? ""), /database.*closed|invalid state/i);
    assert.equal(players.prepare(
      "SELECT status FROM arena_profile_sync_queue WHERE aid = 2"
    ).get().status, "completed");
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena collector migrates recoverable v3 profiles offline and resumes legacy capture tasks", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-v3-migration-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
  `);
  initializeArenaSchema(players);
  players.exec(`
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_profile_sync_queue (
      aid INTEGER PRIMARY KEY, feed_updated_at INTEGER NOT NULL, schema_version INTEGER NOT NULL,
      status TEXT NOT NULL, attempts INTEGER NOT NULL, http_status INTEGER, error TEXT,
      last_run_id TEXT, updated_at INTEGER NOT NULL
    );
  `);

  const group = (matches, includeLosses = true) => ({ Counters: {
    GamesCount: matches,
    ArenaWins: matches ? Math.round(matches * 0.4) : 0,
    ...(includeLosses ? { ArenaLoses: matches ? matches - Math.round(matches * 0.4) : 0 } : {}),
    Kills: matches * 3,
    Deaths: matches * 2,
    Assists: matches,
    Headshots: matches,
    DamageDealt: matches * 100,
    RoundMvpCount: 0,
    MatchMvpCount: 0,
    KillsWithoutDeaths: 0,
    MaxKillsWithoutDeaths: 3,
    WinStreak: 0,
    LongestWinStreak: 2,
    LoseStreak: 0,
    LongestLoseStreak: 2,
  } });
  const zeroGroups = () => ({
    UnrankedOverall: group(0),
    UnrankedTeamFight: group(0),
    UnrankedLastHero: group(0),
    UnrankedCheckPoint: group(0),
    UnrankedBlastGang: group(0),
    UnrankedShootOutDuo: group(0),
  });
  const profile = (aid, updated, groups, totalInGameTime = 3600) => ({
    aid,
    updated,
    info: { nickname: `Player${aid}`, side: "PMC", experience: 1, prestigeLevel: 0 },
    stat: { totalInGameTime, arenaOverAllCounters: groups },
  });
  const storeV3 = (arenaProfile, fetchedAt) => {
    arenaProfile.parserVersion = 3;
    upsertArenaSqlite(players, arenaProfile, fetchedAt);
  };
  const backportMissingLosses = (arenaProfile, fetchedAt) => {
    storeV3(arenaProfile, fetchedAt);
    for (const table of ["arena_mode_stats", "arena_mode_stats_history"]) {
      for (const mode of ["overall", "teamFight"]) {
        const row = players.prepare(
          `SELECT raw_json FROM ${table} WHERE aid = ? AND arena_mode = ?`
        ).get(arenaProfile.aid, mode);
        const raw = JSON.parse(row.raw_json);
        raw.normalized.counters.losses = null;
        players.prepare(
          `UPDATE ${table} SET arena_losses = NULL, raw_json = ? WHERE aid = ? AND arena_mode = ?`
        ).run(JSON.stringify(raw), arenaProfile.aid, mode);
      }
    }
  };
  const timestamp = Date.now() - 60_000;
  const equivalent = parseArenaProfileStats(profile(1, timestamp, zeroGroups())).arenaProfile;
  const changed = parseArenaProfileStats(profile(2, timestamp, {
    UnrankedOverall: group(10, false),
    UnrankedTeamFight: group(10, false),
    UnrankedLastHero: group(0),
    UnrankedCheckPoint: group(0),
    UnrankedBlastGang: group(0),
    UnrankedShootOutDuo: group(0),
  })).arenaProfile;
  const nullHours = parseArenaProfileStats(profile(3, timestamp, zeroGroups(), null)).arenaProfile;
  const malformed = parseArenaProfileStats(profile(4, timestamp, zeroGroups())).arenaProfile;
  const mixed = parseArenaProfileStats(profile(5, timestamp, zeroGroups())).arenaProfile;
  const excluded = parseArenaProfileStats(profile(6, timestamp, zeroGroups())).arenaProfile;
  const oldParser = parseArenaProfileStats(profile(9, timestamp, zeroGroups())).arenaProfile;
  oldParser.parserVersion = 1;
  storeV3(equivalent, timestamp - 1000);
  backportMissingLosses(changed, timestamp - 1000);
  storeV3(nullHours, timestamp - 1000);
  storeV3(malformed, timestamp - 1000);
  storeV3(mixed, timestamp - 1000);
  storeV3(excluded, timestamp - 1000);
  upsertArenaSqlite(players, oldParser, timestamp - 1000);
  players.prepare("INSERT INTO excluded_players (aid) VALUES (6)").run();
  const malformedRaw = JSON.parse(players.prepare(
    "SELECT raw_json FROM arena_mode_stats WHERE aid = 4 AND arena_mode = 'overall'"
  ).get().raw_json);
  malformedRaw.sourceCounters = [];
  players.prepare("UPDATE arena_mode_stats SET raw_json = ? WHERE aid = 4 AND arena_mode = 'overall'")
    .run(JSON.stringify(malformedRaw));
  players.prepare("UPDATE arena_mode_stats SET parser_version = 2 WHERE aid = 5 AND arena_mode = 'teamFight'").run();
  players.prepare(`
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
    VALUES ('arena', 1, 'Player1', 'player1', ?), ('arena', 9, 'Player9', 'player9', ?)
  `).run(Date.now(), Date.now());
  players.prepare(`
    INSERT INTO arena_profile_sync_queue
      (aid, feed_updated_at, schema_version, status, attempts, http_status, error, last_run_id, updated_at)
    VALUES (8, ?, 3, 'pending', 0, NULL, NULL, NULL, ?)
  `).run(timestamp - 30 * 86_400_000, Date.now());

  const calls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      response.end("{}");
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    calls.push(body.aid);
    const refreshed = parseArenaProfileStats(profile(body.aid, timestamp, zeroGroups())).arenaProfile;
    upsertArenaSqlite(players, refreshed, timestamp);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  try {
    const run = await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`);
    const summary = summaryFrom(run.stdout);
    assert.deepEqual(summary.migration, {
      status: "complete",
      candidates: 5,
      migrated: 3,
      invalid: 1,
      mixed: 1,
      stale: 0,
      network: 2,
    });
    assert.deepEqual(calls, [4, 5, 8]);
    assert.equal(summary.attempted, 3);
    assert.equal(summary.completed, 3);
    assert.equal(summary.upgradedLegacyTasks, 1);
    assert.equal(summary.deferredOldParser, 1);
    assert.equal(summary.indexCurrent, 1);
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid = 9 AND parser_version = 1"
    ).get().n, 6);
    assert.equal(players.prepare(
      "SELECT status FROM arena_profile_sync_queue WHERE aid = 8"
    ).get().status, "completed");
    for (const aid of [1, 2, 3, 4, 5]) {
      assert.equal(players.prepare(
        `SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid = ? AND parser_version = ${ARENA_PARSER_VERSION}`
      ).get(aid).n, 6);
    }
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid = 6 AND parser_version = 3"
    ).get().n, 6);
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid = 2 AND parser_version = 3"
    ).get().n, 6);
    assert.equal(players.prepare(
      `SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid = 2 AND parser_version = ${ARENA_PARSER_VERSION}`
    ).get().n, 6);
    assert.deepEqual({ ...players.prepare(
      "SELECT games_count, arena_wins, arena_losses, win_rate FROM arena_mode_stats WHERE aid = 2 AND arena_mode = 'overall'"
    ).get() }, {
      games_count: 10,
      arena_wins: 4,
      arena_losses: 6,
      win_rate: 40,
    });
    assert.equal(players.prepare(
      "SELECT fetched_at FROM arena_mode_stats WHERE aid = 2 AND arena_mode = 'overall'"
    ).get().fetched_at, timestamp - 1000);
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_queue WHERE aid IN (1, 2)"
    ).get().n, 0);
    const second = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`)).stdout);
    assert.equal(second.migration.status, "already_complete");
    assert.equal(second.attempted, 0);
    assert.equal(second.upgradedLegacyTasks, 0);
    assert.deepEqual(calls, [4, 5, 8]);

    const lateChanged = parseArenaProfileStats(profile(7, timestamp, {
      UnrankedOverall: group(10, false),
      UnrankedTeamFight: group(10, false),
      UnrankedLastHero: group(0),
      UnrankedCheckPoint: group(0),
      UnrankedBlastGang: group(0),
      UnrankedShootOutDuo: group(0),
    })).arenaProfile;
    backportMissingLosses(lateChanged, timestamp - 1000);
    players.prepare("DELETE FROM arena_profile_sync_meta WHERE key = 'offline_v3_to_v4_complete'").run();
    const invalidPublicationPath = join(directory, "not-sqlite.db");
    await writeFile(invalidPublicationPath, "not sqlite");
    const failed = await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 1, {
      NODE_ENV: "production",
      AVERAGE_PUBLICATIONS_ENABLED: "true",
      AVERAGE_PUBLICATION_SQLITE_PATH: invalidPublicationPath,
    });
    const failedMigration = migrationSummaryFrom(failed.stdout);
    assert.equal(failedMigration.status, "interrupted", `${JSON.stringify(failedMigration)}\n${failed.stderr}`);
    assert.equal(players.prepare(
      `SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid = 7 AND parser_version = ${ARENA_PARSER_VERSION}`
    ).get().n, 6);
    assert.equal(players.prepare(
      "SELECT value FROM arena_profile_sync_meta WHERE key = 'offline_v3_to_v4_publication_pending'"
    ).get().value, "1");
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_meta WHERE key = 'offline_v3_to_v4_complete'"
    ).get().n, 0);

    const recovered = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 1, {
      NODE_ENV: "production",
      AVERAGE_PUBLICATIONS_ENABLED: "true",
      AVERAGE_PUBLICATION_SQLITE_PATH: join(directory, "average.db"),
    })).stdout);
    assert.equal(recovered.migration.status, "complete");
    assert.equal(recovered.migration.candidates, 0);
    assert.equal(players.prepare(
      "SELECT value FROM arena_profile_sync_meta WHERE key = 'dynamic_cache_version'"
    ).get().value, "2");
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_meta WHERE key = 'offline_v3_to_v4_publication_pending'"
    ).get().n, 0);
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_meta WHERE key = 'offline_v3_to_v4_complete'"
    ).get().n, 1);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena collector migrates v2 profiles offline and finishes old queued captures without rewriting history", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-v2-migration-"));
  const dbPath = join(directory, "players.db");
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
  `);
  initializeArenaSchema(players);
  players.exec(`
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_profile_sync_queue (
      aid INTEGER PRIMARY KEY, feed_updated_at INTEGER NOT NULL, schema_version INTEGER NOT NULL,
      status TEXT NOT NULL, attempts INTEGER NOT NULL, http_status INTEGER, error TEXT,
      last_run_id TEXT, updated_at INTEGER NOT NULL
    );
  `);

  const timestamp = Date.now() - 60_000;
  const fetchedAt = timestamp - 1000;
  const group = (counters) => ({ Counters: counters });
  const groups = {
    UnrankedOverall: group({ GamesCount: 78 }),
    UnrankedTeamFight: group({ GamesCount: 3, ArenaWins: 3 }),
    UnrankedLastHero: group({ GamesCount: 1, ArenaLoses: 1 }),
    UnrankedCheckPoint: group({ GamesCount: 15, ArenaWins: 14, ArenaLoses: 1 }),
    UnrankedBlastGang: group({ GamesCount: 38, ArenaWins: 30, ArenaLoses: 8 }),
    UnrankedShootOutDuo: group({ GamesCount: 21, ArenaWins: 11, ArenaLoses: 10 }),
  };
  const profile = (aid, arenaGroups = groups) => ({
    aid,
    updated: timestamp,
    info: { nickname: `Player${aid}`, side: "PMC", experience: 1, prestigeLevel: 0 },
    stat: { totalInGameTime: 3600, arenaOverAllCounters: arenaGroups },
  });
  const store = (aid, parserVersion, arenaGroups = groups) => {
    const arenaProfile = parseArenaProfileStats(profile(aid, arenaGroups)).arenaProfile;
    arenaProfile.parserVersion = parserVersion;
    upsertArenaSqlite(players, arenaProfile, fetchedAt);
    return arenaProfile;
  };
  const backportV2Outcomes = (aid) => {
    for (const table of ["arena_mode_stats", "arena_mode_stats_history"]) {
      for (const mode of ["overall", "teamFight", "lastHero"]) {
        const row = players.prepare(
          `SELECT raw_json FROM ${table} WHERE aid = ? AND arena_mode = ?`
        ).get(aid, mode);
        const raw = JSON.parse(row.raw_json);
        raw.normalized.counters.wins = null;
        raw.normalized.counters.losses = null;
        raw.normalized.metrics.win_rate = null;
        players.prepare(`
          UPDATE ${table} SET arena_wins = NULL, arena_losses = NULL, win_rate = NULL, raw_json = ?
          WHERE aid = ? AND arena_mode = ?
        `).run(JSON.stringify(raw), aid, mode);
      }
    }
  };

  const validAid = 8045310;
  const invalidAid = 8045311;
  const legacyAid = 8045312;
  const oldQueueAid = 8045313;
  store(validAid, 2);
  backportV2Outcomes(validAid);
  store(invalidAid, 2);
  store(legacyAid, 1);
  const invalidRaw = JSON.parse(players.prepare(
    "SELECT raw_json FROM arena_mode_stats WHERE aid = ? AND arena_mode = 'overall'"
  ).get(invalidAid).raw_json);
  invalidRaw.sourceCounters = [];
  players.prepare(
    "UPDATE arena_mode_stats SET raw_json = ? WHERE aid = ? AND arena_mode = 'overall'"
  ).run(JSON.stringify(invalidRaw), invalidAid);
  for (const aid of [validAid, invalidAid, legacyAid]) {
    players.prepare(`
      INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
      VALUES ('arena', ?, ?, ?, ?)
    `).run(aid, `Player${aid}`, `player${aid}`, Date.now());
  }
  players.prepare(`
    INSERT INTO arena_profile_sync_queue
      (aid, feed_updated_at, schema_version, status, attempts, http_status, error, last_run_id, updated_at)
    VALUES (?, ?, 3, 'error', 2, 503, 'old attempt', 'old-run', ?)
  `).run(oldQueueAid, timestamp - 30 * 86_400_000, Date.now());

  const calls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      response.end("{}");
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    calls.push(body.aid);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;

  try {
    const first = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`)).stdout);
    assert.equal(first.migrations.v2.status, "complete");
    assert.equal(first.migrations.v2.candidates, 2);
    assert.equal(first.migrations.v2.migrated, 1);
    assert.equal(first.migrations.v2.invalid, 1);
    assert.equal(first.migrations.v2.network, 1);
    assert.equal(first.migrations.v3.status, "complete");
    assert.deepEqual(calls, [invalidAid, oldQueueAid]);
    assert.equal(first.attempted, 2);
    assert.equal(first.completed, 2);
    assert.equal(first.upgradedLegacyTasks, 1);
    assert.equal(first.deferredOldParser, 2);
    assert.equal(players.prepare(
      `SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid = ? AND parser_version = ${ARENA_PARSER_VERSION}`
    ).get(validAid).n, 6);
    assert.deepEqual({ ...players.prepare(`
      SELECT games_count, arena_wins, arena_losses, win_rate, fetched_at, parser_version
      FROM arena_mode_stats WHERE aid = ? AND arena_mode = 'overall'
    `).get(validAid) }, {
      games_count: 78,
      arena_wins: 58,
      arena_losses: 20,
      win_rate: 74.35897435897436,
      fetched_at: fetchedAt,
      parser_version: ARENA_PARSER_VERSION,
    });
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid = ? AND parser_version = 2"
    ).get(validAid).n, 6);
    assert.equal(players.prepare(
      `SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid = ? AND parser_version = ${ARENA_PARSER_VERSION}`
    ).get(validAid).n, 6);
    assert.equal(players.prepare(
      "SELECT schema_version, status FROM arena_profile_sync_queue WHERE aid = ?"
    ).get(invalidAid).schema_version, ARENA_PARSER_VERSION);
    assert.equal(players.prepare(
      "SELECT status FROM arena_profile_sync_queue WHERE aid = ?"
    ).get(oldQueueAid).status, "completed");
    assert.equal(players.prepare("SELECT schema_version FROM arena_profile_sync_queue WHERE aid = ?").get(oldQueueAid).schema_version, ARENA_PARSER_VERSION);
    assert.equal(players.prepare("SELECT attempts, feed_updated_at FROM arena_profile_sync_queue WHERE aid = ?").get(oldQueueAid).attempts, 3,
      "an old error keeps its attempt history when its parser target is upgraded");
    assert.equal(players.prepare("SELECT feed_updated_at FROM arena_profile_sync_queue WHERE aid = ?").get(oldQueueAid).feed_updated_at, timestamp - 30 * 86_400_000);
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid = ? AND parser_version = 1"
    ).get(legacyAid).n, 6);

    const second = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`)).stdout);
    assert.equal(second.migrations.v2.status, "already_complete");
    assert.equal(second.migrations.v3.status, "already_complete");
    assert.equal(second.attempted, 0);
    assert.deepEqual(calls, [invalidAid, oldQueueAid]);

    players.prepare("INSERT INTO excluded_players (aid) VALUES (?)").run(invalidAid);
    players.prepare("DELETE FROM arena_profile_sync_meta WHERE key = 'offline_v2_to_v4_complete'").run();
    players.prepare(`
      INSERT INTO arena_profile_sync_meta (key, value)
      VALUES ('offline_v2_to_v4_publication_pending', '1')
      ON CONFLICT(key) DO UPDATE SET value = excluded.value
    `).run();
    const invalidPublicationPath = join(directory, "not-sqlite.db");
    await writeFile(invalidPublicationPath, "not sqlite");
    const failed = await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 1, {
      NODE_ENV: "production",
      AVERAGE_PUBLICATIONS_ENABLED: "true",
      AVERAGE_PUBLICATION_SQLITE_PATH: invalidPublicationPath,
    });
    const failedMigration = migrationSummaryFrom(failed.stdout);
    assert.equal(failedMigration.status, "interrupted");
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_meta WHERE key = 'offline_v2_to_v4_complete'"
    ).get().n, 0);
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_meta WHERE key = 'offline_v2_to_v4_publication_pending'"
    ).get().n, 1);

    const recovered = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`, null, 1, {
      NODE_ENV: "production",
      AVERAGE_PUBLICATIONS_ENABLED: "true",
      AVERAGE_PUBLICATION_SQLITE_PATH: join(directory, "average.db"),
    })).stdout);
    assert.equal(recovered.migrations.v2.status, "complete");
    assert.equal(recovered.migrations.v3.status, "already_complete");
    assert.equal(players.prepare(
      "SELECT COUNT(*) AS n FROM arena_profile_sync_meta WHERE key = 'offline_v2_to_v4_publication_pending'"
    ).get().n, 0);
    assert.deepEqual(calls, [invalidAid, oldQueueAid]);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("Arena collector uses the JSON helper, two-request default, and an isolated queue", async () => {
  const [source, packageSource, dockerfile, service, timer, syncRoute, operatorProfile] = await Promise.all([
    readFile("scripts/sync-arena-profiles.mjs", "utf8"),
    readFile("package.json", "utf8"),
    readFile("Dockerfile", "utf8"),
    readFile("ops/systemd/tarkovstats-arena-profile-sync.service", "utf8"),
    readFile("ops/systemd/tarkovstats-arena-profile-sync.timer", "utf8"),
    readFile("app/api/operator/profile-refresh/sync/route.ts", "utf8"),
    readFile("lib/operator-profile.ts", "utf8"),
  ]);
  assert.match(source, /fetchTarkovJson/);
  assert.match(source, /https:\/\/players\.tarkov\.dev\/arena\/updated\.json/);
  assert.match(source, /https:\/\/players\.tarkov\.dev\/arena\/index\.json/);
  assert.match(source, /INDEX_POLL_INTERVAL_MS = 24 \* 60 \* 60_000/);
  assert.match(source, /syncArenaIndex/);
  assert.match(source, /arena_profile_sync_(queue|meta|lease)/);
  assert.match(source, /requestsPerSecond: envNumber\("ARENA_PROFILE_SYNC_RPS", 2,/);
  assert.match(source, /concurrency: envInteger\("ARENA_PROFILE_SYNC_CONCURRENCY", 2, 1, 20\)/);
  assert.match(source, /ARENA_PROFILE_SYNC_MAX_RUN_MS", 25 \* 60_000, 60_000, 12 \* 60 \* 60_000/);
  assert.match(source, /migrateOfflineArenaV2Profiles/);
  assert.match(source, /migrateOfflineArenaV3Profiles/);
  assert.match(source, /migrateOfflineArenaProfiles/);
  assert.match(source, /classifyArenaV2Rows/);
  assert.match(source, /classifyArenaV3Rows/);
  assert.match(source, /offline_v2_to_v4_complete/);
  assert.match(source, /offline_v2_to_v4_publication_pending/);
  assert.ok(source.indexOf("migrateOfflineArenaV2Profiles(startedAt)") < source.indexOf("migrateOfflineArenaV3Profiles(startedAt)"));
  assert.ok(source.indexOf("migrateOfflineArenaV3Profiles(startedAt)") < source.indexOf("refreshIndexIfDue(startedAt)"));
  assert.match(source, /ARENA_PROFILE_SYNC_PROGRESS_EVERY/);
  assert.match(source, /maxCompleted: envOptionalPositiveInteger\("ARENA_PROFILE_SYNC_MAX_COMPLETED"\)/);
  assert.match(source, /arena_player_index/);
  assert.doesNotMatch(source, /DELETE FROM arena_player_index\b/);
  assert.match(source, /snapshot\.schemaVersion < config\.schemaVersion/);
  assert.match(source, /q\.schema_version = \?/);
  assert.match(source, /next\.get\(config\.schemaVersion, runId\)/);
  assert.match(source, /processQueue\(startedAt\)/);
  assert.match(source, /payload\?\.state === "not_found"/);
  assert.match(source, /verified_not_found_v1/);
  assert.match(source, /schema_version/);
  assert.match(source, /schemaVersion/);
  assert.match(packageSource, /"sync:arena-profiles": "node --experimental-strip-types --experimental-sqlite scripts\/sync-arena-profiles\.mjs"/);
  assert.match(dockerfile, /scripts\/sync-arena-profiles\.mjs/);
  assert.match(dockerfile, /COPY --from=builder --chown=nextjs:nodejs \/app\/lib \.\/lib/);
  assert.match(dockerfile, /COPY --from=builder --chown=nextjs:nodejs \/app\/types \.\/types/);
  assert.ok((await readFile("lib/arena/storage.ts", "utf8")).length > 0);
  assert.ok((await readFile("types/arena.ts", "utf8")).length > 0);
  assert.match(service, /flock -n \/run\/tarkovstats-data-sync\.lock/);
  assert.match(service, /tarkovstats-run-background -e ARENA_PROFILE_SYNC_RPS=2 -e ARENA_PROFILE_SYNC_MAX_RUN_MS=720000 worker nice -n 19 node/);
  assert.match(service, /scripts\/sync-arena-profiles\.mjs/);
  assert.match(timer, /Description=Hourly TarkovStats Arena profile sync/);
  assert.match(timer, /OnCalendar=\*-\*-\* \*:50:00 Europe\/Moscow/);
  assert.match(syncRoute, /isOperatorRequest/);
  assert.match(syncRoute, /isCurrentArenaSyncRun/);
  assert.match(syncRoute, /x-profile-refresh-run-id/);
  assert.match(syncRoute, /resolved\.payload\.mode === "arena"/);
  assert.match(syncRoute, /persistArenaProfile/);
  assert.match(syncRoute, /schemaVersion: ARENA_PARSER_VERSION/);
  assert.match(syncRoute, /revalidateTag\(ARENA_AVERAGE_CACHE_TAG, "max"\)/);
  assert.doesNotMatch(syncRoute, /warmAverageCaches|after\(/);
  assert.match(operatorProfile, /getPublicProfile\(aid, \{ force: true, mode, expectedUpdatedAt \}\)/);
});

test("Arena publication failures and deadline writes remain retryable", async () => {
  const [service, averageRoute, arenaAverageCache, source, database] = await Promise.all([
    readFile("lib/arena/service.ts", "utf8"),
    readFile("app/api/average/route.ts", "utf8"),
    readFile("lib/arena-average-cache.ts", "utf8"),
    readFile("scripts/sync-arena-profiles.mjs", "utf8"),
    readFile("lib/db.ts", "utf8"),
  ]);
  // The profile rows are committed before the marker, so a marker failure must
  // not throw: the display route would answer 503 for a stored profile.
  assert.match(service, /if \(!\(await markAveragePublicationDirty\("arena"\)\)\) \{\s*\n\s*console\.warn\(/);
  assert.doesNotMatch(service, /throw new Error\("Arena average publication invalidation failed"\)/);
  // The batch collector keeps its stricter contract: an incomplete run must be
  // visible so the operator retries it.
  assert.match(source, /if \(publicationRequired && await markAveragePublicationDirty\("arena"\) === false\) \{\s*\n\s*complete = false;/);
  // The population version moved next to the key builder it versions, so both
  // routes read it from one place instead of two copies of the query.
  assert.match(arenaAverageCache, /dynamic_cache_version/);
  assert.match(averageRoute, /arenaAverageCacheVersion\(\)/);
  assert.match(averageRoute, /loadCachedArenaAverage\([\s\S]*cacheVersion/);
  assert.match(source, /offline_v3_to_v4_publication_pending/);
  assert.match(source, /runBudgetExpired\(startedAt\)/);
  // The index download must be bounded by the request timeout the two sibling
  // awaits clamp to, not only by the run budget.
  assert.match(source, /signal: AbortSignal\.timeout\(Math\.max\(1, Math\.min\(config\.requestTimeoutMs, remainingMs\)\)\)/);
  assert.match(source, /loadUpdatedFeedWithRetry\(feedUrlForRun\(\), tracked, excluded, startedAt\)/);
  assert.match(source, /if \(waitMs >= remainingMs\)/);
  assert.match(source, /await writeTransaction\(\(\) => \{[\s\S]*DELETE FROM arena_profile_sync_queue/);
  assert.match(database, /const leaseNow = Date\.now\(\);[\s\S]*const age = leaseNow -/);
});

test("Arena conditional feed requests skip the body on 304 but keep index backfill", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-profile-sync-304-"));
  const dbPath = join(directory, "players.db");
  const initial = Date.now() - 60_000;
  const players = new DatabaseSync(dbPath);
  players.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER DEFAULT 0,
      fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL, achievements TEXT,
      PRIMARY KEY (mode, aid)
    );
    CREATE TABLE arena_mode_stats (
      aid INTEGER NOT NULL,
      arena_mode TEXT NOT NULL,
      upstream_version INTEGER NOT NULL,
      parser_version INTEGER NOT NULL,
      PRIMARY KEY (aid, arena_mode)
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL,
      PRIMARY KEY (mode, aid)
    );
    INSERT INTO arena_player_index (mode, aid, nickname, nickname_lower, synced_at)
      VALUES ('arena', 1, 'One', 'one', ${Date.now()}), ('arena', 2, 'Two', 'two', ${Date.now()});
  `);
  const feed = { 2: initial + 100 };
  const ETAG = '"test-arena-etag-1"';
  const seen = { hits: 0, conditional: 0, bodies: 0 };
  const calls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/arena/updated.json")) {
      seen.hits += 1;
      if (request.headers["if-none-match"] === ETAG) {
        seen.conditional += 1;
        response.writeHead(304).end();
        return;
      }
      seen.bodies += 1;
      response.setHeader("content-type", "application/json");
      response.setHeader("etag", ETAG);
      response.end(JSON.stringify(feed));
      return;
    }
    if (request.url !== "/api/operator/profile-refresh/sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    calls.push(body.aid);
    players.prepare(`
      INSERT INTO mode_players (mode, aid, profile_updated_at, fetched_at, stats_json, achievements)
      VALUES ('arena', ?, ?, ?, '{}', '')
      ON CONFLICT(mode, aid) DO UPDATE SET profile_updated_at = excluded.profile_updated_at,
        fetched_at = excluded.fetched_at
    `).run(body.aid, body.expectedUpdatedAt, Date.now());
    for (const mode of ["overall", "teamFight", "lastHero", "checkpoint", "blastGang", "shootOutDuo"]) {
      players.prepare(`INSERT INTO arena_mode_stats
        (aid, arena_mode, upstream_version, parser_version) VALUES (?, ?, ?, ?)
        ON CONFLICT(aid, arena_mode) DO UPDATE SET upstream_version = excluded.upstream_version,
          parser_version = excluded.parser_version
      `).run(body.aid, mode, body.expectedUpdatedAt, body.schemaVersion);
    }
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({
      state: "updated",
      profileUpdatedAt: body.expectedUpdatedAt,
      schemaVersion: body.schemaVersion,
    }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const feedUrl = `${baseUrl}/arena/updated.json`;

  try {
    const first = summaryFrom((await launch(dbPath, baseUrl, feedUrl)).stdout);
    assert.equal(first.feedHttpStatus, 200);
    assert.equal(first.feedNotModified, false);
    assert.deepEqual(calls.sort((a, b) => a - b), [1, 2]);
    assert.equal(
      players.prepare("SELECT value FROM arena_profile_sync_meta WHERE key = 'feed_etag'").get().value,
      ETAG,
    );
    const completedAt = players.prepare(
      "SELECT aid, updated_at FROM arena_profile_sync_queue ORDER BY aid"
    ).all().map((row) => ({ ...row }));

    // Unchanged feed: revalidate, skip the body, keep the accepted watermark.
    const second = summaryFrom((await launch(dbPath, baseUrl, feedUrl)).stdout);
    assert.equal(seen.conditional, 1);
    assert.equal(seen.bodies, 1);
    assert.equal(second.feedNotModified, true);
    assert.equal(second.feedHttpStatus, 304);
    assert.equal(second.attempted, 0);
    assert.deepEqual(
      players.prepare("SELECT aid, updated_at FROM arena_profile_sync_queue ORDER BY aid")
        .all().map((row) => ({ ...row })),
      completedAt,
      "no-change runs must not rewrite already-satisfied queue rows",
    );

    // An index-covered account with a stats gap is still backfilled on 304.
    players.prepare("DELETE FROM arena_mode_stats WHERE aid = 2").run();
    calls.length = 0;
    const third = summaryFrom((await launch(dbPath, baseUrl, feedUrl)).stdout);
    assert.equal(third.feedNotModified, true);
    assert.deepEqual(calls, [2]);
    assert.equal(third.attempted, 1);
    assert.equal(third.completed, 1);
    players.prepare("UPDATE arena_mode_stats SET upstream_version=? WHERE aid=2").run(initial);
    players.prepare("UPDATE arena_profile_sync_queue SET status='stale',http_status=409,updated_at=? WHERE aid=2").run(Date.now());
    calls.length = 0;
    assert.equal(summaryFrom((await launch(dbPath, baseUrl, feedUrl)).stdout).attempted, 0);
    players.prepare("UPDATE arena_profile_sync_queue SET updated_at=0,schema_version=? WHERE aid=2").run(ARENA_PARSER_VERSION - 1);
    const recovered = summaryFrom((await launch(dbPath, baseUrl, feedUrl)).stdout);
    assert.equal(recovered.feedHttpStatus, 304);
    assert.equal(recovered.completed, 1);
    assert.deepEqual(calls, [2], "an unchanged target is retried on the next day, not every slice");
    assert.equal(players.prepare("SELECT schema_version FROM arena_profile_sync_queue WHERE aid=2").get().schema_version, ARENA_PARSER_VERSION);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    await rm(directory, { recursive: true, force: true });
  }
});


test("Arena collector reparses v4 compare profiles offline and preserves their saved snapshots", async () => {
  const directory = await mkdtemp(join(tmpdir(), "arena-compare-v5-"));
  const dbPath = join(directory, "players.db");
  const db = new DatabaseSync(dbPath);
  db.exec(`CREATE TABLE mode_players (mode TEXT NOT NULL, aid INTEGER NOT NULL,
    profile_updated_at INTEGER DEFAULT 0, fetched_at INTEGER NOT NULL, stats_json TEXT NOT NULL,
    achievements TEXT, PRIMARY KEY (mode, aid));
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    CREATE TABLE arena_player_index (mode TEXT NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL, synced_at INTEGER NOT NULL, PRIMARY KEY (mode, aid));`);
  initializeArenaSchema(db);
  const sources = JSON.parse(await readFile("tests/fixtures/arena-compare-profiles.json", "utf8"));
  const fetchedAt = Date.now() - 1000;
  for (const source of sources) {
    const parsed = parseArenaProfileStats(source).arenaProfile;
    parsed.parserVersion = 4;
    if (source.aid === 7788) {
      parsed.modes.blastGang.counters.matches = null;
      Object.assign(parsed.overall.counters, { matches: 5, wins: null, losses: null, kills: 122, deaths: 80,
        assists: null, headshots: null, round_mvp: null, match_mvp: null });
      Object.assign(parsed.overall.metrics, { kd_ratio: 1.525, win_rate: null, headshot_rate: null,
        kills_per_match: 24.4, damage_per_match: 7759.6 });
      parsed.overall.source = "upstream";
    }
    upsertArenaSqlite(db, parsed, fetchedAt);
  }
  const calls = [];
  const server = createServer((request, response) => {
    calls.push(request.url);
    response.setHeader("content-type", "application/json");
    response.end("{}");
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  try {
    const first = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`)).stdout);
    assert.deepEqual(first.migrations.v4, { status: "complete", candidates: 2, migrated: 2,
      invalid: 0, mixed: 0, stale: 0, network: 0 });
    assert.equal(first.attempted, 0);
    assert.ok(!calls.some(url => url.includes("/api/operator/")));
    for (const source of sources) {
      const current = db.prepare("SELECT * FROM arena_mode_stats WHERE aid = ? AND arena_mode = 'overall'").get(source.aid);
      const expected = parseArenaProfileStats(source).arenaProfile.overall;
      assert.equal(current.parser_version, ARENA_PARSER_VERSION);
      assert.equal(current.fetched_at, fetchedAt);
      assert.equal(current.upstream_version, source.updated);
      assert.equal(current.games_count, expected.counters.matches);
      assert.equal(current.win_rate, expected.metrics.win_rate);
      assert.equal(current.headshot_rate, expected.metrics.headshot_rate);
      const raw = JSON.parse(current.raw_json);
      assert.deepEqual(raw.sourceCounters, source.stat.arenaOverAllCounters.UnrankedOverall);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid = ? AND parser_version = 4").get(source.aid).n, 6);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid = ? AND parser_version = ?").get(source.aid, ARENA_PARSER_VERSION).n, 6);
    }
    const second = summaryFrom((await launch(dbPath, baseUrl, `${baseUrl}/arena/updated.json`)).stdout);
    assert.equal(second.migrations.v4.status, "already_complete");
    assert.equal(second.attempted, 0);
  } finally {
    await new Promise(resolve => server.close(resolve));
    db.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("native Arena producer reconciles index and source versions, preserving the last accepted validators", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  const dir=await mkdtemp(join(tmpdir(),"native-arena-producer-")),file=join(dir,"arena.db");
  const db=new DatabaseSync(file);
  const recent=Math.floor(Date.now()/1000)*1000-60_000,aged=recent-2*86_400_000;
  let response=200;
  const requests=[];
  const server=createServer((req,res)=>{
    const url=new URL(req.url??"/","http://127.0.0.1");
    requests.push([url.pathname,url.searchParams.has("v"),req.headers["if-none-match"]??null]);
    res.statusCode=response;
    if(response===200){
      res.setHeader("etag",'"arena-source"');
      res.end(JSON.stringify({993:aged,997:String(recent/1000),998:aged,999:recent,991:recent}));
    }else res.end();
  });
  try {
    db.exec("CREATE TABLE mode_players(aid INTEGER,mode TEXT,profile_updated_at INTEGER,fetched_at INTEGER,stats_json TEXT,achievements TEXT); CREATE TABLE arena_player_index(aid INTEGER,mode TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);");
    initializeArenaSchema(db);
    db.exec("CREATE TABLE arena_profile_sync_queue(aid INTEGER PRIMARY KEY,feed_updated_at INTEGER NOT NULL,status TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,http_status INTEGER,error TEXT,last_run_id TEXT,updated_at INTEGER NOT NULL)");
    const put=db.prepare("INSERT INTO arena_profile_sync_queue(aid,feed_updated_at,status,attempts,last_run_id,updated_at) VALUES(?,?,?,3,'legacy-run',1)");
    put.run(990,recent,"not_found");
    put.run(991,recent,"pending");
    put.run(992,recent,"stale");
    put.run(995,recent,"error");
    db.exec("INSERT INTO excluded_players VALUES(991); INSERT INTO arena_player_index VALUES(993,'arena'),(994,'arena'),(995,'arena'),(991,'arena'),(995,'pve')");
    const stats=db.prepare("INSERT INTO arena_mode_stats(aid,arena_mode,upstream_version,parser_version,raw_json,fetched_at) VALUES(?,?,?,?, '{}',?)");
    for (const mode of ["overall","teamFight","lastHero","checkpoint","blastGang","shootOutDuo"]) {
      stats.run(993,mode,aged-1000,4,recent);
      stats.run(995,mode,recent,5,recent);
    }
    await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
    const run=async(args=[],input="")=>{
      const task=execFileAsync(binary,["reconcile-arena-profile-feed",file,...args],{timeout:8000,
        env:{...process.env,PATH:"",NODE_ENV:"test",ARENA_PROFILE_SYNC_MAX_RETRIES:"0",
          RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port}});
      task.child.stdin.on("error",()=>{});
      task.child.stdin.end(input);
      return JSON.parse((await task).stdout);
    };
    const state=()=>db.prepare("SELECT aid,feed_updated_at,schema_version,status,attempts FROM arena_profile_sync_queue ORDER BY aid").all().map(row=>Object.values(row));
    const get=key=>db.prepare("SELECT value FROM arena_profile_sync_meta WHERE key=?").get(key)?.value;
    const index=await run(["--index-only"]);
    assert.equal(index.indexProfiles,1);
    assert.equal(index.deferredOldParser,1);
    assert.equal(index.requeuedUnverifiedNotFound,1);
    assert.deepEqual(state(),[[990,recent,0,"pending",0],[992,recent,5,"pending",3],[994,1,5,"pending",0],[995,recent,5,"completed",3]]);
    assert.deepEqual(requests,[]);

    const accepted=await run();
    assert.equal(accepted.feedHttpStatus,200);
    assert.equal(accepted.trackedInFeed,1);
    assert.equal(accepted.unknownInFeed,3);
    assert.equal(accepted.queuedNewProfiles,2);
    assert.equal(accepted.queuedUpdatedProfiles,1);
    assert.equal(accepted.requeuedUnverifiedNotFound,0);
    assert.equal(get("feed_etag"),'"arena-source"');
    assert.ok(state().some(([aid,version,parser,status])=>aid===993&&version===aged&&parser===5&&status==="pending"));
    assert.ok(!state().some(([aid])=>aid===991||aid===998));
    response=304;
    db.exec("INSERT INTO arena_player_index VALUES(1000,'arena')");
    const hit=await run();
    assert.equal(hit.feedNotModified,true);
    assert.equal(hit.indexProfiles,2);
    assert.ok(state().some(([aid])=>aid===1000));
    assert.deepEqual(requests.slice(0,2),[["/arena/updated.json",true,null],["/arena/updated.json",true,'"arena-source"']]);

    response=503;
    db.exec("INSERT INTO arena_player_index VALUES(1001,'arena')");
    const outage=await run();
    assert.equal(outage.feedError,"Arena feed unavailable");
    assert.equal(get("feed_etag"),'"arena-source"');
    assert.ok(state().some(([aid])=>aid===1001));
    const before=state();
    await assert.rejects(run(["--from-stdin"],'{"1050":'+recent+','),/invalid Arena feed/);
    db.exec("CREATE TRIGGER fail_arena_feed BEFORE UPDATE ON arena_profile_sync_meta BEGIN SELECT RAISE(ABORT,'forced Arena feed rollback'); END");
    await assert.rejects(run(["--from-stdin"],'{"1050":'+recent+'}'),/forced Arena feed rollback/);
    assert.deepEqual(state(),before);
    assert.equal(get("feed_etag"),'"arena-source"');
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_profile_sync_lease").get().n,0);
  } finally {server.closeAllConnections();server.close();db.close();await rm(dir,{recursive:true,force:true});}
});

test("native Arena offline repair retains parser history and recovers a failed publication marker", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary) return t.skip("RUST_BACKEND_TEST_BINARY not provided");
  const directory=await mkdtemp(join(tmpdir(),"native-arena-parser-repair-")),file=join(directory,"arena.db");
  const averagePath=join(directory,"arena-averages.db");
  const db=new DatabaseSync(file);
  const {decodeStorageJson}=await import("../lib/storage-json.ts");
  const sources=JSON.parse(await readFile("tests/fixtures/arena-compare-profiles.json","utf8"));
  const fetchedAt=Date.now()-1000;
  const seed=(aid,parser,source=sources[0])=>{
    const converted={...source,aid};
    const parsed=parseArenaProfileStats(converted).arenaProfile;
    parsed.parserVersion=parser;
    upsertArenaSqlite(db,parsed,fetchedAt);
    return converted;
  };
  const result=async()=>JSON.parse((await execFileAsync(binary,["repair-arena-parser-history",file],{
    timeout:8000,env:{...process.env,PATH:"",STORAGE_JSON_COMPRESSION:"true",
      AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:averagePath},
  })).stdout);
  const get=key=>db.prepare("SELECT value FROM arena_profile_sync_meta WHERE key=?").get(key)?.value;
  const capture=(aid,mode="overall")=>db.prepare("SELECT * FROM arena_mode_stats WHERE aid=? AND arena_mode=?").get(aid,mode);
  try {
    db.exec("CREATE TABLE mode_players(aid INTEGER,mode TEXT,profile_updated_at INTEGER,fetched_at INTEGER,stats_json TEXT,achievements TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE arena_player_index(aid INTEGER,mode TEXT)");
    initializeArenaSchema(db);
    db.exec("CREATE TABLE leaderboard_profile_changes(change_id INTEGER PRIMARY KEY AUTOINCREMENT,mode TEXT,aid INTEGER,"+
      "revision INTEGER,changed_at INTEGER,UNIQUE(mode,aid));"+
      "INSERT INTO leaderboard_profile_changes(mode,aid,revision,changed_at) VALUES('arena',951,8,7),('pve',951,30,7);");
    const journal=()=>db.prepare("SELECT change_id,mode,aid,revision FROM leaderboard_profile_changes ORDER BY change_id").all().map(row=>Object.values(row));
    const a=seed(951,2), b=seed(952,3), c=seed(953,4,sources[1]);
    seed(954,3); seed(955,4); seed(956,4);
    db.exec("UPDATE arena_mode_stats SET raw_json='{bad' WHERE aid=954 AND arena_mode='overall'");
    db.exec("UPDATE arena_mode_stats SET parser_version=3 WHERE aid=955 AND arena_mode='lastHero'");
    db.exec("INSERT INTO excluded_players VALUES(956)");
    const legacy=db.prepare("SELECT * FROM arena_mode_stats_history WHERE parser_version<5 ORDER BY aid,arena_mode").all();
    db.exec("CREATE TRIGGER stop_arena_journal BEFORE UPDATE ON leaderboard_profile_changes "+
      "WHEN NEW.mode='arena' BEGIN SELECT RAISE(ABORT,'journal rejected repair'); END;");
    const before=journal();
    await assert.rejects(result(), /journal rejected repair/);
    assert.deepEqual(journal(),before);
    assert.equal(capture(951).parser_version,2);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE parser_version=5").get().n,0);
    db.exec("DROP TRIGGER stop_arena_journal;");
    const fail=await result();
    assert.equal(fail.stopped,true);
    assert.equal(fail.migrations.v2.status,"interrupted");
    assert.equal(fail.migrations.v2.migrated,1);
    assert.equal(get("offline_v2_to_v4_publication_pending"),"1");
    assert.equal(get("offline_v2_to_v4_complete"),undefined);
    assert.equal(capture(951).parser_version,5);
    assert.equal(capture(952).parser_version,3);
    assert.deepEqual(journal(),[[2,"pve",951,30],[3,"arena",951,9]]);

    const average=new DatabaseSync(averagePath);
    average.exec("CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER)");
    try {
      const complete=await result();
      assert.equal(complete.stopped,false);
      assert.deepEqual(complete.migrations.v2,{status:"complete",candidates:0,migrated:0,invalid:0,mixed:0,stale:0,network:0});
      assert.equal(complete.migrations.v3.migrated,1);
      assert.equal(complete.migrations.v3.invalid,1);
      assert.equal(complete.migrations.v4.migrated,1);
      assert.equal(complete.migrations.v4.mixed,1);
      assert.equal(get("offline_v2_to_v4_publication_pending"),undefined);
      assert.equal(get("offline_v2_to_v4_complete"),"1");
      assert.equal(get("offline_v3_to_v4_complete"),"1");
      assert.equal(get("offline_v4_to_v5_complete"),"1");
      assert.ok(average.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='arena'").get().dirty_at>0);
      for(const source of [a,b,c]){
        const row=capture(source.aid);
        const expected=parseArenaProfileStats(source).arenaProfile.overall;
        assert.equal(row.parser_version,5);
        assert.equal(row.fetched_at,fetchedAt);
        assert.equal(row.upstream_version,source.updated);
        assert.equal(row.games_count,expected.counters.matches);
        assert.equal(row.win_rate,expected.metrics.win_rate);
        assert.deepEqual(decodeStorageJson(row.raw_json).sourceCounters,source.stat.arenaOverAllCounters.UnrankedOverall);
        assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid=? AND parser_version=5").get(source.aid).n,6);
      }
      assert.equal(capture(954).parser_version,3);
      assert.equal(capture(955).parser_version,4);
      assert.equal(capture(956).parser_version,4);
      assert.deepEqual(db.prepare("SELECT aid,schema_version,status FROM arena_profile_sync_queue ORDER BY aid").all().map(row=>Object.values(row)),
        [[954,5,"pending"],[955,5,"pending"]]);
      assert.deepEqual(db.prepare("SELECT * FROM arena_mode_stats_history WHERE parser_version<5 ORDER BY aid,arena_mode").all(),legacy);
      const finished=journal();
      assert.deepEqual(finished,[[2,"pve",951,30],[3,"arena",951,9],[4,"arena",952,1],[5,"arena",953,1]]);
      const repeated=await result();
      assert.ok(Object.values(repeated.migrations).every(x=>x.status==="already_complete" && x.migrated===0));
      assert.deepEqual(journal(),finished);
    }finally{average.close();}
  } finally {db.close();await rm(directory,{recursive:true,force:true});}
});

test("native Arena collector holds one lease across recovery, conditional feed and queue drain", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if(!binary || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("full debug backend and loopback flag required");
  const dir=await mkdtemp(join(tmpdir(),"native-arena-collector-")),file=join(dir,"arena.db");
  const db=new DatabaseSync(file), averagePath=join(dir,"average.db");
  const fixtures=JSON.parse(await readFile("tests/fixtures/arena-compare-profiles.json","utf8"));
  const current=Math.floor(Date.now()/1000)*1000-60_000;
  const repaired={...fixtures[0],aid:940,updated:current-1000};
  const fresh={...fixtures[1],aid:941,updated:current};
  const calls=[];
  let conditional=false;
  const server=createServer((req,res)=>{
    const url=new URL(req.url,"http://127.0.0.1");
    const lease=db.prepare("SELECT owner FROM arena_profile_sync_lease").get()?.owner;
    calls.push([url.pathname,req.headers["if-none-match"]??null,lease,req.headers.authorization??null]);
    if(url.pathname==="/arena/updated.json"){
      res.statusCode=conditional?304:200;
      if(conditional) res.end();
      else{res.setHeader("etag",'"arena-combined"');res.end(JSON.stringify({941:current}));}
    }else if(url.pathname==="/arena/941.json"){res.end(JSON.stringify(fresh));}
    else{res.statusCode=404;res.end();}
  });
  try {
    const playersSchema=(await readFile(new URL("../lib/db.ts",import.meta.url),"utf8"))
      .match(/CREATE TABLE IF NOT EXISTS mode_players [(][\s\S]*?\n[)];/)?.[0];
    assert.ok(playersSchema,"current production mode_players schema must exist");
    db.exec(`${playersSchema}
      CREATE VIEW arena_players AS SELECT * FROM mode_players WHERE mode='arena';
      CREATE TABLE arena_player_index(aid INTEGER,mode TEXT,nickname TEXT,nickname_lower TEXT,synced_at INTEGER,PRIMARY KEY(mode,aid));
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE arena_player_index_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);`);
    initializeArenaSchema(db);
    const old=parseArenaProfileStats(repaired).arenaProfile;
    old.parserVersion=4;
    upsertArenaSqlite(db,old,current);
    db.exec("INSERT INTO arena_player_index VALUES(940,'arena','old','old',0),(941,'arena','new','new',0),(942,'arena','ban','ban',0); INSERT INTO excluded_players VALUES(942)");
    db.prepare("INSERT INTO arena_player_index_meta VALUES('last_poll_at',?)").run(String(current));
    await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
    const run=async(extra={},flags=[])=>JSON.parse((await execFileAsync(binary,["sync-arena-profiles",file,...flags],{
      timeout:8000,env:{...process.env,PATH:"",NODE_ENV:"test",
        ARENA_PROFILE_SYNC_MAX_RETRIES:"0",ARENA_PROFILE_SYNC_RPS:"20",ARENA_PROFILE_SYNC_RUN_ID:"combined-fixture",
        RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
        AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:averagePath,...extra},
    })).stdout);
    const meta=key=>db.prepare("SELECT value FROM arena_profile_sync_meta WHERE key=?").get(key)?.value;
    const interrupted=await run();
    assert.equal(interrupted.stage,"repair");
    assert.equal(interrupted.stopReason,"repair_incomplete");
    assert.deepEqual(calls,[]);
    assert.equal(meta("last_summary"),undefined);
    const average=new DatabaseSync(averagePath);
    average.exec("CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER)");
    average.close();
    const result=await run();
    assert.equal(result.migrations.v4.status,"complete");
    assert.equal(result.completed,1,JSON.stringify({result,calls,queue:db.prepare("SELECT * FROM arena_profile_sync_queue").all()}));
    assert.equal(result.coverageTotal,2);
    assert.equal(result.coveragePercent,100);
    assert.equal(result.indexMissing,0);
    assert.equal(result.backlog,0);
    assert.deepEqual(result.index,{checked:false,previousPollAt:current,refreshDue:false});
    assert.deepEqual(calls,[["/arena/updated.json",null,"combined-fixture",null],["/arena/941.json",null,"combined-fixture",null]]);
    assert.equal(meta("last_backlog"),"0");
    assert.equal(JSON.parse(meta("last_summary")).completed,1);
    assert.deepEqual(db.prepare("SELECT aid,COUNT(*) AS n FROM arena_mode_stats WHERE parser_version=5 GROUP BY aid ORDER BY aid").all().map(row=>Object.values(row)),[[940,6],[941,6]]);
    conditional=true;
    const unchanged=await run();
    assert.equal(unchanged.feedHttpStatus,304);
    assert.equal(unchanged.attempted,0);
    assert.equal(unchanged.covered,2);
    assert.deepEqual(calls.at(-1),["/arena/updated.json",'"arena-combined"',"combined-fixture",null]);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM arena_profile_sync_lease").get().n,0);
    const count=calls.length, before=meta("last_summary");
    assert.equal((await run({PROFILE_QUEUE_DEADLINE_MS:"1"})).stage,"start");
    assert.equal(calls.length,count);
    assert.equal(meta("last_summary"),before);
    db.prepare("UPDATE arena_player_index_meta SET value='1'").run();
    const stale=await run({},["--index-only"]);
    assert.equal(stale.index.refreshDue,true);
    assert.equal(calls.length,count);
  } finally {server.closeAllConnections();server.close();db.close();await rm(dir,{recursive:true,force:true});}
});
