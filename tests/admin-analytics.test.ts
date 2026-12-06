/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- Node's direct TypeScript runner requires explicit .ts imports.
import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, statSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { createAnalyticsStore } from "../lib/admin/analytics-db.ts";
import { calendarRange } from "../lib/admin/analytics-calendar.ts";
import { archiveAnalyticsBatch, readCalendarReport } from "../lib/admin/analytics-rollup.ts";

const DAY = 86_400_000;

test("calendar periods use complete Moscow weeks and months", () => {
  const now = Date.parse("2026-02-01T22:30:00Z");
  assert.deepEqual(calendarRange("last-week", now), {
    from: Date.parse("2026-01-25T21:00:00Z"), to: Date.parse("2026-02-01T21:00:00Z"),
  });
  assert.deepEqual(calendarRange("last-month", now), {
    from: Date.parse("2025-12-31T21:00:00Z"), to: Date.parse("2026-01-31T21:00:00Z"),
  });
  assert.deepEqual(calendarRange("this-week", now), { from: Date.parse("2026-02-01T21:00:00Z"), to: now });
});

test("archiving conserves calendar totals and deduplicates visitors across days and domains", (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  const store = createAnalyticsStore(db);
  const now = Date.parse("2026-12-03T11:00:00Z");
  const online = "tarkovstats.online";
  const ru = "tarkovstats.ru";
  for (const [daysAgo, host, outcome, status, latencyMs] of [
    [6, online, "success", 200, 20], [5, online, "not_found", 404, 5],
    [5, online, "rate_limited", 429, 5], [5, online, "error", 503, 5],
    [5, ru, "success", 200, 1500], [1, ru, "success", 200, 30],
  ]) {
    store.record({ occurredAt: now - daysAgo * DAY, operation: "player_profile", host, outcome, status, latencyMs });
  }
  for (const [daysAgo, host, visitorId] of [[6, online, "a"], [6, online, "a"], [5, online, "a"], [5, ru, "a"], [5, ru, "b"], [1, ru, "a"]]) {
    store.recordPageview({ occurredAt: now - daysAgo * DAY, path: "/", host, visitorId });
  }
  const before = ["last-week", "this-week"].flatMap((period) =>
    [online, ru, "all"].map((host) => readCalendarReport(db, period, host, now)));
  assert.equal(before[2].visitors, 2);
  assert.equal(before[2].days.reduce((sum, day) => sum + day.pageviews, 0), 5);
  assert.equal(before[2].days.reduce((sum, day) => sum + day.errors, 0), 2);
  for (let i = 0; i < 6; i++) archiveAnalyticsBatch(db, now, 1);
  assert.deepEqual(archiveAnalyticsBatch(db, now, 1), { requests: 0, pageviews: 0 });
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM request_events").get().n, 3);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM page_views").get().n, 1);
  const after = ["last-week", "this-week"].flatMap((period) =>
    [online, ru, "all"].map((host) => readCalendarReport(db, period, host, now)));
  assert.deepEqual(after, before);
  assert.equal(archiveAnalyticsBatch(db, now + 15 * DAY).requests, 3);
  assert.equal(readCalendarReport(db, "last-month", "all", now + 32 * DAY).days
    .reduce((sum, day) => sum + day.requests, 0), 1);
});

test("an archive failure rolls back totals and both source event tables", (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  const store = createAnalyticsStore(db);
  const now = Date.parse("2026-12-03T11:00:00Z");
  store.record({ occurredAt: now - 7 * DAY, operation: "player_profile", outcome: "success", status: 200, latencyMs: 1 });
  store.recordPageview({ occurredAt: now - 7 * DAY, path: "/", visitorId: "a" });
  db.exec("CREATE TRIGGER reject_archive BEFORE INSERT ON analytics_visitor_days BEGIN SELECT RAISE(ABORT, 'fixture failure'); END");
  assert.throws(() => archiveAnalyticsBatch(db, now), /fixture failure/);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM request_events").get().n, 1);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM page_views").get().n, 1);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM analytics_request_days").get().n, 0);
  db.exec("DROP TRIGGER reject_archive");
  assert.deepEqual(archiveAnalyticsBatch(db, now), { requests: 1, pageviews: 1 });
});

test("compaction returns file space and preserves the verified calendar report", (t) => {
  const directory = mkdtempSync(join(tmpdir(), "analytics-compact-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const source = join(directory, "source.db");
  const output = join(directory, "compact.db");
  const db = new DatabaseSync(source);
  const store = createAnalyticsStore(db);
  const now = Date.parse("2026-12-03T11:00:00Z");
  db.exec("BEGIN");
  for (let i = 0; i < 2048; i++) {
    store.record({ occurredAt: now - 5 * DAY, operation: "player_profile", host: "tarkovstats.online",
      outcome: "success", status: 200, latencyMs: 1, nickname: String(i).repeat(100) });
  }
  db.exec("COMMIT");
  const expected = readCalendarReport(db, "last-week", "all", now);
  archiveAnalyticsBatch(db, now, 2048);
  db.close();
  const sourceSize = statSync(source).size;
  const result = spawnSync(process.execPath, ["--experimental-sqlite", "scripts/compact-admin-analytics.mjs",
    "--offline-source", source, "--output", output], { encoding: "utf8", timeout: 8000 });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(statSync(source).size, sourceSize);
  assert.ok(statSync(output).size < sourceSize / 2);
  const compact = new DatabaseSync(output);
  try {
    assert.deepEqual(readCalendarReport(compact, "last-week", "all", now), expected);
    assert.equal(compact.prepare("PRAGMA auto_vacuum").get().auto_vacuum, 2);
  } finally {
    compact.close();
  }
});

test("cold analytics storage fails soft without a long HTTP stall under an exclusive lock", () => {
  const directory = mkdtempSync(join(tmpdir(), "analytics-busy-"));
  const file = join(directory, "admin.db");
  const setup = new DatabaseSync(file);
  createAnalyticsStore(setup); setup.close();
  const locker = new DatabaseSync(file);
  locker.exec("BEGIN EXCLUSIVE");
  try {
    const result = spawnSync(process.execPath, [
      "--experimental-strip-types", "--experimental-sqlite", "--input-type=module", "-e",
      `const { getAnalyticsStore } = await import('./lib/admin/analytics-db.ts');
       const started = performance.now(); const store = await getAnalyticsStore();
       console.log(JSON.stringify({ unavailable: store === null, elapsedMs: performance.now() - started }));`,
    ], { cwd: process.cwd(), encoding: "utf8", timeout: 8_000,
      env: { ...process.env, NODE_NO_WARNINGS: "1", ADMIN_ANALYTICS_SQLITE_PATH: file } });
    assert.equal(result.status, 0, result.stderr || String(result.error));
    const report = JSON.parse(result.stdout.trim());
    assert.equal(report.unavailable, true);
    assert.ok(report.elapsedMs < 1_500, `analytics blocked for ${report.elapsedMs}ms`);
  } finally {
    locker.exec("ROLLBACK"); locker.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

test("batched timing queries preserve nearest ranks, zeroes, null phases, failures and domain bounds", (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  const store = createAnalyticsStore(db); const now = 50 * DAY;
  const events = [];
  for (let i = 0; i < 211; i++) {
    const event = { occurredAt: now - i * 5000, host: i % 3 ? "tarkovstats.ru" : "tarkovstats.online",
      operation: i % 7 ? "player_profile" : "risk_evaluation", mode: i % 2 ? "regular" : "arena",
      outcome: i % 5 ? "success" : "error", status: i % 5 ? 200 : 503,
      latencyMs: i % 17, profileMs: i % 3 ? i % 11 : null, queueMs: i % 4 ? i % 13 : null };
    store.record(event); events.push(event);
  }
  const ranks = (values) => {
    const sorted = values.toSorted((a, b) => a - b);
    return [0.5, 0.95, 0.99].map((fraction) => sorted.length ? sorted[Math.ceil(sorted.length * fraction) - 1] : null);
  };
  for (const domain of ["all", "tarkovstats.ru", "tarkovstats.online"]) for (const period of ["15m", "7d"]) {
    const eligible = events.filter((e) => e.occurredAt < now && e.occurredAt >= now - (period === "15m" ? 900000 : 7 * DAY)
      && (domain === "all" || e.host === domain));
    const report = store.summary(period, domain, now);
    assert.deepEqual([report.health.p50Ms, report.health.p95Ms, report.health.p99Ms],
      ranks(eligible.filter((e) => e.operation !== "risk_evaluation" && e.outcome === "success").map((e) => e.latencyMs)));
    for (const operation of report.health.operations) {
      const population = eligible.filter((e) => e.operation === operation.operation && e.mode === operation.mode);
      assert.deepEqual([operation.allLatencyMs.p50, operation.allLatencyMs.p95, operation.allLatencyMs.p99], ranks(population.map((e) => e.latencyMs)));
      assert.equal(operation.allLatencyMs.max, Math.max(...population.map((e) => e.latencyMs)));
      for (const [outcome, phases] of [["success", operation.phases], ["error", operation.failurePhases]]) {
        for (const [phase, key] of [["profile", "profileMs"], ["queue", "queueMs"]]) {
          const values = population.filter((e) => e.outcome === outcome && e[key] != null).map((e) => e[key]);
          const actual = phases.find((p) => p.phase === phase);
          if (!values.length) assert.equal(actual, undefined);
          else { assert.equal(actual.samples, values.length); assert.deepEqual([actual.p50Ms, actual.p95Ms, actual.p99Ms], ranks(values)); }
        }
      }
    }
  }
  const plan = db.prepare("EXPLAIN QUERY PLAN SELECT latency_ms FROM request_events WHERE operation=? AND mode=? AND occurred_at>=? AND occurred_at<?")
    .all("player_profile", "arena", now - 7 * DAY, now).map((row) => row.detail).join(" ");
  assert.match(plan, /idx_request_events_operation_mode_time/);
});

// A failed initialization caches its `null` for the life of the process unless the
// promise is cleared, so the probe runs in a child process with a controlled clock.
function runInitializationProbe(source: string) {
  const directory = mkdtempSync(join(tmpdir(), "analytics-init-"));
  try {
    const result = spawnSync(process.execPath, ["--experimental-strip-types", "--input-type=module", "-e", `
      import assert from "node:assert/strict";
      import { mkdirSync, rmSync } from "node:fs";
      import { dirname } from "node:path";
      import { DatabaseSync } from "node:sqlite";
      import { getAnalyticsStore } from ${JSON.stringify(new URL("../lib/admin/analytics-db.ts", import.meta.url).href)};
      const errors = [];
      console.warn = (message) => errors.push(message);
      let now = Date.now();
      Date.now = () => now;
      ${source}
    `], {
      encoding: "utf8",
      timeout: 20_000,
      env: { ...process.env, ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "nested", "admin-analytics.db") },
    });
    assert.equal(result.status, 0, result.error?.message ?? result.stderr);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test("a failed analytics open is retried after the cooldown instead of staying unavailable", () => {
  runInitializationProbe(`
    const file = process.env.ADMIN_ANALYTICS_SQLITE_PATH;
    // The parent directory does not exist yet, so the first open cannot succeed.
    assert.equal(await getAnalyticsStore(), null);
    assert.match(errors[0], /admin analytics unavailable/);
    mkdirSync(dirname(file), { recursive: true });
    assert.equal(await getAnalyticsStore(), null, "requests during the cooldown must not retry");
    assert.equal(errors.length, 1, "the failure is reported once per process");
    now += 30_000;
    const [first, second] = await Promise.all([getAnalyticsStore(), getAnalyticsStore()]);
    assert.ok(first, "analytics must recover without restarting the process");
    assert.equal(first, second, "the recovered store is shared");
    first.record({ occurredAt: now - 1_000, operation: "player_profile", aid: 42, outcome: "success", status: 200, latencyMs: 3 });
    assert.equal((await getAnalyticsStore()).summary("24h", "all", now).health.requests, 1);
  `);
});

test("a failed analytics open closes its handle and recovers the schema on retry", () => {
  runInitializationProbe(`
    const file = process.env.ADMIN_ANALYTICS_SQLITE_PATH;
    mkdirSync(dirname(file), { recursive: true });
    const exec = DatabaseSync.prototype.exec;
    let failedDb;
    DatabaseSync.prototype.exec = function(sql) {
      if (!failedDb) {
        failedDb = this;
        exec.call(this, "PRAGMA max_page_count = 1");
      }
      return exec.call(this, sql);
    };
    assert.equal(await getAnalyticsStore(), null);
    DatabaseSync.prototype.exec = exec;
    assert.match(errors[0], /database or disk is full/);
    assert.throws(() => failedDb.prepare("SELECT 1"), /not open|closed/i, "the failed handle must be closed");
    rmSync(file);
    now += 30_000;
    const store = await getAnalyticsStore();
    assert.ok(store, "schema initialization must recover after the failure");
    store.record({ occurredAt: now - 1_000, operation: "player_search", aid: 7, outcome: "success", status: 200, latencyMs: 2 });
    assert.equal(store.summary("24h", "all", now).health.requests, 1);
    assert.equal(errors.length, 1);
  `);
});

test("analytics store retains only anonymous request/account facts and aggregates periods", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 200 * DAY;
  store.record({ occurredAt: now - 1_000, host: "tarkovstats.ru", operation: "player_profile", aid: 42, nickname: "Bear", mode: "regular", cycleId: "persistent", outcome: "success", status: 200, force: true, source: "upstream", cache: "miss", latencyMs: 12.6, profileMs: 8, baselineMs: 2, metadataMs: 1, masteryMs: 4, cohortMs: 3, storeReadMs: 1, storeWriteMs: 2 });
  store.record({ occurredAt: now - 900, host: "tarkovstats.ru", operation: "player_search", aid: 42, nickname: "Bear", outcome: "success", status: 200, source: "index", latencyMs: 2 });
  store.record({ occurredAt: now - 2_000, host: "tarkovstats.online", operation: "average", outcome: "error", status: 503, latencyMs: 100 });
  store.record({ occurredAt: now - 8 * DAY, host: "tarkovstats.ru", operation: "player_profile", aid: 99, outcome: "success", status: 200, latencyMs: 1 });

  const summary = store.summary("7d", "all", now);
  assert.equal(summary.accountRequests, 1);
  assert.equal(summary.errors, 1);
  assert.equal(summary.health.p50Ms, 2);
  assert.equal(summary.health.p95Ms, 13);
  assert.equal(summary.health.p99Ms, 13);
  assert.equal(summary.health.status, "incident");
  assert.equal(summary.health.activeIssueCount, 1);
  assert.equal(summary.health.recentIssueCount, 1);
  assert.deepEqual(summary.health.issues.map((issue) => [issue.stage, issue.code, issue.active]), [["application", "average_error_503", true]]);
  assert.deepEqual(summary.health.operations.map((operation) => [operation.operation, operation.p99Ms]), [["average", null], ["player_profile", 13], ["player_search", 2]]);
  assert.deepEqual(summary.health.operations.find((operation) => operation.operation === "player_profile")?.variants,
    [{ source: "upstream", cache: "miss", force: true, requests: 1, p50Ms: 13, p95Ms: 13, p99Ms: 13 }]);
  assert.deepEqual(summary.health.operations.find((operation) => operation.operation === "player_profile")?.phases,
    [
      { phase: "profile", samples: 1, p50Ms: 8, p95Ms: 8, p99Ms: 8 },
      { phase: "baseline", samples: 1, p50Ms: 2, p95Ms: 2, p99Ms: 2 },
      { phase: "metadata", samples: 1, p50Ms: 1, p95Ms: 1, p99Ms: 1 },
      { phase: "mastery", samples: 1, p50Ms: 4, p95Ms: 4, p99Ms: 4 },
      { phase: "cohort", samples: 1, p50Ms: 3, p95Ms: 3, p99Ms: 3 },
      { phase: "store_read", samples: 1, p50Ms: 1, p95Ms: 1, p99Ms: 1 },
      { phase: "store_write", samples: 1, p50Ms: 2, p95Ms: 2, p99Ms: 2 },
    ]);
  assert.equal(summary.health.series.reduce((total, point) => total + point.requests, 0), 3);
  assert.equal(summary.freshness.lastProfileRequestAt, now - 1_000);
  assert.deepEqual(store.healthSignal("all", now), {
    status: "incident", activeIssueCount: 1, firstSeenAt: now - 2_000, lastSeenAt: now - 2_000,
  });

  const columns = db.prepare("PRAGMA table_info(request_events)").all().map((row) => row.name);
  assert.equal(columns.includes("ip"), false);
  assert.equal(columns.includes("email"), false);
  assert.equal(columns.includes("user_sub"), false);
  assert.equal(columns.includes("search_text"), false);
  assert.equal(columns.includes("failure_stage"), true);
  assert.equal(columns.includes("error_code"), true);
  for (const name of ["profile_ms", "baseline_ms", "metadata_ms", "mastery_ms", "cohort_ms", "store_read_ms", "store_write_ms"]) {
    assert.equal(columns.includes(name), true);
  }
  assert.deepEqual({ ...db.prepare(`SELECT profile_ms, baseline_ms, metadata_ms, mastery_ms, cohort_ms,
    store_read_ms, store_write_ms FROM request_events WHERE operation = 'player_profile' AND aid = 42`).get() },
  { profile_ms: 8, baseline_ms: 2, metadata_ms: 1, mastery_ms: 4, cohort_ms: 3, store_read_ms: 1, store_write_ms: 2 });
});

test("15 minute analytics period excludes older events", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 275 * DAY;
  store.record({ occurredAt: now - 14 * 60_000, operation: "average", outcome: "success", status: 200, latencyMs: 1 });
  store.record({ occurredAt: now - 16 * 60_000, operation: "average", outcome: "success", status: 200, latencyMs: 2 });
  assert.equal(store.summary("15m", "all", now).health.requests, 1);
});

test("API health excludes background risk history while preserving its diagnostics", () => {
  const db = new DatabaseSync(":memory:");
  try {
    const store = createAnalyticsStore(db);
    const now = 275 * DAY;
    const host = "tarkovstats.ru";
    store.record({ occurredAt: now - 30, host, operation: "player_profile", mode: "regular", outcome: "success", status: 200, latencyMs: 11, cache: "hit" });
    store.record({ occurredAt: now - 20, host, operation: "average", mode: "pve", outcome: "error", status: 503, latencyMs: 100 });
    store.record({ occurredAt: now - 10, host, operation: "risk_evaluation", mode: "regular", outcome: "success", status: 200, latencyMs: 18000, queueMs: 12000, achievementsMs: 5900, storeOpenMs: 3 });
    store.record({ occurredAt: now - 5, host, operation: "risk_evaluation", mode: "seasonal", outcome: "error", status: 503, latencyMs: 60000 });
    for (const domain of ["all", host]) {
      const summary = store.summary("24h", domain, now);
      assert.equal(summary.health.requests, 2);
      assert.equal(summary.health.success, 1);
      assert.equal(summary.health.serverErrors, 1);
      assert.equal(summary.errors, 1);
      assert.equal(summary.health.p95Ms, 11);
      assert.equal(summary.health.p99Ms, 11);
      assert.equal(summary.health.activeIssueCount, 1);
      assert.equal(summary.health.recentIssueCount, 1);
      assert.deepEqual(summary.health.issues.map((issue) => issue.operation), ["average"]);
      assert.equal(summary.health.series.reduce((n, point) => n + point.requests, 0), 2);
      assert.equal(Math.max(...summary.health.series.map((point) => point.maxMs ?? 0)), 100);
      assert.equal(summary.freshness.lastEventAt, now - 20);
      const risk = summary.health.operations.find((op) => op.operation === "risk_evaluation" && op.mode === "regular");
      assert.equal(risk.p95Ms, 18000);
      assert.deepEqual(risk.phases.map((phase) => [phase.phase, phase.p95Ms]), [["queue", 12000], ["achievements", 5900], ["store_open", 3]]);
      assert.equal(summary.health.operations.find((op) => op.mode === "seasonal").serverErrors, 1);
    }
    db.exec("DELETE FROM request_events WHERE operation != 'risk_evaluation'");
    const empty = store.summary("24h", "all", now).health;
    assert.equal(empty.requests, 0);
    assert.equal(empty.p99Ms, null);
    assert.deepEqual(empty.series, []);
    assert.equal(empty.status, "healthy");
    assert.equal(empty.operations.length, 2);
  } finally { db.close(); }
});

test("profile issues are grouped by AID while unrelated issues remain anonymous", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 280 * DAY;
  store.record({ occurredAt: now - 30, operation: "player_profile", aid: 42, mode: "regular", outcome: "rate_limited", status: 429, latencyMs: 1 });
  store.record({ occurredAt: now - 20, operation: "player_profile", aid: 42, mode: "regular", outcome: "rate_limited", status: 429, latencyMs: 1 });
  store.record({ occurredAt: now - 10, operation: "player_profile", aid: 43, mode: "regular", outcome: "rate_limited", status: 429, latencyMs: 1 });
  store.record({ occurredAt: now - 5, operation: "average", aid: 99, mode: "regular", outcome: "error", status: 503, latencyMs: 1 });

  assert.deepEqual(
    store.summary("24h", "all", now).health.issues.map((issue) => [issue.operation, issue.aid, issue.count]),
    [["average", null, 1], ["player_profile", 43, 1], ["player_profile", 42, 2]],
  );
});

test("diagnostic columns migrate in place and p99 uses the nearest-rank definition", () => {
  const db = new DatabaseSync(":memory:");
  db.exec(`CREATE TABLE request_events (
    id INTEGER PRIMARY KEY, occurred_at INTEGER NOT NULL, host TEXT, operation TEXT NOT NULL,
    aid INTEGER, nickname TEXT, mode TEXT, cycle_id TEXT, outcome TEXT NOT NULL,
    status INTEGER NOT NULL, force INTEGER, source TEXT, cache TEXT, latency_ms INTEGER NOT NULL
  );`);
  const store = createAnalyticsStore(db);
  const now = 250 * DAY;
  for (let latencyMs = 1; latencyMs <= 101; latencyMs += 1) {
    store.record({ occurredAt: now - latencyMs, operation: "average", outcome: "success", status: 200, latencyMs });
  }
  const summary = store.summary("24h", "all", now);
  assert.equal(summary.health.p50Ms, 51);
  assert.equal(summary.health.p95Ms, 96);
  assert.equal(summary.health.p99Ms, 100);
  assert.equal(summary.health.operations[0].p99Ms, 100);
  const columns = db.prepare("PRAGMA table_info(request_events)").all().map((row) => row.name);
  assert.equal(columns.includes("storage"), true);
  assert.equal(columns.includes("failure_stage"), true);
  assert.equal(columns.includes("error_code"), true);
});

test("account analytics filters, sorts, and cursor-paginates", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 300 * DAY;
  for (const event of [
    { occurredAt: now - 10, aid: 3, nickname: "Third", mode: "pve", outcome: "success", status: 200, source: "cache" },
    { occurredAt: now - 20, aid: 2, nickname: "Second", mode: "regular", outcome: "not_found", status: 404, source: "upstream" },
    { occurredAt: now - 30, aid: 1, nickname: "First", mode: "regular", outcome: "success", status: 200, source: "upstream" },
  ]) {
    store.record({ operation: "player_search", latencyMs: 1, ...event, outcome: "success", status: 200 });
    store.record({ operation: "player_profile", latencyMs: 1, ...event });
  }

  const first = store.accounts({ period: "24h", domain: "all", limit: 2, now });
  assert.deepEqual(first.accounts.map((row) => row.aid), [3, 2]);
  assert.ok(first.nextCursor);
  const second = store.accounts({ period: "24h", domain: "all", limit: 2, cursor: first.nextCursor, now });
  assert.deepEqual(second.accounts.map((row) => row.aid), [1]);
  assert.deepEqual(store.accounts({ period: "24h", domain: "all", mode: "pve", now }).accounts.map((row) => row.aid), [3]);
  assert.deepEqual(store.accounts({ period: "24h", domain: "all", search: "second", now }).accounts.map((row) => row.aid), [2]);
  const suspicious = store.accounts({ period: "24h", domain: "all", aids: [1, 3], limit: 1, now });
  assert.deepEqual(suspicious.accounts.map((row) => row.aid), [3]);
  assert.ok(suspicious.nextCursor);
  assert.deepEqual(store.accounts({ period: "24h", domain: "all", aids: [1, 3], limit: 1, cursor: suspicious.nextCursor, now }).accounts.map((row) => row.aid), [1]);
  assert.deepEqual(store.accounts({ period: "24h", domain: "all", aids: [], now }).accounts, []);
});

test("account requests count successful nickname searches once and keep profile metadata separate", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 350 * DAY;
  store.record({ occurredAt: now - 40, operation: "player_profile", aid: 42, nickname: "Bear", mode: "regular", outcome: "success", status: 200, force: true, source: "upstream", latencyMs: 1 });
  store.record({ occurredAt: now - 30, operation: "player_profile", aid: 42, nickname: "Bear", mode: "pve", outcome: "success", status: 200, force: false, source: "stored", latencyMs: 1 });
  store.record({ occurredAt: now - 20, operation: "player_search", aid: 42, nickname: "Bear", outcome: "success", status: 200, source: "index", latencyMs: 1 });
  store.record({ occurredAt: now - 15, operation: "player_search", aid: 42, nickname: "Bear", outcome: "success", status: 200, source: "index", latencyMs: 1 });
  // Prefix results are intentionally not assigned to any one account.
  store.record({ occurredAt: now - 10, operation: "player_search", outcome: "success", status: 200, source: "index", latencyMs: 1 });
  store.record({ occurredAt: now - 5, operation: "player_search", outcome: "not_found", status: 200, source: "index", latencyMs: 1 });

  assert.equal(store.summary("24h", "all", now).accountRequests, 2);
  const accounts = store.accounts({ period: "24h", domain: "all", now }).accounts;
  assert.equal(accounts.length, 1);
  assert.deepEqual(accounts[0], {
    aid: 42,
    nickname: "Bear",
    modes: ["regular", "pve"],
    requestCount: 2,
    lastRequestedAt: now - 15,
    outcomes: { success: 2 },
    refreshCount: 1,
    sources: ["upstream", "stored"],
    snapshotCount: 0,
  });
});

test("account analytics exposes and sorts progression snapshot totals", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db, { progressionDbPath: ":memory:" });
  db.exec(`
    CREATE TABLE progression_db.player_profiles (
      mode TEXT NOT NULL, aid INTEGER NOT NULL, snapshot_count INTEGER NOT NULL
    );
    CREATE TABLE progression_db.progression_snapshots (
      mode TEXT NOT NULL, aid INTEGER NOT NULL
    );
    INSERT INTO progression_db.player_profiles VALUES
      ('regular', 42, 3), ('seasonal', 42, 1), ('regular', 7, 1);
    INSERT INTO progression_db.progression_snapshots VALUES
      ('regular', 42), ('regular', 42), ('regular', 7), ('seasonal', 42);
  `);
  const now = 600 * DAY;
  for (const event of [
    { aid: 7, nickname: "Seven", mode: "regular" },
    { aid: 42, nickname: "Forty Two", mode: "regular" },
    { aid: 42, nickname: "Forty Two", mode: "seasonal" },
  ]) {
    store.record({ occurredAt: now - event.aid, operation: "player_search", outcome: "success", status: 200, latencyMs: 1, ...event });
    store.record({ occurredAt: now - event.aid, operation: "player_profile", outcome: "success", status: 200, latencyMs: 1, ...event });
  }

  const allModes = store.accounts({ period: "24h", domain: "all", sort: "snapshots", now });
  assert.deepEqual(allModes.accounts.map((row) => [row.aid, row.snapshotCount]), [[42, 4], [7, 1]]);
  const regular = store.accounts({ period: "24h", domain: "all", mode: "regular", sort: "snapshots", now });
  assert.deepEqual(regular.accounts.map((row) => [row.aid, row.snapshotCount]), [[42, 3], [7, 1]]);
});

test("auth aggregates persist only day-level HMAC counts without exact timestamps or raw Google sub", async () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 400 * DAY + 12_345;
  const rawSub = "109876543210987654321";
  const hash = createHmac("sha256", "test-analytics-secret").update(rawSub).digest("hex");
  store.recordAuth(hash, "sign_in", now);
  store.recordAuth(hash, "activity", now + 9_999);
  store.recordAuth("another-hmac", "activity", now + 20_000);

  const columns = db.prepare("PRAGMA table_info(auth_activity_daily)").all().map((row) => row.name);
  assert.deepEqual(columns, ["day", "subject_hash", "sign_ins", "activities"]);
  const rows = db.prepare("SELECT * FROM auth_activity_daily ORDER BY subject_hash").all();
  assert.equal(JSON.stringify(rows).includes(rawSub), false);
  assert.deepEqual(store.summary("24h", "all", now + 30_000).auth, { activeUsers: 2, signInUsers: 1, signIns: 1, fromDay: "1971-02-04", toDay: "1971-02-05" });

  const source = await readFile("lib/admin/request-events.ts", "utf8");
  assert.match(source, /createHmac\("sha256", secret\)\.update\(sub\)/);
  assert.match(source, /recordAuth\(subjectHash, kind\)/);
  assert.doesNotMatch(source, /recordAuth\(sub, kind\)/);
});

test("legacy auth activity migration removes last_at and preserves daily aggregates", () => {
  const db = new DatabaseSync(":memory:");
  db.exec(`CREATE TABLE auth_activity_daily (
    day TEXT NOT NULL, subject_hash TEXT NOT NULL, sign_ins INTEGER NOT NULL,
    activities INTEGER NOT NULL, last_at INTEGER NOT NULL,
    PRIMARY KEY (day, subject_hash)
  );`);
  db.prepare("INSERT INTO auth_activity_daily VALUES (?, ?, ?, ?, ?)")
    .run("1971-02-05", "legacy-hmac", 3, 7, 34_567_890_123);

  createAnalyticsStore(db);

  const columns = db.prepare("PRAGMA table_info(auth_activity_daily)").all().map((row) => row.name);
  assert.deepEqual(columns, ["day", "subject_hash", "sign_ins", "activities"]);
  assert.deepEqual({ ...db.prepare("SELECT * FROM auth_activity_daily").get() }, {
    day: "1971-02-05", subject_hash: "legacy-hmac", sign_ins: 3, activities: 7,
  });
});

test("cleanup removes detailed events older than 90 days", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 500 * DAY;
  store.record({ occurredAt: now - 91 * DAY, operation: "average", outcome: "success", status: 200, latencyMs: 1 });
  store.record({ occurredAt: now - DAY, operation: "average", outcome: "success", status: 200, latencyMs: 1 });
  store.recordAuth("old-hmac", "activity", now - 91 * DAY);
  store.recordAuth("recent-hmac", "activity", now - DAY);
  assert.equal(store.cleanup(now), 1);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM request_events").get().n, 1);
  assert.deepEqual(db.prepare("SELECT subject_hash FROM auth_activity_daily").all().map((row) => ({ ...row })), [{ subject_hash: "recent-hmac" }]);
});

test("average operations expose an averages compute phase and stay absent otherwise", () => {
  const db = new DatabaseSync(":memory:");
  const store = createAnalyticsStore(db);
  const now = 650 * DAY;
  store.record({ occurredAt: now - 1_000, operation: "average", mode: "regular", outcome: "success", status: 200, source: "dynamic", cache: "miss", latencyMs: 50, averagesMs: 42 });
  store.record({ occurredAt: now - 900, operation: "average", mode: "regular", outcome: "success", status: 200, source: "dynamic", cache: "hit", latencyMs: 5, averagesMs: 1 });
  // Error outcomes never produce phases, even when compute timing was captured.
  store.record({ occurredAt: now - 800, operation: "average", mode: "regular", outcome: "error", status: 500, latencyMs: 30, averagesMs: 25 });
  // Operations without averagesMs stay phase-free.
  store.record({ occurredAt: now - 700, operation: "player_search", outcome: "success", status: 200, latencyMs: 2 });

  const summary = store.summary("24h", "all", now);
  const average = summary.health.operations.find((operation) => operation.operation === "average" && operation.mode === "regular");
  assert.deepEqual(average?.phases, [
    { phase: "averages", samples: 2, p50Ms: 1, p95Ms: 42, p99Ms: 42 },
  ]);
  const search = summary.health.operations.find((operation) => operation.operation === "player_search");
  assert.deepEqual(search?.phases, []);
  assert.equal(db.prepare("SELECT averages_ms FROM request_events WHERE operation = 'average' AND cache = 'miss'").get().averages_ms, 42);
});

test("averages column migrates in place and legacy rows read as null", () => {
  const db = new DatabaseSync(":memory:");
  db.exec(`CREATE TABLE request_events (
    id INTEGER PRIMARY KEY, occurred_at INTEGER NOT NULL, host TEXT, operation TEXT NOT NULL,
    aid INTEGER, nickname TEXT, mode TEXT, cycle_id TEXT, outcome TEXT NOT NULL,
    status INTEGER NOT NULL, force INTEGER, source TEXT, cache TEXT, latency_ms INTEGER NOT NULL
  );`);
  const now = 660 * DAY;
  db.prepare("INSERT INTO request_events (occurred_at, operation, outcome, status, latency_ms) VALUES (?, ?, ?, ?, ?)")
    .run(now - 1_000, "average", "success", 200, 10);

  const store = createAnalyticsStore(db);
  const columns = db.prepare("PRAGMA table_info(request_events)").all().map((row) => row.name);
  assert.equal(columns.includes("averages_ms"), true);
  // The row written before the column existed reads as null and yields no phase.
  assert.equal(db.prepare("SELECT averages_ms FROM request_events").get().averages_ms, null);
  const legacyAverage = store.summary("24h", "all", now).health.operations
    .find((operation) => operation.operation === "average");
  assert.deepEqual(legacyAverage?.phases, []);

  // New rows record compute timing after the migration.
  store.record({ occurredAt: now - 500, operation: "average", mode: "regular", outcome: "success", status: 200, latencyMs: 10, averagesMs: 7.6 });
  assert.equal(db.prepare("SELECT averages_ms FROM request_events WHERE occurred_at = ?").get(now - 500).averages_ms, 8);
  const migratedAverage = store.summary("24h", "all", now).health.operations
    .find((operation) => operation.operation === "average" && operation.mode === "regular");
  assert.deepEqual(migratedAverage?.phases, [
    { phase: "averages", samples: 1, p50Ms: 8, p95Ms: 8, p99Ms: 8 },
  ]);
});
