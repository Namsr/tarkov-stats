import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createServer } from "node:http";
import test from "node:test";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import { DatabaseSync } from "node:sqlite";
import {
  classifyFeedEntry,
  createTimestampObjectParser,
  feedCacheSlot,
  normalizeUpdatedAt,
  remainingRunBudget,
  profileQueueSelector,
  profileRetryDayStart,
  snapshotTargetVersion,
  summarizeCoverage,
} from "../scripts/regular-profile-sync-core.mjs";

const execFileAsync = promisify(execFile);

// A missing clamp lets the feed ladder run out of retries and rethrow the 503 as
// FATAL, so the process exits non-zero before any assertion runs. Resolving with
// the exit code keeps the detection on the request count, which is the signal the
// regression actually moves.
async function runCollectorReportingExit(args, options) {
  try {
    const { stdout, stderr } = await execFileAsync(process.execPath, args, options);
    return { stdout, stderr, code: 0 };
  } catch (error) {
    return { stdout: error.stdout ?? "", stderr: error.stderr ?? "", code: error.code ?? 1 };
  }
}

test("shared queue deadline preserves a tighter mode budget and rejects invalid timestamps", () => {
  assert.equal(remainingRunBudget(100, undefined, 1000), 100);
  assert.equal(remainingRunBudget(100, "1050", 1000), 50);
  assert.equal(remainingRunBudget(100, "2000", 1000), 100);
  assert.equal(remainingRunBudget(100, "900", 1000), 0);
  assert.equal(remainingRunBudget(100, "1000", 1000), 0);
  assert.equal(remainingRunBudget(100, "1001", 1000), 1);
  assert.throws(() => remainingRunBudget(100, "invalid", 1000), /positive timestamp/);
});

test("updated feed parser streams aid-to-version objects across arbitrary chunks", () => {
  const json = '{"13134885":1720000000000,"42":"1720000001"}';
  const entries = [];
  const parser = createTimestampObjectParser((aid, version) => entries.push([aid, version]));
  for (const character of json) parser.append(character);
  parser.finish();
  assert.deepEqual(entries, [
    ["13134885", 1720000000000],
    ["42", "1720000001"],
  ]);
  assert.equal(normalizeUpdatedAt(entries[1][1]), 1720000001000);
  assert.equal(normalizeUpdatedAt(0), null);
});

test("regular sync 404 path records not_found without ban or player deletion", async () => {
  const source = await readFile(new URL("../scripts/sync-regular-profiles.mjs", import.meta.url), "utf8");
  assert.match(source, /response\.status === 404/);
  assert.match(source, /kind: "not_found"/);
  assert.doesNotMatch(source, /confirmBanned|DELETE FROM players\b/);
});

test("the first poll admits recent unknown accounts and newer tracked versions", () => {
  const version = Date.now() - 60_000;
  assert.equal(classifyFeedEntry(0, version), "updated");
  assert.equal(classifyFeedEntry(version, version), null);
  assert.equal(classifyFeedEntry(undefined, version), "new");
});

test("all modes admit delayed tracked versions, bound unknown discovery and preserve cutoffs", () => {
  const now = Date.now();
  const day = 24 * 60 * 60_000;
  assert.equal(classifyFeedEntry(undefined, now - day, now), "new");
  assert.equal(classifyFeedEntry(undefined, now - day - 1, now), null);
  assert.equal(classifyFeedEntry(0, now - day - 1, now), "updated");
  assert.equal(classifyFeedEntry(now - 10 * day, now - 3 * day, now), "updated");
  assert.equal(classifyFeedEntry(now - 3 * day, now - 3 * day, now), null);
  assert.equal(classifyFeedEntry(now - day, now - 3 * day, now), null);
  assert.equal(classifyFeedEntry(0, now + 1, now), null);
  assert.equal(classifyFeedEntry(0, now - 1, now, now), null);
  assert.equal(classifyFeedEntry(undefined, now + 1, now), null);
  assert.equal(classifyFeedEntry(undefined, now - 1, now, now), null);
  assert.equal(classifyFeedEntry(undefined, now, now, now), "new");
});

test("deferred profile retries change day at Moscow midnight", () => {
  const boundary = Date.parse("2026-10-18T00:00:00+03:00");
  assert.equal(profileRetryDayStart(boundary - 1), boundary - 86_400_000);
  assert.equal(profileRetryDayStart(boundary), boundary);
  assert.equal(profileRetryDayStart(boundary + 23 * 3_600_000), boundary);
});

test("updated feed cache key changes once per fifteen-minute slot", () => {
  assert.equal(feedCacheSlot(0), 0);
  assert.equal(feedCacheSlot(899_999), 0);
  assert.equal(feedCacheSlot(900_000), 1);
});

test("fresh versions get priority while old queued profiles and errors keep a share of processing", () => {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(`CREATE TABLE regular_profile_sync_queue (aid INTEGER PRIMARY KEY, feed_updated_at INTEGER,
      status TEXT, updated_at INTEGER, last_run_id TEXT);
      CREATE TABLE progression_snapshots (aid INTEGER, profile_updated_at INTEGER);
      INSERT INTO progression_snapshots VALUES (1, 10), (1, 20)`);
    const now = Date.now();
    const insert = db.prepare("INSERT INTO regular_profile_sync_queue VALUES (?, ?, ?, ?, NULL)");
    for (let aid = 1; aid <= 6; aid++) insert.run(aid, now - aid * 1000, "pending", now);
    insert.run(7, now - 30 * 86_400_000, "pending", 1);
    insert.run(8, now - 1000, "error", 2);
    const next = profileQueueSelector(db, `SELECT q.aid FROM regular_profile_sync_queue q
      WHERE q.status IN ('pending', 'error') AND COALESCE(q.last_run_id, '') <> ? ORDER BY q.aid`);
    const order = [];
    for (;;) {
      const row = next.get("run");
      if (!row) break;
      order.push(row.aid);
      db.prepare("UPDATE regular_profile_sync_queue SET last_run_id = 'run' WHERE aid = ?").run(row.aid);
    }
    assert.deepEqual(order, [1, 2, 3, 4, 7, 5, 6, 8]);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM regular_profile_sync_queue").get().n, 8);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n, 2);
  } finally { db.close(); }
});

test("queue selection streams its priority indexes instead of sorting the whole backlog for each profile", () => {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(`CREATE TABLE test_profile_sync_queue (aid INTEGER PRIMARY KEY, feed_updated_at INTEGER,
      status TEXT, updated_at INTEGER, last_run_id TEXT);
      CREATE INDEX idx_test_profile_sync_queue_status ON test_profile_sync_queue(status, aid)`);
    const now = Date.now();
    const insert = db.prepare("INSERT INTO test_profile_sync_queue VALUES (?, ?, 'pending', ?, NULL)");
    db.exec('BEGIN');
    for (let aid = 1; aid <= 10_000; aid++) insert.run(aid, now - aid, aid);
    insert.run(10_001, now - 30 * 86_400_000, 0);
    db.exec('COMMIT');
    const plans = [];
    const next = profileQueueSelector({
      exec: sql => db.exec(sql),
      prepare(sql) {
        plans.push(db.prepare('EXPLAIN QUERY PLAN ' + sql).all('run', now - 86_400_000));
        return db.prepare(sql);
      },
    }, `SELECT q.aid FROM test_profile_sync_queue q
      WHERE q.status IN ('pending', 'error') AND COALESCE(q.last_run_id, '') <> ? ORDER BY q.aid`);
    for (const [index, lane] of ['fresh', 'debt'].entries()) {
      const details = plans[index].map(row => row.detail).join('\n');
      assert.match(details, new RegExp('USING INDEX idx_test_profile_sync_queue_' + lane));
      assert.doesNotMatch(details, /TEMP B-TREE FOR ORDER BY/);
    }
    const order = [];
    for (let i = 0; i < 5; i++) {
      const row = next.get('run'); order.push(row.aid);
      db.prepare("UPDATE test_profile_sync_queue SET last_run_id = 'run' WHERE aid = ?").run(row.aid);
    }
    assert.deepEqual(order, [1, 2, 3, 4, 10_001]);
  } finally { db.close(); }
});

test("snapshot targets include player state and bootstrap missing legacy profiles", () => {
  assert.equal(snapshotTargetVersion(200, 100, null), 200);
  assert.equal(snapshotTargetVersion(100, 200, 50), 200);
  assert.equal(snapshotTargetVersion(0, 0, null), 1);
  assert.equal(snapshotTargetVersion(0, 0, 100), 0);
});

test("persistent queue can process unknown AIDs and retains 404 rows", async () => {
  const source = await readFile(new URL("../scripts/sync-regular-profiles.mjs", import.meta.url), "utf8");
  assert.doesNotMatch(source, /JOIN players p ON p\.aid = q\.aid/);
  assert.doesNotMatch(source, /NOT EXISTS \(SELECT 1 FROM players p WHERE p\.aid = regular_profile_sync_queue\.aid\)/);
  assert.match(source, /progression_sync\.progression_snapshots/);
  assert.match(source, /status IN \('pending', 'error'\)/);
});

test("collector fails clearly when progression schema is missing", async () => {
  const directory = await mkdtemp(join(tmpdir(), "regular-profile-sync-schema-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const db = new DatabaseSync(dbPath);
  const progressionDb = new DatabaseSync(progressionDbPath);
  db.exec("CREATE TABLE players (aid INTEGER PRIMARY KEY, profile_updated_at INTEGER DEFAULT 0)");
  db.close();
  progressionDb.close();
  try {
    await assert.rejects(execFileAsync(process.execPath, [
      "--experimental-sqlite",
      "scripts/sync-regular-profiles.mjs",
    ], {
      cwd: new URL("..", import.meta.url),
      env: {
        ...process.env,
        NODE_NO_WARNINGS: "1",
        SQLITE_PATH: dbPath,
        PROGRESSION_SQLITE_PATH: progressionDbPath,
        PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
      },
    }), (error) => {
      assert.match(error.stdout, /progression_snapshots is missing/);
      return true;
    });
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("collector bootstraps, admits new AIDs, deduplicates, retries, and resumes errors", async () => {
  const directory = await mkdtemp(join(tmpdir(), "regular-profile-sync-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const initial = Date.now() - 60_000;
  let feed = { 1: initial, 2: initial - 10_000, 10: initial - 25 * 3_600_000 };
  const calls = new Map();
  const orderedCalls = [];
  const failOnce = new Set();
  const failAlways = new Set();
  const staleResponses = new Map();
  let unchangedFeed = false;
  const apiDb = new DatabaseSync(dbPath);
  const progressionDb = new DatabaseSync(progressionDbPath);
  apiDb.exec(`
    CREATE TABLE players (aid INTEGER PRIMARY KEY, profile_updated_at INTEGER DEFAULT 0);
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    INSERT INTO players (aid, profile_updated_at) VALUES (1, 0);
  `);
  progressionDb.exec(`
    CREATE TABLE progression_snapshots (
      id INTEGER PRIMARY KEY,
      mode TEXT NOT NULL,
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      profile_updated_at INTEGER NOT NULL,
      UNIQUE(mode, cycle_id, aid, profile_updated_at)
    );
  `);

  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/profile/updated.json")) {
      if (unchangedFeed && request.headers['if-none-match'] === '"regular-feed"') return response.writeHead(304).end();
      response.setHeader('etag', '"regular-feed"');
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
    const { aid, expectedUpdatedAt } = JSON.parse(raw);
    calls.set(aid, (calls.get(aid) ?? 0) + 1);
    orderedCalls.push(aid);
    if (staleResponses.has(aid)) {
      response.writeHead(409, { "content-type": "application/json" }).end(JSON.stringify(staleResponses.get(aid)));
      return;
    }
    if (aid === 3) {
      response.writeHead(404).end();
      return;
    }
    if (aid === 25) return response.writeHead(400).end("permanent failure");
    if (failAlways.has(aid) || failOnce.delete(aid)) {
      response.writeHead(503).end("try later");
      return;
    }
    apiDb.prepare(`
      INSERT INTO players (aid, profile_updated_at) VALUES (?, ?)
      ON CONFLICT(aid) DO UPDATE SET profile_updated_at = excluded.profile_updated_at
    `).run(aid, expectedUpdatedAt);
    progressionDb.prepare(`
      INSERT OR IGNORE INTO progression_snapshots (mode, cycle_id, aid, profile_updated_at)
      VALUES ('regular', 'persistent', ?, ?)
    `).run(aid, expectedUpdatedAt);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ profileUpdatedAt: expectedUpdatedAt }));
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const run = (maxRetries = 0, preload = null, deadline = "") => execFileAsync(process.execPath, [
    ...(preload ? ["--import", pathToFileURL(preload).href] : []),
    "--experimental-sqlite",
    "scripts/sync-regular-profiles.mjs",
  ], {
    cwd: new URL("..", import.meta.url),
    env: {
      ...process.env,
      NODE_NO_WARNINGS: "1",
      SQLITE_PATH: dbPath,
      PROGRESSION_SQLITE_PATH: progressionDbPath,
      PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
      REGULAR_PROFILE_UPDATED_URL: `http://127.0.0.1:${port}/profile/updated.json`,
      REGULAR_PROFILE_SYNC_BASE_URL: `http://127.0.0.1:${port}`,
      REGULAR_PROFILE_SYNC_RPS: "20",
      REGULAR_PROFILE_SYNC_MAX_RETRIES: String(maxRetries),
      REGULAR_PROFILE_SYNC_MAX_RUN_MS: "3000000",
      PROFILE_QUEUE_DEADLINE_MS: deadline,
    },
  });

  try {
    await run();
    assert.equal(apiDb.prepare(
      "SELECT value FROM regular_profile_sync_meta WHERE key = 'feed_watermark'"
    ).get().value, String(initial));
    assert.deepEqual(apiDb.prepare(
      "SELECT aid, status FROM regular_profile_sync_queue ORDER BY aid"
    ).all().map((row) => ({ ...row })), [{ aid: 1, status: "completed" }, { aid: 2, status: "completed" }]);

    feed = { ...feed, 2: initial + 1_000 };
    await run();
    assert.equal(apiDb.prepare("SELECT profile_updated_at FROM players WHERE aid = 2").get().profile_updated_at, initial + 1_000);
    const callsAfterNewAid = calls.get(2);
    const { stdout: noAttemptStdout } = await run();
    assert.equal(calls.get(2), callsAfterNewAid);
    const noAttemptSummaryLine = noAttemptStdout.split(/\r?\n/).find((line) => line.includes(" SUMMARY "));
    assert.ok(noAttemptSummaryLine, "collector writes a no-attempt summary");
    const noAttemptSummary = JSON.parse(
      noAttemptSummaryLine.slice(noAttemptSummaryLine.indexOf(" SUMMARY ") + " SUMMARY ".length),
    );
    assert.equal(noAttemptSummary.attempted, 0);
    assert.equal(noAttemptSummary.coverageTotal, 2);
    assert.equal(noAttemptSummary.snapshotCurrent, 2);

    apiDb.prepare("UPDATE players SET profile_updated_at = ? WHERE aid = 1").run(initial + 500);
    await run();
    assert.equal(progressionDb.prepare(
      "SELECT MAX(profile_updated_at) AS version FROM progression_snapshots WHERE aid = 1"
    ).get().version, initial + 500);
    assert.equal(progressionDb.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = 1 AND profile_updated_at = ?").get(initial).n, 1,
      "saving a newer profile must preserve its existing historical snapshot");

    apiDb.prepare("INSERT INTO players (aid, profile_updated_at) VALUES (?, ?)").run(6, initial + 5_000);
    await run();
    assert.equal(calls.get(6), 1);
    assert.equal(progressionDb.prepare(
      "SELECT MAX(profile_updated_at) AS version FROM progression_snapshots WHERE aid = 6"
    ).get().version, initial + 5_000);

    apiDb.prepare("INSERT INTO players (aid, profile_updated_at) VALUES (?, ?)").run(7, 0);
    await run();
    assert.equal(calls.get(7), 1);
    assert.equal(progressionDb.prepare(
      "SELECT MAX(profile_updated_at) AS version FROM progression_snapshots WHERE aid = 7"
    ).get().version, 1);

    feed = { ...feed, 3: initial + 2_000 };
    await run();
    assert.equal(apiDb.prepare(
      "SELECT status FROM regular_profile_sync_queue WHERE aid = 3"
    ).get().status, "not_found");
    const callsAfter404 = calls.get(3);
    await run();
    assert.equal(calls.get(3), callsAfter404);

    failOnce.add(4);
    feed = { ...feed, 4: initial + 3_000 };
    await run(1);
    assert.equal(calls.get(4), 2);
    assert.equal(apiDb.prepare(
      "SELECT status FROM regular_profile_sync_queue WHERE aid = 4"
    ).get().status, "completed");

    failAlways.add(5);
    feed = { ...feed, 5: initial + 4_000 };
    await run(1);
    const exhausted = apiDb.prepare("SELECT status,attempts,http_status FROM regular_profile_sync_queue WHERE aid=5").get();
    assert.deepEqual({ ...exhausted }, { status: "error", attempts: 2, http_status: 503 });
    assert.equal(calls.get(5), 2);
    assert.equal(apiDb.prepare(
      "SELECT value FROM regular_profile_sync_meta WHERE key = 'last_errors'"
    ).get().value, "1");
    failAlways.delete(5);
    await run();
    assert.equal(apiDb.prepare(
      "SELECT status FROM regular_profile_sync_queue WHERE aid = 5"
    ).get().status, "completed");
    const preload = join(directory, "advance-clock.mjs");
    await writeFile(preload, `const originalFetch = globalThis.fetch;
      const realNow = Date.now; let offset = 0; Date.now = () => realNow() + offset;
      globalThis.fetch = async (...args) => {
        const response = await originalFetch(...args);
        if (args[1]?.method === "POST") offset += 60001;
        return response;
      };`);
    feed = { ...feed, 8: initial + 7_000, 9: initial + 8_000 };
    failAlways.add(8);
    orderedCalls.length = 0;
    const budgetRun = await run(0, preload, String(Date.now() + 30_000));
    assert.deepEqual(orderedCalls, [9]);
    assert.match(budgetRun.stdout, /"stopped":true/);
    assert.equal(apiDb.prepare("SELECT status FROM regular_profile_sync_queue WHERE aid = 8").get().status, "pending");
    orderedCalls.length = 0;
    await run();
    assert.deepEqual(orderedCalls, [8], "unfinished work resumes after the newest version was saved");
    failAlways.delete(8);
    const oldTarget = Date.now() - 30 * 86_400_000;
    const actual = oldTarget - 86_400_000;
    for (const aid of [11, 12]) {
      apiDb.prepare("INSERT INTO players VALUES (?, ?)").run(aid, actual);
      progressionDb.prepare("INSERT INTO progression_snapshots (mode,cycle_id,aid,profile_updated_at) VALUES ('regular','persistent',?,?)").run(aid, actual);
      apiDb.prepare(`INSERT INTO regular_profile_sync_queue (aid,feed_updated_at,status,updated_at)
        VALUES (?,?,'pending',?)`).run(aid, oldTarget, oldTarget);
    }
    staleResponses.set(11, { state: "stale", actualUpdatedAt: actual });
    staleResponses.set(12, { state: "busy" });
    const deferred = await run();
    assert.match(deferred.stdout, /"deferred":1/);
    assert.equal(apiDb.prepare("SELECT stale_version FROM regular_profile_sync_queue WHERE aid=11").get().stale_version, actual);
    assert.equal(apiDb.prepare("SELECT stale_version FROM regular_profile_sync_queue WHERE aid=12").get().stale_version, null);
    const attempts = calls.get(11);
    await run();
    assert.equal(calls.get(11), attempts, "an unavailable expired version is not fetched again");
    assert.equal(progressionDb.prepare("SELECT COUNT(*) n FROM progression_snapshots WHERE aid=11").get().n, 1, "history is preserved without fabricating the expected version");
    staleResponses.clear();
    unchangedFeed = true;
    apiDb.prepare("UPDATE regular_profile_sync_queue SET updated_at=0 WHERE aid=11").run();
    const retried = await run();
    assert.match(retried.stdout, /"feedHttpStatus":304/);
    assert.equal(calls.get(11), attempts + 1, "the next day retries an unchanged target even on feed 304");
    const recovered = apiDb.prepare("SELECT status,stale_version FROM regular_profile_sync_queue WHERE aid=11").get();
    assert.equal(recovered.status, "completed");
    assert.equal(recovered.stale_version, null, "a previously deferred target recovers without a new feed version");

    unchangedFeed = false;
    feed = { ...feed, 25: initial + 9_000 };
    await run(3);
    const permanent = apiDb.prepare("SELECT status, attempts, http_status FROM regular_profile_sync_queue WHERE aid=25").get();
    assert.deepEqual({ ...permanent }, { status: "error", attempts: 1, http_status: 400 });
    assert.equal(calls.get(25), 1);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    apiDb.close();
    progressionDb.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("VPS timers use hourly Moscow feed slots with a waiting index lock", async () => {
  const regularTimer = await readFile(new URL("../ops/systemd/tarkovstats-regular-profile-sync.timer", import.meta.url), "utf8");
  const indexTimer = await readFile(new URL("../ops/systemd/tarkovstats-player-index-sync.timer", import.meta.url), "utf8");
  const indexService = await readFile(new URL("../ops/systemd/tarkovstats-player-index-sync.service", import.meta.url), "utf8");
  assert.match(regularTimer, /Description=Hourly TarkovStats regular profile sync/);
  assert.match(regularTimer, /OnCalendar=\*-\*-\* \*:05:00 Europe\/Moscow/);
  assert.match(indexTimer, /OnCalendar=\*-\*-\* 00:00:00 Europe\/Moscow/);
  assert.doesNotMatch(regularTimer + indexTimer, /RandomizedDelaySec/);
  assert.match(indexService, /ExecStart=\/usr\/bin\/flock \/run\/tarkovstats-data-sync\.lock/);
  assert.doesNotMatch(indexService, /flock -n/);
});

test("coverage uses every tracked non-excluded regular profile", async () => {
  const source = await readFile(new URL("../scripts/sync-regular-profiles.mjs", import.meta.url), "utf8");
  assert.match(source, /WHERE e\.aid IS NULL/);
  assert.match(source, /snapshotMissing/);
  assert.match(source, /snapshotLagging/);
  assert.match(source, /snapshotCurrent/);
  assert.doesNotMatch(source, /const coverageTotal = feed\.trackedInFeed/);
});

test("regular no-attempt runs reuse the pre-processing coverage snapshot", async () => {
  const source = await readFile(new URL("../scripts/sync-regular-profiles.mjs", import.meta.url), "utf8");
  assert.match(source, /const \{ counters: feed, coverage: preProcessingCoverage \} = feedResult;/);
  assert.match(source, /processed\.attempted === 0 \? preProcessingCoverage : db\.prepare/);
});

test("coverage summary keeps exact unresolved counts below one hundred percent", () => {
  assert.deepEqual(summarizeCoverage(50_986, 50_985), {
    coverageTotal: 50_986,
    covered: 50_985,
    unresolved: 1,
    coveragePercent: 99.998,
  });
  assert.equal(summarizeCoverage(2_000_000, 1_999_999).coveragePercent, 99.9999);
  assert.equal(summarizeCoverage(50_986, 50_986).coveragePercent, 100);
});

test("conditional feed requests skip the body on 304 but keep serving the queue", async () => {
  const directory = await mkdtemp(join(tmpdir(), "regular-profile-sync-304-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const initial = Date.now() - 60_000;
  const feed = { 1: initial };
  const ETAG = '"test-regular-etag-1"';
  const seen = { conditional: 0, bodies: 0 };
  const syncCalls = [];
  const apiDb = new DatabaseSync(dbPath);
  const progressionDb = new DatabaseSync(progressionDbPath);
  apiDb.exec(`
    CREATE TABLE players (aid INTEGER PRIMARY KEY, profile_updated_at INTEGER DEFAULT 0);
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    INSERT INTO players (aid, profile_updated_at) VALUES (1, 0);
  `);
  progressionDb.exec(`
    CREATE TABLE progression_snapshots (
      id INTEGER PRIMARY KEY,
      mode TEXT NOT NULL,
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      profile_updated_at INTEGER NOT NULL,
      UNIQUE(mode, cycle_id, aid, profile_updated_at)
    );
  `);

  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/profile/updated.json")) {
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
    const { aid, expectedUpdatedAt } = JSON.parse(raw);
    syncCalls.push(aid);
    apiDb.prepare(`
      INSERT INTO players (aid, profile_updated_at) VALUES (?, ?)
      ON CONFLICT(aid) DO UPDATE SET profile_updated_at = excluded.profile_updated_at
    `).run(aid, expectedUpdatedAt);
    progressionDb.prepare(`
      INSERT OR IGNORE INTO progression_snapshots (mode, cycle_id, aid, profile_updated_at)
      VALUES ('regular', 'persistent', ?, ?)
    `).run(aid, expectedUpdatedAt);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ profileUpdatedAt: expectedUpdatedAt }));
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  const run = () => execFileAsync(process.execPath, [
    "--experimental-sqlite",
    "scripts/sync-regular-profiles.mjs",
  ], {
    cwd: new URL("..", import.meta.url),
    env: {
      ...process.env,
      NODE_NO_WARNINGS: "1",
      SQLITE_PATH: dbPath,
      PROGRESSION_SQLITE_PATH: progressionDbPath,
      PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
      REGULAR_PROFILE_UPDATED_URL: `http://127.0.0.1:${port}/profile/updated.json`,
      REGULAR_PROFILE_SYNC_BASE_URL: `http://127.0.0.1:${port}`,
      REGULAR_PROFILE_SYNC_RPS: "20",
      REGULAR_PROFILE_SYNC_MAX_RETRIES: "0",
    },
  });
  const summaryFrom = (stdout) => {
    const line = stdout.split(/\r?\n/).find((entry) => entry.includes(" SUMMARY "));
    assert.ok(line, "collector writes a summary");
    return JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
  };

  try {
    const first = summaryFrom((await run()).stdout);
    assert.equal(first.feedHttpStatus, 200);
    assert.equal(first.feedNotModified, false);
    assert.equal(first.missingFromFeed, 0);
    assert.equal(first.attempted, 1);
    assert.equal(first.completed, 1);
    assert.equal(
      apiDb.prepare("SELECT value FROM regular_profile_sync_meta WHERE key = 'feed_etag'").get().value,
      ETAG,
    );
    assert.equal(
      apiDb.prepare("SELECT value FROM regular_profile_sync_meta WHERE key = 'feed_source_url'").get().value,
      `http://127.0.0.1:${port}/profile/updated.json`,
    );
    const watermark = apiDb.prepare(
      "SELECT value FROM regular_profile_sync_meta WHERE key = 'feed_watermark'"
    ).get().value;
    const completedAt = apiDb.prepare(
      "SELECT updated_at FROM regular_profile_sync_queue WHERE aid = 1"
    ).get().updated_at;

    // Unchanged feed: the collector revalidates, skips the body, records the
    // 304 poll, and keeps the accepted watermark.
    const second = summaryFrom((await run()).stdout);
    assert.equal(seen.conditional, 1);
    assert.equal(seen.bodies, 1);
    assert.equal(second.feedNotModified, true);
    assert.equal(second.feedHttpStatus, 304);
    assert.equal(second.missingFromFeed, null, "304 does not measure feed membership");
    assert.equal(second.attempted, 0);
    assert.equal(second.maxFeedUpdatedAt, initial);
    assert.equal(
      apiDb.prepare("SELECT updated_at FROM regular_profile_sync_queue WHERE aid = 1").get().updated_at,
      completedAt,
      "no-change runs must not rewrite already-satisfied queue rows",
    );
    assert.equal(
      apiDb.prepare("SELECT value FROM regular_profile_sync_meta WHERE key = 'feed_watermark'").get().value,
      watermark,
    );
    assert.equal(
      apiDb.prepare("SELECT value FROM regular_profile_sync_meta WHERE key = 'last_feed_http_status'").get().value,
      "304",
    );

    // A snapshot gap is still detected and served while the feed is 304.
    progressionDb.prepare("DELETE FROM progression_snapshots WHERE aid = 1").run();
    syncCalls.length = 0;
    const third = summaryFrom((await run()).stdout);
    assert.equal(third.feedNotModified, true);
    assert.equal(third.feedHttpStatus, 304);
    assert.equal(third.missingFromFeed, null);
    assert.deepEqual(syncCalls, [1]);
    assert.equal(third.attempted, 1);
    assert.equal(third.completed, 1);

    // An existing validator belongs to the old admission policy. Reconsider
    // the same representation once so newly eligible unknown AIDs are found.
    feed[2] = initial - 1000;
    feed[1] = Date.now() + 86_400_000;
    apiDb.prepare("DELETE FROM regular_profile_sync_meta WHERE key = 'feed_policy'").run();
    const upgraded = summaryFrom((await run()).stdout);
    assert.equal(upgraded.feedHttpStatus, 200);
    assert.equal(seen.bodies, 2);
    assert.equal(upgraded.completed, 1);
    assert.equal(apiDb.prepare("SELECT feed_updated_at FROM regular_profile_sync_queue WHERE aid = 1").get().feed_updated_at, initial,
      "a future feed date must not reopen tracked profile repair work");
    assert.equal(apiDb.prepare("SELECT status FROM regular_profile_sync_queue WHERE aid = 2").get().status, "completed");
  } finally {
    await new Promise((resolve) => server.close(resolve));
    apiDb.close();
    progressionDb.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("feed source change resets stored validators", async () => {
  const source = await readFile(new URL("../scripts/sync-regular-profiles.mjs", import.meta.url), "utf8");
  assert.match(source, /feed_source_url/);
  assert.match(source, /feed_etag/);
  assert.match(source, /feed_last_modified/);
  assert.match(source, /if-none-match/);
  assert.match(source, /status === 304/);
  assert.match(source, /fetchTarkovJson/);
});

test("regular queue stops gracefully on its work budget without losing tasks", async () => {
  const source = await readFile(new URL("../scripts/sync-regular-profiles.mjs", import.meta.url), "utf8");
  // Budget knob mirrors PvE/Seasonal/Arena collectors; the default covers the
  // observed worst hourly catch-up (~15.5 min at 1 RPS) with margin, so normal
  // short runs never truncate.
  assert.match(source, /maxRunMs: envInteger\("REGULAR_PROFILE_SYNC_MAX_RUN_MS", 50 \* 60_000, 60_000, 24 \* 60 \* 60_000\)/);
  assert.match(source, /maxRunMs: config\.maxRunMs,/);
  assert.match(source, /const processed = await processQueue\(startedAt\);/);
  assert.match(source, /if \(Date\.now\(\) - startedAt >= config\.maxRunMs\) \{\s*stopping = true;\s*stopReason = "max_run_ms";\s*break;\s*\}/);
});

test("regular collector cuts the retry ladder when the run budget is spent", async () => {
  const directory = await mkdtemp(join(tmpdir(), "regular-profile-sync-budget-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const version = Date.now() - 60_000;
  const apiDb = new DatabaseSync(dbPath);
  const progressionDb = new DatabaseSync(progressionDbPath);
  apiDb.exec(`
    CREATE TABLE players (aid INTEGER PRIMARY KEY, profile_updated_at INTEGER DEFAULT 0);
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    INSERT INTO players (aid, profile_updated_at) VALUES (1, 0);
  `);
  progressionDb.exec(`
    CREATE TABLE progression_snapshots (
      id INTEGER PRIMARY KEY,
      mode TEXT NOT NULL,
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      profile_updated_at INTEGER NOT NULL,
      UNIQUE(mode, cycle_id, aid, profile_updated_at)
    );
  `);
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
    if (request.url?.startsWith("/profile/updated.json")) {
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify({ 1: version }));
    }
    if (request.url !== "/api/operator/profile-refresh/sync") return response.writeHead(404).end();
    let body = 0;
    for await (const chunk of request) body += chunk.length;
    assert.ok(body > 0, "the capture request carries the aid and expected version");
    attempts += 1;
    response.writeHead(503).end("try later");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  try {
    const { stdout } = await execFileAsync(process.execPath, [
      "--import", pathToFileURL(preload).href,
      "--experimental-sqlite",
      "scripts/sync-regular-profiles.mjs",
    ], {
      cwd: new URL("..", import.meta.url),
      env: {
        ...process.env,
        NODE_NO_WARNINGS: "1",
        SQLITE_PATH: dbPath,
        PROGRESSION_SQLITE_PATH: progressionDbPath,
        PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
        REGULAR_PROFILE_UPDATED_URL: `http://127.0.0.1:${port}/profile/updated.json`,
        REGULAR_PROFILE_SYNC_BASE_URL: `http://127.0.0.1:${port}`,
        REGULAR_PROFILE_SYNC_RPS: "20",
        REGULAR_PROFILE_SYNC_MAX_RETRIES: "3",
        REGULAR_PROFILE_SYNC_MAX_RUN_MS: "3000000",
        PROFILE_QUEUE_DEADLINE_MS: String(Date.now() + 10_000),
      },
    });
    assert.equal(attempts, 1, "the ladder must stop instead of sleeping past the run budget");
    const line = stdout.split(/\r?\n/).find((entry) => entry.includes(" SUMMARY "));
    assert.ok(line, "collector writes a summary");
    const summary = JSON.parse(line.slice(line.indexOf(" SUMMARY ") + " SUMMARY ".length));
    assert.equal(summary.stopped, true, "a spent budget ends the run instead of finishing the ladder");
    assert.equal(summary.stopReason, "max_run_ms", "a cut run names the reason, so it cannot read as a clean drain");
    assert.equal(summary.errors, 0, "a cut attempt is deferred, not failed; the row stays queued");
    assert.match(stdout, / RUN_CUT \{"stopReason":"max_run_ms","remainingMs":0,"phase":"\w+","aid":1,"attempt":1\}/);
    assert.equal(
      apiDb.prepare("SELECT status FROM regular_profile_sync_queue WHERE aid = 1").get().status,
      "pending",
      "the untouched profile stays queued for the next run",
    );
    assert.equal(apiDb.prepare("SELECT profile_updated_at FROM players WHERE aid = 1").get().profile_updated_at, 0);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    apiDb.close();
    progressionDb.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("regular feed ladder stops at the run budget instead of sleeping past it", async () => {
  const directory = await mkdtemp(join(tmpdir(), "regular-profile-sync-feed-budget-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const apiDb = new DatabaseSync(dbPath);
  const progressionDb = new DatabaseSync(progressionDbPath);
  apiDb.exec(`
    CREATE TABLE players (aid INTEGER PRIMARY KEY, profile_updated_at INTEGER DEFAULT 0);
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
  `);
  progressionDb.exec(`
    CREATE TABLE progression_snapshots (
      id INTEGER PRIMARY KEY,
      mode TEXT NOT NULL,
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      profile_updated_at INTEGER NOT NULL,
      UNIQUE(mode, cycle_id, aid, profile_updated_at)
    );
  `);
  const feedLog = join(directory, "feed.log");
  const waitLog = join(directory, "wait.log");
  await writeFile(waitLog, "");

  const startedAt = Date.now();
  try {
    const { stdout, code } = await runCollectorReportingExit([
      "--import", new URL("fixtures/feed-budget-clock.mjs", import.meta.url).href,
      "--experimental-sqlite",
      "scripts/sync-regular-profiles.mjs",
    ], {
      cwd: new URL("..", import.meta.url),
      env: {
        ...process.env,
        NODE_NO_WARNINGS: "1",
        SQLITE_PATH: dbPath,
        PROGRESSION_SQLITE_PATH: progressionDbPath,
        PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
        REGULAR_PROFILE_UPDATED_URL: "http://127.0.0.1:9/profile/updated.json",
        REGULAR_PROFILE_SYNC_BASE_URL: "http://127.0.0.1:9",
        REGULAR_PROFILE_SYNC_MAX_RETRIES: "3",
        REGULAR_PROFILE_SYNC_MAX_RUN_MS: "3000000",
        PROFILE_QUEUE_DEADLINE_MS: String(startedAt + 700),
        PROFILE_TEST_FEED_LOG: feedLog,
        PROFILE_TEST_WAIT_LOG: waitLog,
      },
    });
    const feedRequests = (await readFile(feedLog, "utf8").catch(() => "")).split("\n").filter(Boolean).length;
    assert.equal(feedRequests, 1, "the feed ladder must stop instead of sleeping past the run budget");
    assert.equal(code, 0, "a spent budget is a cut run, not a collector failure");
    assert.doesNotMatch(stdout, / FATAL /, "a spent budget is a cut run, not a collector failure");
    assert.equal(await readFile(waitLog, "utf8"), "",
      "the feed ladder must refuse retry waits that exceed its remaining budget");
    const cut = stdout.split(/\r?\n/).find((entry) => entry.includes(" RUN_CUT "));
    assert.ok(cut, "the cut is logged");
    const fields = JSON.parse(cut.slice(cut.indexOf(" RUN_CUT ") + " RUN_CUT ".length));
    assert.equal(fields.stopReason, "max_run_ms");
    assert.equal(fields.phase, "feed");
    assert.ok(fields.remainingMs < 1_000, "the log reports the budget the ladder gave up on");
    assert.equal(
      apiDb.prepare("SELECT COUNT(*) AS n FROM regular_profile_sync_queue").get().n,
      0,
      "a feed that was never admitted queues nothing",
    );
  } finally {
    apiDb.close();
    progressionDb.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("regular rate-limit wait is clamped to the run budget", async () => {
  const directory = await mkdtemp(join(tmpdir(), "regular-profile-sync-rate-limit-"));
  const dbPath = join(directory, "players.db");
  const progressionDbPath = join(directory, "progression.db");
  const version = Date.now() - 60_000;
  const apiDb = new DatabaseSync(dbPath);
  const progressionDb = new DatabaseSync(progressionDbPath);
  apiDb.exec(`
    CREATE TABLE players (aid INTEGER PRIMARY KEY, profile_updated_at INTEGER DEFAULT 0);
    CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY);
    INSERT INTO players (aid) VALUES (1), (2);
  `);
  progressionDb.exec(`
    CREATE TABLE progression_snapshots (
      id INTEGER PRIMARY KEY,
      mode TEXT NOT NULL,
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      profile_updated_at INTEGER NOT NULL,
      UNIQUE(mode, cycle_id, aid, profile_updated_at)
    );
  `);
  // 0.1 RPS is the configured floor: the second profile's rate-limit wait is
  // 10s, which no longer fits in the ~1.2s left of the run budget. The wait has
  // to be clamped, otherwise the collector keeps sleeping a full spacing after
  // the deadline and the unfixed run ends ~10s past it.
  const syncCalls = [];
  const server = createServer(async (request, response) => {
    if (request.url?.startsWith("/profile/updated.json")) {
      response.setHeader("content-type", "application/json");
      return response.end(JSON.stringify({ 1: version, 2: version + 1_000 }));
    }
    if (request.url !== "/api/operator/profile-refresh/sync") return response.writeHead(404).end();
    let raw = "";
    for await (const chunk of request) raw += chunk;
    const { aid, expectedUpdatedAt } = JSON.parse(raw);
    syncCalls.push(aid);
    progressionDb.prepare(`INSERT OR IGNORE INTO progression_snapshots
      (mode, cycle_id, aid, profile_updated_at) VALUES ('regular', 'persistent', ?, ?)`)
      .run(aid, expectedUpdatedAt);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ profileUpdatedAt: expectedUpdatedAt }));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  try {
    const { stdout } = await execFileAsync(process.execPath, [
      // Start the queue budget in the child. Waiting for the OS to schedule
      // Node under CI load must not consume the collector's 1.2 second budget.
      "--import", "data:text/javascript,process.env.PROFILE_QUEUE_DEADLINE_MS=String(Date.now()+1_200)",
      "--experimental-sqlite",
      "scripts/sync-regular-profiles.mjs",
    ], {
      cwd: new URL("..", import.meta.url),
      env: {
        ...process.env,
        NODE_NO_WARNINGS: "1",
        SQLITE_PATH: dbPath,
        PROGRESSION_SQLITE_PATH: progressionDbPath,
        PROFILE_REFRESH_SECRET: "test-secret-that-is-at-least-32-characters",
        REGULAR_PROFILE_UPDATED_URL: `http://127.0.0.1:${port}/profile/updated.json`,
        REGULAR_PROFILE_SYNC_BASE_URL: `http://127.0.0.1:${port}`,
        REGULAR_PROFILE_SYNC_RPS: "0.1",
        REGULAR_PROFILE_SYNC_MAX_RUN_MS: "3000000",
      },
    });
    assert.deepEqual(syncCalls, [2], "the newest profile is saved before the older profile's spacing no longer fits");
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
    // A clamped timer can resume one millisecond before the wall-clock deadline.
    // The summary, elapsed bound and pending second profile still prove the cut.
    assert.match(stdout, / RUN_CUT \{"stopReason":"max_run_ms","remainingMs":[01],"phase":"rate_limit","aid":1,"attempt":1\}/);
    assert.equal(
      apiDb.prepare("SELECT status FROM regular_profile_sync_queue WHERE aid = 1").get().status,
      "pending",
      "the unclaimed profile stays queued for the next run",
    );
  } finally {
    await new Promise((resolve) => server.close(resolve));
    apiDb.close();
    progressionDb.close();
    await rm(directory, { recursive: true, force: true });
  }
});

test("native Regular feed preserves mode-specific backfill, stale deferral and SQLite rollback", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary) return t.skip("RUST_BACKEND_TEST_BINARY not provided");
  const dir=await mkdtemp(join(tmpdir(),"rust-regular-feed-"));
  const file=join(dir,"players #?.db"), progression=join(dir,"progression #?.db");
  const db=new DatabaseSync(file), history=new DatabaseSync(progression);
  const recent=Math.floor(Date.now()/1000)*1000-60_000, aged=recent-2*86_400_000;
  const invoke=async(input)=>{
    const run=execFileAsync(binary,["reconcile-regular-profile-feed",file,progression,"--from-stdin"],{
      timeout:8000,env:{...process.env,PATH:""},
    });
    run.child.stdin.on("error",()=>{});
    run.child.stdin.end(input);
    return JSON.parse((await run).stdout);
  };
  try {
    db.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,profile_updated_at INTEGER); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    history.exec("CREATE TABLE progression_snapshots(mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER)");
    assert.equal((await invoke("{}")).queuedVersions,0);
    const add=db.prepare("INSERT INTO players VALUES(?,?)");
    for(const [aid,version] of [[301,recent],[302,0],[303,recent],[304,recent],[306,recent],[309,aged],[310,recent]]) add.run(aid,version);
    db.exec("INSERT INTO excluded_players VALUES(306)");
    const saved=history.prepare("INSERT INTO progression_snapshots VALUES(?,'persistent',?,?)");
    saved.run("regular",303,recent);
    saved.run("pve",302,recent);
    saved.run("regular",309,aged-1000);
    saved.run("regular",310,recent);
    const queue=db.prepare("INSERT INTO regular_profile_sync_queue(aid,feed_updated_at,status,attempts,http_status,error,stale_version,last_run_id,updated_at) VALUES(?,?,?,?,409,'existing',?,'old',?)");
    queue.run(301,recent,"error",3,recent-1000,Date.now());
    queue.run(304,recent,"completed",2,null,Date.now());
    queue.run(305,recent,"error",3,recent-1000,1);
    queue.run(306,recent,"pending",0,null,Date.now());
    queue.run(310,recent,"error",1,recent-1000,Date.now());
    db.exec("INSERT INTO regular_profile_sync_meta VALUES('feed_source_url','https://players.tarkov.dev/profile/updated.json'),('feed_policy','tracked-versions-v2'),('feed_etag','\"previous\"')");
    const feed=JSON.stringify({301:recent,303:recent,306:recent,307:String(recent/1000),308:aged,309:aged});
    const result=await invoke(feed);
    assert.equal(result.regularPlayers,6);
    assert.equal(result.trackedExcluded,1);
    assert.equal(result.bootstrapping,true);
    assert.equal(result.oldUnknownIgnored,1);
    assert.equal(result.queuedVersions,4);
    assert.equal(result.queuedNewProfiles,1);
    assert.equal(result.queuedUpdatedProfiles,3);
    const rows=()=>db.prepare("SELECT aid,feed_updated_at,status,attempts,stale_version FROM regular_profile_sync_queue ORDER BY aid").all().map(row=>Object.values(row));
    assert.deepEqual(rows(),[[301,recent,"error",3,recent-1000],[302,1,"pending",0,null],[304,recent,"pending",0,null],
      [305,recent,"error",3,null],[307,recent,"pending",0,null],[309,aged,"pending",0,null],[310,recent,"completed",1,null]]);
    assert.equal(db.prepare("SELECT value FROM regular_profile_sync_meta WHERE key='feed_etag'").get(),undefined);
    assert.equal(db.prepare("SELECT value FROM regular_profile_sync_meta WHERE key='feed_watermark'").get().value,String(recent));
    const bumped=await invoke(JSON.stringify({301:recent+2000}));
    assert.equal(bumped.bootstrapping,false);
    assert.deepEqual(rows().find(row=>row[0]===301),[301,recent+2000,"pending",0,null]);

    const before=rows(), currentMeta=()=>db.prepare("SELECT * FROM regular_profile_sync_meta ORDER BY key").all();
    const meta=currentMeta();
    await assert.rejects(invoke('{"399":'+recent+','),/invalid Regular feed/);
    db.exec("CREATE TRIGGER halt_regular_feed BEFORE UPDATE ON regular_profile_sync_meta BEGIN SELECT RAISE(ABORT,'forced atomic rollback'); END");
    await assert.rejects(invoke('{"399":'+recent+'}'),/forced atomic rollback/);
    assert.deepEqual(rows(),before);
    assert.deepEqual(currentMeta(),meta);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM regular_profile_sync_lease").get().n,0);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM sqlite_schema WHERE name='pve_profile_sync_queue'").get().n,0);
  } finally {db.close();history.close();await rm(dir,{recursive:true,force:true});}
});
