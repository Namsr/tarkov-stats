import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";

const execFileAsync = promisify(execFile);
const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
const recent = Math.floor(Date.now() / 1000) * 1000 - 60_000;
const cutoff = Date.parse("2025-11-15T00:00:00+03:00");

function runCollector(dbPath, progressionDbPath, port, retries = 0, extraEnv = {}, preload = null, onStdout = null) {
  const run = execFileAsync(process.execPath, [
    ...(preload ? ["--import", pathToFileURL(preload).href] : []),
    "--experimental-strip-types",
    "--experimental-sqlite",
    "scripts/sync-pve-profiles.mjs",
  ], {
    cwd: process.cwd(),
    env: {
      ...process.env,
      NODE_NO_WARNINGS: "1",
      SQLITE_PATH: dbPath,
      PROGRESSION_SQLITE_PATH: progressionDbPath,
      PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
      PVE_PROFILE_UPDATED_URL: `http://127.0.0.1:${port}/pve/updated.json`,
      PVE_PROFILE_SYNC_BASE_URL: `http://127.0.0.1:${port}`,
      PVE_PROFILE_SYNC_RPS: "20",
      PVE_PROFILE_SYNC_MAX_RETRIES: String(retries),
      ...extraEnv,
    },
  });
  if (onStdout) run.child.stdout.on("data", onStdout);
  return run;
}

function createPlayersDb(path) {
  const db = new DatabaseSync(path);
  db.exec(`
    CREATE TABLE mode_players (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, profile_updated_at INTEGER NOT NULL DEFAULT 0,
      fetched_at INTEGER NOT NULL DEFAULT 0, stats_json TEXT NOT NULL DEFAULT '{}', achievements TEXT
    );
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
  `);
  return db;
}

// A missing clamp lets the feed ladder run out of retries and rethrow the 503 as
// FATAL, so the process exits non-zero before any assertion below runs. Resolving
// with the exit code keeps the detection on the request count, which is the signal
// the regression actually moves.
async function runCollectorReportingExit(...args) {
  try {
    const { stdout, stderr } = await runCollector(...args);
    return { stdout, stderr, code: 0 };
  } catch (error) {
    return { stdout: error.stdout ?? "", stderr: error.stderr ?? "", code: error.code ?? 1 };
  }
}

test("PvE feed imports post-cutoff updated-only AIDs and keeps terminal outcomes isolated", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  const seedStats = JSON.stringify({ experience: 100, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 });
  players.prepare(`INSERT INTO mode_players
    (mode, aid, profile_updated_at, fetched_at, stats_json, achievements) VALUES ('pve', ?, ?, ?, ?, '[]')`)
    .run(90, recent, recent + 1, seedStats);
  players.prepare("INSERT INTO excluded_players (aid) VALUES (?)").run(16);
  let feed = {
    10: recent,
    11: String((recent + 1_000) / 1_000),
    12: recent + 2_000,
    13: recent + 3_000,
    14: recent + 4_000,
    15: recent + 5_000,
    16: recent + 6_000,
    17: cutoff - 1,
    19: recent - 25 * 3_600_000,
    90: recent + 7_000,
  };
  const calls = new Map();
  let failOnce = true;
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/pve/updated.json")) {
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify(feed));
      return;
    }
    if (request.url !== "/api/operator/pve/profile-sync") {
      response.writeHead(404).end();
      return;
    }
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const { aid, mode, expectedUpdatedAt } = JSON.parse(raw);
    assert.equal(mode, "pve");
    calls.set(aid, (calls.get(aid) ?? 0) + 1);
    if (aid === 12) return response.writeHead(404).end();
    if (aid === 20) return response.writeHead(400).end("permanent failure");
    if (aid === 21) return response.writeHead(503).end("retry exhausted");
    if (aid === 14) return response.writeHead(409).end();
    if (aid === 13) {
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify({ state: "skipped_before_cutoff", profileUpdatedAt: expectedUpdatedAt }));
    }
    if (aid === 15 && failOnce) {
      failOnce = false;
      return response.writeHead(503).end("retry");
    }
    players.prepare(`INSERT INTO mode_players
      (mode, aid, profile_updated_at, fetched_at, stats_json, achievements) VALUES ('pve', ?, ?, ?, ?, '[]')`)
      .run(aid, expectedUpdatedAt, expectedUpdatedAt + 1, seedStats);
    progression.prepare(`INSERT OR IGNORE INTO progression_snapshots
      (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json)
      VALUES ('pve', 'persistent', ?, ?, ?, ?, 'x', ?)`)
      .run(aid, expectedUpdatedAt, expectedUpdatedAt, expectedUpdatedAt + 1, seedStats);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ state: "updated", profileUpdatedAt: expectedUpdatedAt }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  try {
    await runCollector(dbPath, progressionDbPath, port, 1);
    assert.equal(players.prepare("SELECT value FROM pve_profile_sync_meta WHERE key = 'feed_watermark'").get().value, String(recent + 7_000));
    assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode = 'pve'").get().n, 5);
    assert.deepEqual(players.prepare("SELECT aid, status, error FROM pve_profile_sync_queue ORDER BY aid").all()
      .map((row) => ({ ...row })), [
        { aid: 10, status: "completed", error: null },
        { aid: 11, status: "completed", error: null },
        { aid: 12, status: "not_found", error: null },
        { aid: 13, status: "skipped", error: "skipped_before_cutoff" },
        { aid: 14, status: "stale", error: null },
        { aid: 15, status: "completed", error: null },
        { aid: 90, status: "completed", error: null },
      ]);
    assert.equal(calls.has(16), false);
    assert.equal(calls.has(17), false);
    assert.equal(calls.has(19), false, "a feed-only unknown profile outside the rolling day is not added");
    assert.equal(calls.get(15), 2);

    const firstCalls = new Map(calls);
    feed = { 11: String((recent + 1_000) / 1_000) };
    const { stdout: noAttemptStdout } = await runCollector(dbPath, progressionDbPath, port);
    assert.deepEqual(calls, firstCalls, "same terminal versions and disappearing AIDs are never reprocessed or deleted");
    assert.equal(players.prepare("SELECT COUNT(*) AS n FROM mode_players WHERE mode = 'pve' AND aid = 10").get().n, 1);
    const noAttemptSummaryLine = noAttemptStdout.split(/\r?\n/).find((line) => line.includes(" SUMMARY "));
    assert.ok(noAttemptSummaryLine, "collector writes a no-attempt summary");
    const noAttemptSummary = JSON.parse(
      noAttemptSummaryLine.slice(noAttemptSummaryLine.indexOf(" SUMMARY ") + " SUMMARY ".length),
    );
    assert.equal(noAttemptSummary.attempted, 0);
    assert.equal(noAttemptSummary.coverageTotal, 4);
    assert.equal(noAttemptSummary.snapshotCurrent, 4);

    feed = { 18: recent + 8_000 };
    const locker = new DatabaseSync(dbPath);
    locker.exec("BEGIN IMMEDIATE");
    let released = false;
    let lockOutput = "";
    try {
      const { stdout } = await runCollector(dbPath, progressionDbPath, port, 0, {
        PVE_PROFILE_SYNC_DB_BUSY_TIMEOUT_MS: "50",
        PVE_PROFILE_SYNC_DB_BUSY_RETRIES: "1",
      }, null, (chunk) => {
        lockOutput += chunk;
        // Hold the lock until the child actually encounters it, regardless of startup speed.
        if (!released && lockOutput.includes("DB_BUSY_RETRY")) {
          locker.exec("COMMIT");
          released = true;
        }
      });
      assert.match(stdout, /DB_BUSY_RETRY/);
    } finally {
      if (!released) locker.exec("ROLLBACK");
      locker.close();
    }
    assert.equal(calls.get(18), 1, "updated.json does not require a matching PvE index row");

    feed = { 20: recent + 9_000 };
    await runCollector(dbPath, progressionDbPath, port, 3);
    const permanent = players.prepare("SELECT status, attempts, http_status FROM pve_profile_sync_queue WHERE aid=20").get();
    assert.deepEqual({ ...permanent }, { status: "error", attempts: 1, http_status: 400 });
    assert.equal(calls.get(20), 1);

    feed = { 21: recent + 10_000 };
    await runCollector(dbPath, progressionDbPath, port, 1);
    const exhausted = players.prepare("SELECT status, attempts, http_status FROM pve_profile_sync_queue WHERE aid=21").get();
    assert.deepEqual({ ...exhausted }, { status: "error", attempts: 2, http_status: 503 });
    assert.equal(calls.get(21), 2);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE collector retries a terminated updated feed without retaining its partial state", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  const stats = JSON.stringify({ experience: 100, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 });
  const feed = JSON.stringify({ 20: recent });
  let feedRequests = 0;
  let syncRequests = 0;
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/pve/updated.json")) {
      feedRequests += 1;
      if (feedRequests === 1) {
        response.writeHead(200, {
          "content-type": "application/json",
          "content-length": String(Buffer.byteLength(feed) + 1),
          connection: "close",
        });
        response.end(feed);
        return;
      }
      response.setHeader("content-type", "application/json");
      response.end(feed);
      return;
    }
    if (request.url !== "/api/operator/pve/profile-sync") return response.writeHead(404).end();
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const { aid, expectedUpdatedAt } = JSON.parse(raw);
    syncRequests += 1;
    players.prepare(`INSERT INTO mode_players
      (mode, aid, profile_updated_at, fetched_at, stats_json, achievements) VALUES ('pve', ?, ?, ?, ?, '[]')`)
      .run(aid, expectedUpdatedAt, expectedUpdatedAt + 1, stats);
    progression.prepare(`INSERT INTO progression_snapshots
      (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json)
      VALUES ('pve', 'persistent', ?, ?, ?, ?, 'x', ?)`).run(aid, expectedUpdatedAt, expectedUpdatedAt, expectedUpdatedAt + 1, stats);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ profileUpdatedAt: expectedUpdatedAt }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  try {
    const { stdout } = await runCollector(dbPath, progressionDbPath, port, 1);
    const summaryLine = stdout.split(/\r?\n/).find((line) => line.includes(" SUMMARY "));
    assert.ok(summaryLine, "collector writes a summary");
    const summary = JSON.parse(summaryLine.slice(summaryLine.indexOf(" SUMMARY ") + " SUMMARY ".length));
    assert.equal(feedRequests, 2);
    assert.equal(summary.sourceEntries, 1);
    assert.equal(summary.queuedVersions, 1);
    assert.equal(syncRequests, 1);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE collector uses the JSON helper and a distinct mode queue", async () => {
  const fs = await import("node:fs/promises");
  const [source, route] = await Promise.all([
    fs.readFile("scripts/sync-pve-profiles.mjs", "utf8"),
    fs.readFile("app/api/operator/pve/profile-sync/route.ts", "utf8"),
  ]);
  assert.match(source, /fetchTarkovJson/);
  assert.match(source, /https:\/\/players\.tarkov\.dev\/pve\/updated\.json/);
  assert.match(source, /pve_profile_sync_(queue|meta|lease)/);
  assert.match(source, /feedUpdatedAt < PVE_FEED_CUTOFF_MS/);
  assert.match(source, /seedPveProgressionBaselines/);
  assert.match(source, /\/api\/operator\/pve\/profile-sync/);
  assert.match(source, /maxRunMs: envInteger\("PVE_PROFILE_SYNC_MAX_RUN_MS", 12 \* 60_000, 60_000, 13 \* 60_000\)/);
  assert.match(source, /processQueue\(startedAt\)/);
  assert.match(source, /Date\.now\(\) - startedAt >= config\.maxRunMs/);
  assert.match(source, /PVE_PROFILE_SYNC_DB_BUSY_TIMEOUT_MS/);
  assert.match(source, /withDatabaseBusyRetry/);
  assert.doesNotMatch(source, /pve_player_index/);
  assert.match(route, /isOperatorRequest/);
  assert.match(route, /getPublicProfile\(input\.aid, \{[\s\S]*?mode: "pve"[\s\S]*?expectedUpdatedAt: input\.expectedUpdatedAt/);
  assert.match(route, /pveProfileDecision\(profile\)/);
  assert.match(route, /persistRegularProfileSnapshot\(snapshot, \{ mode: "pve", strict: true \}\)/);
  assert.match(route, /PublicProfileVersionConflictError[\s\S]*?status: 409/s);
  assert.doesNotMatch(route, /\bfetch\s*\(/);
});

test("PvE coverage counts a queued version ahead of the snapshot as lagging", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-coverage-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  const stats = JSON.stringify({ experience: 100, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 });
  // aid 10: the snapshot equals the stored profile, but the queue already knows
  // upstream moved 5000 ms on and the fetch never happens.
  // aid 11: caught up, and must stay counted as current.
  for (const [aid, version] of [[10, recent + 1_000], [11, recent + 6_000]]) {
    players.prepare(`INSERT INTO mode_players (mode, aid, profile_updated_at, fetched_at, stats_json, achievements)
      VALUES ('pve', ?, ?, ?, ?, '[]')`).run(aid, version, version, stats);
    progression.prepare(`INSERT INTO progression_snapshots
      (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json)
      VALUES ('pve', 'persistent', ?, ?, ?, ?, 'x', ?)`)
      .run(aid, version, version, version + 1, stats);
  }
  players.exec(`CREATE TABLE pve_profile_sync_queue (
    aid INTEGER PRIMARY KEY, feed_updated_at INTEGER NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
    http_status INTEGER, error TEXT, last_run_id TEXT, updated_at INTEGER NOT NULL);
    CREATE TABLE pve_profile_sync_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);`);
  const queue = players.prepare("INSERT INTO pve_profile_sync_queue (aid, feed_updated_at, status, updated_at) VALUES (?, ?, ?, ?)");
  queue.run(10, recent + 6_000, "pending", 1);
  players.prepare("INSERT INTO pve_profile_sync_meta (key, value) VALUES ('feed_watermark', ?)").run(String(recent + 7_000));

  const feed = { 10: recent + 6_000, 11: recent + 6_000 };
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/pve/updated.json")) {
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify(feed));
    }
    if (request.url !== "/api/operator/pve/profile-sync") return response.writeHead(404).end();
    for await (const chunk of request) void chunk;
    response.writeHead(404).end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const summaryFrom = (stdout) => {
    const line = stdout.split(/\r?\n/).find((entry) => entry.includes(" SUMMARY "));
    assert.ok(line, "collector writes a summary");
    return JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
  };

  try {
    // No-attempt run: the feed is admitted, then the budget is spent before the
    // queue is claimed, so the pre-processing coverage loop reports the numbers.
    // A spent budget is a cut run, so the reason has to reach the summary.
    const feedPreload = join(directory, "advance-clock-on-feed.mjs");
    await writeFile(feedPreload, `const originalFetch = globalThis.fetch;
      const realNow = Date.now; let offset = 0; Date.now = () => realNow() + offset;
      globalThis.fetch = async (...args) => {
        const response = await originalFetch(...args);
        if (args[1]?.method !== "POST") offset += 1_000_000;
        return response;
      };`);
    const noAttempt = summaryFrom((await runCollector(dbPath, progressionDbPath, port, 0, {
      PVE_PROFILE_SYNC_MAX_RUN_MS: "60000",
      NODE_OPTIONS: `--import ${pathToFileURL(feedPreload).href}`,
    })).stdout);
    assert.equal(noAttempt.attempted, 0);
    assert.equal(noAttempt.stopped, true);
    assert.equal(noAttempt.stopReason, "max_run_ms");
    assert.equal(noAttempt.snapshotLagging, 1, "a queued version ahead of the snapshot is lagging");
    assert.equal(noAttempt.snapshotCurrent, 1, "a caught-up profile is still current");
    assert.equal(noAttempt.snapshotMissing, 0);
    assert.equal(noAttempt.coverageTotal, 2);
    assert.equal(noAttempt.coveragePercent, 50);

    // Attempted run: the SQL fallback has to reach the same verdict. aid 12 has
    // no snapshot at all and is queued oldest, so it is fetched first (404 ->
    // not_found) and the advanced clock ends the run before aid 10 is reached.
    players.prepare(`INSERT INTO mode_players (mode, aid, profile_updated_at, fetched_at, stats_json, achievements)
      VALUES ('pve', 12, ?, ?, ?, '[]')`).run(recent + 7_000, recent + 7_000, stats);
    queue.run(12, recent + 7_000, "pending", 0);
    const preload = join(directory, "advance-clock.mjs");
    await writeFile(preload, `const originalFetch = globalThis.fetch;
      const realNow = Date.now; let offset = 0; Date.now = () => realNow() + offset;
      globalThis.fetch = async (...args) => {
        const response = await originalFetch(...args);
        if (args[1]?.method === "POST") offset += 60001;
        return response;
      };`);
    const attempted = summaryFrom((await runCollector(dbPath, progressionDbPath, port, 0, {
      PVE_PROFILE_SYNC_MAX_RUN_MS: "60000",
      PROFILE_QUEUE_DEADLINE_MS: String(Date.now() + 30_000),
      NODE_OPTIONS: `--import ${pathToFileURL(preload).href}`,
    })).stdout);
    assert.equal(attempted.attempted, 1);
    assert.equal(
      players.prepare("SELECT status FROM pve_profile_sync_queue WHERE aid = 10").get().status,
      "pending",
      "the lagging profile is never fetched",
    );
    assert.equal(attempted.snapshotLagging, 1, "the SQL fallback applies the same queue-aware target");
    assert.equal(attempted.snapshotCurrent, 1, "the SQL fallback still counts the caught-up profile as current");
    assert.equal(attempted.snapshotMissing, 1, "the SQL fallback still counts the snapshotless profile as missing");
    assert.equal(attempted.coverageTotal, 3);
    assert.equal(attempted.coveragePercent, 33.3333);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE conditional feed requests skip the body on 304 but keep serving the queue", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-304-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  const stats = JSON.stringify({ experience: 100, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 });
  const feed = { 10: recent + 1_000 };
  const ETAG = '"test-pve-etag-1"';
  const seen = { hits: 0, conditional: 0, bodies: 0 };
  const syncCalls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/pve/updated.json")) {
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
    if (request.url !== "/api/operator/pve/profile-sync") return response.writeHead(404).end();
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const { aid, expectedUpdatedAt } = JSON.parse(raw);
    syncCalls.push(aid);
    players.prepare(`INSERT INTO mode_players
      (mode, aid, profile_updated_at, fetched_at, stats_json, achievements) VALUES ('pve', ?, ?, ?, ?, '[]')`)
      .run(aid, expectedUpdatedAt, expectedUpdatedAt + 1, stats);
    progression.prepare(`INSERT OR IGNORE INTO progression_snapshots
      (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json)
      VALUES ('pve', 'persistent', ?, ?, ?, ?, 'x', ?)`).run(aid, expectedUpdatedAt, expectedUpdatedAt, expectedUpdatedAt + 1, stats);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ state: "updated", profileUpdatedAt: expectedUpdatedAt }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const summaryFrom = (stdout) => {
    const line = stdout.split(/\r?\n/).find((entry) => entry.includes(" SUMMARY "));
    assert.ok(line, "collector writes a summary");
    return JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
  };

  try {
    const first = summaryFrom((await runCollector(dbPath, progressionDbPath, port)).stdout);
    assert.equal(first.feedHttpStatus, 200);
    assert.equal(first.feedNotModified, false);
    assert.equal(first.completed, 1);
    assert.equal(
      players.prepare("SELECT value FROM pve_profile_sync_meta WHERE key = 'feed_etag'").get().value,
      ETAG,
    );
    const watermark = players.prepare(
      "SELECT value FROM pve_profile_sync_meta WHERE key = 'feed_watermark'"
    ).get().value;
    const completedAt = players.prepare(
      "SELECT updated_at FROM pve_profile_sync_queue WHERE aid = 10"
    ).get().updated_at;

    // Unchanged feed: revalidate, skip the body, keep the accepted watermark.
    const second = summaryFrom((await runCollector(dbPath, progressionDbPath, port)).stdout);
    assert.equal(seen.conditional, 1);
    assert.equal(seen.bodies, 1);
    assert.equal(second.feedNotModified, true);
    assert.equal(second.feedHttpStatus, 304);
    assert.equal(second.attempted, 0);
    assert.equal(second.maxFeedUpdatedAt, recent + 1_000);
    assert.equal(
      players.prepare("SELECT updated_at FROM pve_profile_sync_queue WHERE aid = 10").get().updated_at,
      completedAt,
      "no-change runs must not rewrite already-satisfied queue rows",
    );
    assert.equal(
      players.prepare("SELECT value FROM pve_profile_sync_meta WHERE key = 'feed_watermark'").get().value,
      watermark,
    );

    // Both an already-completed local gap and an independent pending row
    // must be repaired without downloading an unchanged feed again.
    progression.prepare("DELETE FROM progression_snapshots WHERE mode = 'pve' AND aid = 10").run();
    for (const [aid, status] of [[20, "skipped"], [21, "stale"], [22, "not_found"]]) {
      players.prepare(`INSERT INTO mode_players VALUES ('pve', ?, ?, ?, ?, '[]')`)
        .run(aid, recent + 1_000, recent + 1_001, stats);
      players.prepare(`INSERT INTO pve_profile_sync_queue
        (aid, feed_updated_at, status, updated_at) VALUES (?, ?, ?, ?)`)
        .run(aid, recent + 1_000, status, Date.now());
    }
    players.prepare(`INSERT INTO mode_players VALUES ('pve', 23, ?, ?, ?, '[]')`)
      .run(cutoff - 1, recent, stats);
    players.prepare(`INSERT INTO pve_profile_sync_queue
      (aid, feed_updated_at, status, attempts, http_status, error, last_run_id, updated_at)
      VALUES (?, ?, 'pending', 0, NULL, NULL, NULL, ?)`)
      .run(99, recent + 2_000, Date.now());
    syncCalls.length = 0;
    const third = summaryFrom((await runCollector(dbPath, progressionDbPath, port)).stdout);
    assert.equal(third.feedNotModified, true);
    assert.deepEqual(syncCalls, [99, 10], "the newest pending version precedes the reopened snapshot gap");
    assert.equal(third.attempted, 2);
    assert.equal(third.completed, 2);
    assert.equal(seen.bodies, 1);
    assert.deepEqual(players.prepare("SELECT status FROM pve_profile_sync_queue WHERE aid BETWEEN 20 AND 22 ORDER BY aid")
      .all().map((row) => row.status), ["skipped", "stale", "not_found"]);
    players.prepare("UPDATE pve_profile_sync_queue SET updated_at=0 WHERE aid=21").run();
    syncCalls.length = 0;
    const recovered = summaryFrom((await runCollector(dbPath, progressionDbPath, port)).stdout);
    assert.equal(recovered.feedHttpStatus, 304);
    assert.equal(recovered.completed, 1);
    assert.deepEqual(syncCalls, [21], "yesterday's version conflict retries without redoing genuine terminal outcomes");
    assert.equal(players.prepare("SELECT aid FROM pve_profile_sync_queue WHERE aid = 23").get(), undefined);
    assert.equal(
      players.prepare("SELECT status FROM pve_profile_sync_queue WHERE aid = 99").get().status,
      "completed",
    );
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE collector cuts the retry ladder when the run budget is spent", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-budget-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  const version = recent + 1_000;
  // One failing attempt spends the whole remaining budget, so the ladder must be
  // cut instead of sleeping 1s+2s+4s past `maxRunMs`. The clock is faked so the
  // regression costs no wall-clock seconds.
  const preload = join(directory, "advance-clock.mjs");
  await writeFile(preload, `const originalFetch = globalThis.fetch;
    const realNow = Date.now; let offset = 0; Date.now = () => realNow() + offset;
    globalThis.fetch = async (...args) => {
      const response = await originalFetch(...args);
      if (args[1]?.method === "POST") offset += 10_000;
      return response;
    };`);
  let attempts = 0;
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/pve/updated.json")) {
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify({ 10: version }));
    }
    if (request.url !== "/api/operator/pve/profile-sync") return response.writeHead(404).end();
    let body = 0;
    for await (const chunk of request) body += chunk.length;
    assert.ok(body > 0, "the capture request carries the aid and expected version");
    attempts += 1;
    response.writeHead(503).end("try later");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  try {
    const { stdout } = await runCollector(dbPath, progressionDbPath, port, 3, {
      PVE_PROFILE_SYNC_MAX_RUN_MS: "60000",
      PROFILE_QUEUE_DEADLINE_MS: String(Date.now() + 10_000),
    }, preload);
    assert.equal(attempts, 1, "the ladder must stop instead of sleeping past the run budget");
    const line = stdout.split(/\r?\n/).find((entry) => entry.includes(" SUMMARY "));
    assert.ok(line, "collector writes a summary");
    const summary = JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
    assert.equal(summary.stopped, true, "a spent budget ends the run instead of finishing the ladder");
    assert.equal(summary.stopReason, "max_run_ms", "a cut run names the reason, so it cannot read as a clean drain");
    assert.equal(summary.errors, 0, "a cut attempt is deferred, not failed; the row stays queued");
    assert.match(stdout, / RUN_CUT \{"stopReason":"max_run_ms","remainingMs":0,"phase":"\w+","aid":10,"attempt":1\}/);
    assert.equal(
      players.prepare("SELECT status FROM pve_profile_sync_queue WHERE aid = 10").get().status,
      "pending",
      "the untouched profile stays queued for the next run",
    );
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE feed ladder stops at the run budget instead of sleeping past it", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-feed-budget-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  // Start the clock inside the child so process startup cannot spend the
  // budget. The first failed fetch leaves exactly 700 ms; a 1s retry must
  // never be scheduled. Record that delay and advance the clock if it is,
  // rather than relying on the host to finish the test within 900 ms.
  const tracePath = join(directory, "feed-budget.log");
  const preload = join(directory, "feed-budget-clock.mjs");
  await writeFile(preload, `import { appendFileSync } from "node:fs";
    const startedAt = Date.now(); let elapsed = 0;
    Date.now = () => startedAt + elapsed;
    process.env.PROFILE_QUEUE_DEADLINE_MS = String(startedAt + 10_000);
    const originalSetTimeout = globalThis.setTimeout;
    globalThis.setTimeout = (callback, ms, ...args) => {
      if (ms === 1_000) {
        appendFileSync(process.env.PVE_TEST_FEED_TRACE, "retry\\n");
        elapsed += ms;
        return originalSetTimeout(callback, 0, ...args);
      }
      return originalSetTimeout(callback, ms, ...args);
    };
    globalThis.fetch = async () => {
      appendFileSync(process.env.PVE_TEST_FEED_TRACE, "feed\\n");
      elapsed += 9_300;
      return new Response("stuck", { status: 503 });
    };`);
  try {
    const { stdout, code } = await runCollectorReportingExit(dbPath, progressionDbPath, 9, 3, {
      PVE_TEST_FEED_TRACE: tracePath,
    }, preload);
    const trace = (await readFile(tracePath, "utf8")).trim().split("\n");
    assert.deepEqual(trace, ["feed"], "one request runs and no unaffordable retry is scheduled");
    assert.equal(code, 0, "a spent budget is a cut run, not a collector failure");
    assert.doesNotMatch(stdout, / FATAL /, "a spent budget is a cut run, not a collector failure");
    const cut = stdout.split(/\r?\n/).find((entry) => entry.includes(" RUN_CUT "));
    assert.ok(cut, "the cut is logged");
    const fields = JSON.parse(cut.slice(cut.indexOf(" RUN_CUT ") + " RUN_CUT ".length));
    assert.equal(fields.stopReason, "max_run_ms");
    assert.equal(fields.phase, "feed");
    assert.equal(fields.remainingMs, 700, "the log reports the budget the ladder gave up on");
    assert.equal(
      players.prepare("SELECT COUNT(*) AS n FROM pve_profile_sync_queue").get().n,
      0,
      "a feed that was never admitted queues nothing",
    );
  } finally {
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE feed ladder opens no request once the run budget is already spent", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-feed-guard-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const feedLog = join(directory, "feed.log");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  // The guard at the top of the feed loop stops the ladder before it opens a
  // request it has no budget to finish. It is reachable only through the
  // profile-queue path: ops/profile-queue.sh sets one shared deadline (line 7)
  // and hands it to every mode it runs (line 8), so an earlier mode - or the
  // container start before it - can spend it and a later mode boots with none.
  // The systemd units do the opposite: they exec the collectors directly and
  // set no PROFILE_QUEUE_DEADLINE_MS in any ExecStart or compose file, so
  // remainingRunBudget returns the maxRunMs those units pass themselves
  // unchanged (8 min for PvE, see tests/sync-unit-budgets.test.mjs), which the
  // guard never trips on. A queue deadline already in the past is how that
  // zero-budget boot is modelled; the stub counts requests so the test fails if
  // the guard is removed and a doomed request is issued anyway.
  const preload = join(directory, "stub-feed.mjs");
  await writeFile(preload, `import { appendFileSync } from "node:fs";
    globalThis.fetch = async () => {
      appendFileSync(process.env.PVE_TEST_FEED_LOG, "feed\\n");
      return new Response("stuck", { status: 503 });
    };`);

  try {
    const { stdout, code } = await runCollectorReportingExit(dbPath, progressionDbPath, 9, 3, {
      PVE_TEST_FEED_LOG: feedLog,
      PROFILE_QUEUE_DEADLINE_MS: String(Date.now() - 1_000),
    }, preload);
    const requests = await readFile(feedLog, "utf8").catch(() => "");
    assert.equal(requests.split("\n").filter(Boolean).length, 0, "no feed request may open without budget");
    assert.equal(code, 0, "a spent budget is a cut run, not a collector failure");
    assert.doesNotMatch(stdout, / FATAL /, "a spent budget is a cut run, not a collector failure");
    const cut = stdout.split(/\r?\n/).find((entry) => entry.includes(" RUN_CUT "));
    assert.ok(cut, "the cut is logged");
    const fields = JSON.parse(cut.slice(cut.indexOf(" RUN_CUT ") + " RUN_CUT ".length));
    assert.equal(fields.phase, "feed");
    assert.equal(
      players.prepare("SELECT COUNT(*) AS n FROM pve_profile_sync_queue").get().n,
      0,
      "a feed that was never admitted queues nothing",
    );
  } finally {
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("PvE rate-limit wait is clamped to the run budget", async () => {
  const directory = await mkdtemp(join(tmpdir(), "pve-profile-sync-rate-limit-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const players = createPlayersDb(dbPath);
  const progression = new DatabaseSync(progressionDbPath);
  initializeSeasonalSchema(progression);
  const stats = JSON.stringify({ experience: 100, pmcRaids: 1, scavRaids: 0, pmcSurvived: 1, pmcDeaths: 0, pmcKills: 1, killedPmc: 0 });
  // 0.1 RPS is the configured floor: the second profile's rate-limit wait is
  // 10s, which no longer fits in the ~1.2s left of the run budget. The wait has
  // to be clamped, otherwise the collector keeps sleeping a full spacing after
  // the deadline and the unfixed run ends ~10s past it.
  const feed = { 10: recent + 1_000, 11: recent + 2_000 };
  const syncCalls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/pve/updated.json")) {
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify(feed));
    }
    if (request.url !== "/api/operator/pve/profile-sync") return response.writeHead(404).end();
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const { aid, expectedUpdatedAt } = JSON.parse(raw);
    syncCalls.push(aid);
    players.prepare(`INSERT INTO mode_players
      (mode, aid, profile_updated_at, fetched_at, stats_json, achievements) VALUES ('pve', ?, ?, ?, ?, '[]')`)
      .run(aid, expectedUpdatedAt, expectedUpdatedAt + 1, stats);
    progression.prepare(`INSERT OR IGNORE INTO progression_snapshots
      (mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, stats_json)
      VALUES ('pve', 'persistent', ?, ?, ?, ?, 'x', ?)`)
      .run(aid, expectedUpdatedAt, expectedUpdatedAt, expectedUpdatedAt + 1, stats);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ state: "updated", profileUpdatedAt: expectedUpdatedAt }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  try {
    const { stdout } = await runCollector(dbPath, progressionDbPath, port, 0, {
      PVE_PROFILE_SYNC_RPS: "0.1",
      PROFILE_QUEUE_DEADLINE_MS: String(Date.now() + 1_200),
    });
    assert.deepEqual(syncCalls, [11], "the newest profile is saved before the older profile's spacing no longer fits");
    const line = stdout.split(/\r?\n/).find((entry) => entry.includes(" SUMMARY "));
    assert.ok(line, "collector writes a summary");
    const summary = JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
    assert.equal(summary.attempted, 2, "the cut profile was claimed before its wait was refused");
    assert.equal(summary.completed, 1);
    assert.equal(summary.stopped, true);
    assert.equal(summary.stopReason, "max_run_ms");
    assert.ok(
      summary.durationMs < 4_000,
      `the run must end on time, not one 10s spacing past the deadline (was ${summary.durationMs}ms)`,
    );
    const cutLine = stdout.split(/\r?\n/).find((entry) => entry.includes(" RUN_CUT "));
    assert.ok(cutLine, "collector logs the rate-limit cut");
    const { remainingMs, ...cut } = JSON.parse(cutLine.slice(cutLine.indexOf(" RUN_CUT ") + " RUN_CUT ".length));
    assert.deepEqual(cut, { stopReason: "max_run_ms", phase: "rate_limit", aid: 10, attempt: 1 });
    // Millisecond timer rounding can wake the clamped wait just before its
    // deadline. The call count, duration, and pending row still prove the cut.
    assert.ok(Number.isInteger(remainingMs) && remainingMs >= 0 && remainingMs <= 5,
      `the clamped wait exhausts the run budget (remaining ${remainingMs}ms)`);
    assert.equal(
      players.prepare("SELECT status FROM pve_profile_sync_queue WHERE aid = 10").get().status,
      "pending",
      "the unclaimed profile stays queued for the next run",
    );
  } finally {
    await new Promise((resolve) => server.close(resolve));
    players.close();
    progression.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("native PvE feed advances available versions atomically without inventing snapshots", async (t) => {
  const binary = process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary) return t.skip("RUST_BACKEND_TEST_BINARY not provided");
  const dir = await mkdtemp(join(tmpdir(), "native-pve-feed-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const dbPath = join(dir, "players #?.db");
  const historyPath = join(dir, "history #?.db");
  const players = createPlayersDb(dbPath);
  const history = new DatabaseSync(historyPath);
  t.after(() => { players.close(); history.close(); });
  initializeSeasonalSchema(history);
  const invoke = async (input) => {
    const run = execFileAsync(binary, ["reconcile-pve-profile-feed", dbPath, historyPath, "--from-stdin"], {
      env: { ...process.env, PATH: "" },
    });
    run.child.stdin.on("error", () => {});
    run.child.stdin.end(input);
    return JSON.parse((await run).stdout);
  };
  const makePlayer = players.prepare("INSERT INTO mode_players(mode,aid,profile_updated_at) VALUES(?,?,?)");
  const capture = history.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,stats_json) VALUES(?,?,?,?,?,?,'2025-11-15','{}')");
  makePlayer.run("pve", 90, recent + 1000);
  makePlayer.run("pve", 91, recent);
  makePlayer.run("pve", 92, recent);
  makePlayer.run("pve", 93, recent);
  makePlayer.run("arena", 94, recent);
  capture.run("pve", "persistent", 91, recent, recent, recent);
  capture.run("regular", "persistent", 92, recent, recent, recent);
  players.exec("INSERT INTO excluded_players(aid) VALUES(16),(93)");
  const input = JSON.stringify({
    10: recent, 11: String(recent / 1000), 16: recent, 17: cutoff - 1, 18: recent - 25 * 3_600_000,
    90: recent, 91: recent, 94: recent, 95: 0, 96: Date.now() + 60_000, "not-aid": recent,
  });
  const result = await invoke(input);
  assert.deepEqual(Object.fromEntries([
    "pvePlayers","sourceEntries","invalidEntries","beforeFeedCutoff","trackedInFeed","unknownInFeed","excluded",
    "upToDate","oldUnknownIgnored","eligible","newProfiles","updatedProfiles","queuedVersions","queuedNewProfiles",
    "queuedUpdatedProfiles","previousWatermark","feedNotModified","feedHttpStatus",
  ].map((key) => [key, result[key]])), {
    pvePlayers: 3, sourceEntries: 11, invalidEntries: 2, beforeFeedCutoff: 1, trackedInFeed: 2,
    unknownInFeed: 6, excluded: 1, upToDate: 1, oldUnknownIgnored: 2, eligible: 4, newProfiles: 3,
    updatedProfiles: 1, queuedVersions: 5, queuedNewProfiles: 3, queuedUpdatedProfiles: 2,
    previousWatermark: null, feedNotModified: false, feedHttpStatus: 200,
  });
  const queue = () => players.prepare("SELECT aid,feed_updated_at,status,attempts,http_status,error,last_run_id FROM pve_profile_sync_queue ORDER BY aid").all().map(row => ({ ...row }));
  const compact = () => queue().map(({aid,feed_updated_at,status}) => [aid,feed_updated_at,status]);
  const meta = () => players.prepare("SELECT * FROM pve_profile_sync_meta ORDER BY key").all();
  assert.deepEqual(compact(), [[10,recent,"pending"],[11,recent,"pending"],[90,recent+1000,"pending"],[92,recent,"pending"],[94,recent,"pending"]]);
  assert.equal(history.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n, 2);
  assert.equal(players.prepare("SELECT COUNT(*) AS n FROM pve_profile_sync_lease").get().n, 0);
  assert.equal((await invoke(input)).queuedVersions, 0);

  players.exec("UPDATE pve_profile_sync_queue SET status='completed' WHERE aid=90; UPDATE pve_profile_sync_queue SET status='stale',updated_at=1,last_run_id='yesterday' WHERE aid=11");
  capture.run("pve", "persistent", 92, recent, recent, recent);
  const next = await invoke('{"10":' + (recent + 2000) + ',"10":' + recent + '}');
  assert.equal(next.queuedVersions, 2);
  assert.deepEqual(compact(), [[10,recent+2000,"pending"],[11,recent,"pending"],[90,recent+1000,"pending"],[92,recent,"completed"],[94,recent,"pending"]]);
  assert.equal(queue().find(row => row.aid === 11).last_run_id, null);

  const priorQueue = queue(), priorMeta = meta();
  await assert.rejects(invoke('{"100":' + recent + ','), /invalid PvE feed/);
  await assert.rejects(invoke('{"100":[]}'), /invalid PvE feed/);
  assert.deepEqual(queue(), priorQueue);
  assert.deepEqual(meta(), priorMeta);
  players.exec("CREATE TRIGGER stop_meta BEFORE UPDATE ON pve_profile_sync_meta BEGIN SELECT RAISE(ABORT,'forced rollback'); END");
  await assert.rejects(invoke('{"100":' + recent + '}'), /forced rollback/);
  assert.deepEqual(queue(), priorQueue);
  assert.deepEqual(meta(), priorMeta);
  players.exec("DROP TRIGGER stop_meta");
  players.prepare("INSERT INTO pve_profile_sync_lease VALUES(1,'already-running',?)").run(Date.now());
  await assert.rejects(invoke('{}'), /another PvE profile sync is active/);
  assert.equal(players.prepare("SELECT owner FROM pve_profile_sync_lease").get().owner, "already-running");
});
