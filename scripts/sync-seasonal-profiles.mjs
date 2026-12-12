#!/usr/bin/env node

import { backoff, classifyFeedEntry, delay, envInteger, envNumber, log, message, remainingRunBudget, retryableError, profileQueueSelector, profileRetryDayStart, PROFILE_FEED_POLICY } from "./regular-profile-sync-core.mjs";
import { randomUUID } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import process from "node:process";
import {
  classifySeasonalVersion,
  createTimestampObjectParser,
  enqueueMissingSeasonalIndexProfiles,
  normalizeAid,
  normalizeUpdatedAt,
  summarizeSeasonalCoverage,
  seasonalFeedCacheUrl,
} from "./seasonal-profile-sync-core.mjs";

const { fetchTarkovJson } = await import("../lib/tarkov-api.ts");
const { isSeasonalCollectorReady, loadSeasonalCycleConfig, seasonalUpstreamMode } = await import("../lib/seasonal/config.ts");
const { ensureSeasonalCohortIndex, initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");

const runId = randomUUID();
const feedUrls = {
  updated: (process.env.SEASONAL_PROFILE_UPDATED_URL || "").trim().replaceAll("{mode}", seasonalUpstreamMode()),
};
const config = {
  dbPath: process.env.PROGRESSION_SQLITE_PATH || process.env.PROGRESSION_DB_PATH || "/data/progression.db",
  updatedUrl: feedUrls?.updated || "",
  endpoint: new URL(
    "/api/operator/seasonal/profile-sync",
    process.env.SEASONAL_PROFILE_SYNC_BASE_URL || process.env.REGULAR_PROFILE_SYNC_BASE_URL || "http://127.0.0.1:3000",
  ).href,
  secret: process.env.PROFILE_REFRESH_SECRET || "",
  requestsPerSecond: envNumber("SEASONAL_FEED_RPS", 2, 0.1, 20),
  maxRetries: envInteger("SEASONAL_FEED_MAX_RETRIES", 3, 0, 10),
  requestTimeoutMs: envInteger("SEASONAL_FEED_TIMEOUT_MS", 30_000, 1_000, 300_000),
  maxRunMs: envInteger("SEASONAL_FEED_MAX_RUN_MS", 13 * 60_000, 60_000, 24 * 60 * 60_000),
  leaseMs: envInteger("SEASONAL_FEED_LEASE_MS", 30 * 60_000, 60_000, 24 * 60 * 60_000),
};
config.maxRunMs = remainingRunBudget(config.maxRunMs, process.env.PROFILE_QUEUE_DEADLINE_MS);

const cycle = loadSeasonalCycleConfig();
if (!cycle || !isSeasonalCollectorReady()) {
  throw new Error("Seasonal JSON feed is not configured or is not collector-ready");
}
if (config.secret.length < 32) throw new Error("PROFILE_REFRESH_SECRET must contain at least 32 characters");
if (!config.updatedUrl) throw new Error("SEASONAL_PROFILE_UPDATED_URL is required and must be a valid Seasonal feed URL");

const db = new DatabaseSync(config.dbPath);
db.exec("PRAGMA busy_timeout = 30000");
db.exec("PRAGMA journal_mode = WAL");
db.exec("PRAGMA synchronous = NORMAL");
initializeSeasonalSchema(db);
initSyncSchema();
const latestSnapshot = db.prepare(`
  SELECT profile_updated_at FROM progression_snapshots
  WHERE mode = 'seasonal' AND cycle_id = ? AND aid = ?
  ORDER BY profile_updated_at DESC LIMIT 1
`);

let leaseHeld = false;
let stopping = false;
let stopReason = null;
let nextRequestAt = 0;
process.once("SIGINT", () => { stopping = true; stopReason = "signal"; });
process.once("SIGTERM", () => { stopping = true; stopReason = "signal"; });

main().catch((error) => {
  log("FATAL", { error: message(error) });
  process.exitCode = 1;
}).finally(() => {
  if (leaseHeld) {
    db.prepare("DELETE FROM seasonal_profile_sync_lease WHERE cycle_id = ? AND owner = ?")
      .run(cycle.cycleId, runId);
  }
  db.close();
});

async function main() {
  const startedAt = Date.now();
  acquireLease();
  leaseHeld = true;
  try {
    ensureSeasonalCohortIndex(db);
  } catch (error) {
    // The next scheduled sync retries. Collection also works without this index.
    log("COHORT_INDEX_UNAVAILABLE", { error: message(error) });
  }
  let feed;
  try {
    feed = await loadFeed(startedAt);
  } catch (error) {
    // A feed ladder that ran out of budget is a cut run, not a failed one: stop
    // quietly like the sibling collectors instead of reporting a fatal error.
    if (!error?.runBudgetExceeded) throw error;
    stopForRunBudget(startedAt, { phase: "feed" });
    return;
  }
  const processed = await processQueue(startedAt);
  const statuses = Object.fromEntries(
    db.prepare("SELECT status, COUNT(*) AS n FROM seasonal_profile_sync_queue WHERE cycle_id = ? GROUP BY status")
      .all(cycle.cycleId).map((row) => [String(row.status), Number(row.n)]),
  );
  const coverage = summarizeSeasonalCoverage(db, cycle.cycleId);
  const materialization = db.prepare(`
    SELECT generation, materialized_at FROM progression_materializations
    WHERE mode = 'seasonal' AND cycle_id = ?
  `).get(cycle.cycleId) ?? {};
  const backlog = Number(statuses.pending ?? 0) + Number(statuses.error ?? 0);
  const summary = {
    cycleId: cycle.cycleId,
    ...feed,
    ...processed,
    statuses,
    backlog,
    materializationGeneration: materialization.generation == null ? null : Number(materialization.generation),
    materializedAt: materialization.materialized_at == null ? null : Number(materialization.materialized_at),
    ...coverage,
    stopped: stopping,
    stopReason,
    durationMs: Date.now() - startedAt,
  };
  saveMeta("last_summary", JSON.stringify({ at: Date.now(), ...summary }));
  for (const [key, value] of Object.entries({
    last_poll_at: feed.polledAt,
    last_feed_max_updated_at: feed.maxFeedUpdatedAt,
    last_index_entries: feed.indexEntries,
    last_indexed_missing_queued: feed.indexedMissingQueued,
    last_backlog: backlog,
    last_completed: processed.completed,
    last_not_found: processed.notFound,
    last_superseded: processed.superseded,
    last_errors: processed.errors,
    last_new_snapshots: processed.newSnapshots,
    last_duration_ms: summary.durationMs,
    last_materialized_at: summary.materializedAt ?? "",
    last_materialization_generation: summary.materializationGeneration ?? "",
    coverage_total: coverage.total,
    coverage_missing: coverage.missing,
    coverage_lagging: coverage.lagging,
    coverage_current: coverage.current,
    coverage_freshness_at: coverage.freshnessAt ?? "",
  })) saveMeta(key, String(value));
  log("SUMMARY", summary);
}

function initSyncSchema() {
  db.exec(`
    CREATE TABLE IF NOT EXISTS seasonal_player_index (
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      nickname TEXT NOT NULL,
      nickname_lower TEXT NOT NULL,
      synced_at INTEGER NOT NULL,
      PRIMARY KEY (cycle_id, aid)
    );
    CREATE INDEX IF NOT EXISTS idx_seasonal_player_index_name
      ON seasonal_player_index(cycle_id, nickname_lower, aid);
    CREATE TABLE IF NOT EXISTS seasonal_profile_sync_queue (
      cycle_id TEXT NOT NULL,
      aid INTEGER NOT NULL,
      feed_updated_at INTEGER NOT NULL,
      status TEXT NOT NULL CHECK (status IN ('pending', 'completed', 'not_found', 'error', 'superseded')),
      attempts INTEGER NOT NULL DEFAULT 0,
      http_status INTEGER,
      error TEXT,
      last_run_id TEXT,
      updated_at INTEGER NOT NULL,
      PRIMARY KEY (cycle_id, aid, feed_updated_at)
    );
    CREATE INDEX IF NOT EXISTS idx_seasonal_profile_sync_queue_ready
      ON seasonal_profile_sync_queue(cycle_id, status, feed_updated_at, aid);
    CREATE TABLE IF NOT EXISTS seasonal_profile_sync_meta (
      cycle_id TEXT NOT NULL,
      key TEXT NOT NULL,
      value TEXT NOT NULL,
      PRIMARY KEY (cycle_id, key)
    );
    CREATE TABLE IF NOT EXISTS seasonal_profile_sync_lease (
      cycle_id TEXT PRIMARY KEY,
      owner TEXT NOT NULL,
      heartbeat_at INTEGER NOT NULL
    );
  `);
}

function acquireLease() {
  const now = Date.now();
  db.exec("BEGIN IMMEDIATE");
  try {
    const result = db.prepare(`
      INSERT INTO seasonal_profile_sync_lease (cycle_id, owner, heartbeat_at)
      VALUES (?, ?, ?)
      ON CONFLICT(cycle_id) DO UPDATE SET owner = excluded.owner, heartbeat_at = excluded.heartbeat_at
      WHERE seasonal_profile_sync_lease.heartbeat_at < ?
    `).run(cycle.cycleId, runId, now, now - config.leaseMs);
    if (Number(result.changes) !== 1) throw new Error("another Seasonal profile sync is active");
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

function heartbeat() {
  const result = db.prepare(
    "UPDATE seasonal_profile_sync_lease SET heartbeat_at = ? WHERE cycle_id = ? AND owner = ?",
  ).run(Date.now(), cycle.cycleId, runId);
  if (Number(result.changes) !== 1) throw new Error("Seasonal profile sync lease was lost");
}

async function loadFeed(startedAt) {
  const counters = {
    sourceEntries: 0,
    invalidEntries: 0,
    excluded: 0,
    queuedVersions: 0,
    preCycleIgnored: 0,
    oldUnknownIgnored: 0,
    upToDate: 0,
    maxFeedUpdatedAt: 0,
    polledAt: 0,
    feedNotModified: false,
    feedHttpStatus: 0,
  };
  const excluded = new Set(db.prepare("SELECT aid FROM excluded_players").all().map((row) => Number(row.aid)));
  const insert = db.prepare(`
    INSERT OR IGNORE INTO seasonal_profile_sync_queue
      (cycle_id, aid, feed_updated_at, status, attempts, updated_at)
    VALUES (?, ?, ?, 'pending', 0, ?)
  `);
  // One URL per poll attempt (stable across retries inside this run). Validators
  // from the last accepted feed are reused; a changed source or cycle resets
  // them because meta is keyed by cycle and the source URL is recorded.
  const feedResponse = await requestFeed(seasonalFeedCacheUrl(config.updatedUrl), startedAt);
  if (feedResponse.notModified) {
    // 304 proves the representation is unchanged, not that every tracked
    // profile is fresh: the queue below and the seasonal index reconciliation
    // still run against the accepted watermark.
    counters.feedNotModified = true;
    counters.feedHttpStatus = 304;
    counters.maxFeedUpdatedAt = Number(getMeta("feed_watermark")) || 0;
    counters.polledAt = Date.now();
  } else {
    counters.feedHttpStatus = 200;
    const bodyText = feedResponse.text;
    const parser = createTimestampObjectParser((aidRaw, updatedRaw) => {
      counters.sourceEntries += 1;
      const aid = normalizeAid(aidRaw);
      const updatedAt = normalizeUpdatedAt(updatedRaw);
      if (aid === null || updatedAt === null) {
        counters.invalidEntries += 1;
        return;
      }
      counters.maxFeedUpdatedAt = Math.max(counters.maxFeedUpdatedAt, updatedAt);
      if (updatedAt < cycle.startsAt || updatedAt > startedAt) {
        counters.preCycleIgnored += 1;
        return;
      }
      if (excluded.has(aid)) {
        counters.excluded += 1;
        return;
      }
      const savedUpdatedAt = latestSnapshot.get(cycle.cycleId, aid)?.profile_updated_at;
      if (savedUpdatedAt !== undefined && Number(savedUpdatedAt) >= updatedAt) {
        counters.upToDate += 1;
        return;
      }
      // updated.json can arrive a day late. A newer version of a tracked
      // profile remains work regardless of age; only unknown accounts keep
      // the recent-feed admission window (the full index handles missing ones).
      if (classifyFeedEntry(savedUpdatedAt, updatedAt, startedAt, cycle.startsAt) === null) {
        counters.oldUnknownIgnored += 1;
        return;
      }
      counters.queuedVersions += Number(insert.run(cycle.cycleId, aid, updatedAt, Date.now()).changes);
    });
    db.exec("BEGIN IMMEDIATE");
    try {
      parser.append(bodyText);
      parser.finish();
      counters.polledAt = Date.now();
      db.exec("COMMIT");
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
  }
  // Poll state and validators are accepted only after the feed above was fully
  // parsed and committed. A 304 keeps the previously accepted validators and
  // watermark; the missing-index reconciliation below still runs.
  db.exec("BEGIN IMMEDIATE");
  try {
    saveMeta("feed_watermark", String(counters.maxFeedUpdatedAt || getMeta("feed_watermark") || ""));
    saveMeta("last_poll_at", String(counters.polledAt));
    saveMeta("last_feed_max_updated_at", String(counters.maxFeedUpdatedAt));
    saveMeta("feed_source_url", config.updatedUrl);
    saveMeta("feed_policy", PROFILE_FEED_POLICY);
    if (feedResponse.notModified) {
      // Keep the accepted validators; only the 304 poll itself is recorded.
    } else if (feedResponse.etag) {
      saveMeta("feed_etag", feedResponse.etag);
    } else {
      deleteMeta("feed_etag");
    }
    if (!feedResponse.notModified) {
      if (feedResponse.lastModified) saveMeta("feed_last_modified", feedResponse.lastModified);
      else deleteMeta("feed_last_modified");
    }
    saveMeta("last_feed_http_status", String(counters.feedHttpStatus));
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
  db.prepare(`UPDATE seasonal_profile_sync_queue SET status = 'pending', last_run_id = NULL
    WHERE cycle_id = ? AND status = 'superseded' AND http_status = 409 AND updated_at < ?`)
    .run(cycle.cycleId, profileRetryDayStart());
  Object.assign(counters, enqueueMissingSeasonalIndexProfiles(db, cycle.cycleId, cycle.startsAt));
  // A tombstone can be written after a version was queued, so the enqueue-time
  // exclusion above is not enough: drop those rows before the queue is claimed
  // again. The delete is idempotent and never touches a non-excluded aid.
  db.prepare(`
    DELETE FROM seasonal_profile_sync_queue
    WHERE EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid = seasonal_profile_sync_queue.aid)
  `).run();
  heartbeat();
  return counters;
}

async function requestFeed(url, startedAt) {
  const useValidators = getMeta("feed_source_url") === config.updatedUrl && getMeta("feed_policy") === PROFILE_FEED_POLICY;
  const savedEtag = useValidators ? getMeta("feed_etag") : null;
  const savedModified = useValidators ? getMeta("feed_last_modified") : null;
  let lastError;
  for (let attempt = 1; attempt <= config.maxRetries + 1; attempt += 1) {
    // The feed ladder shares the run budget with the capture ladder: a stuck
    // feed must not keep the collector alive past `maxRunMs` either.
    const remainingMs = config.maxRunMs - (Date.now() - startedAt);
    if (remainingMs <= 0) throw runBudgetError();
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), Math.min(config.requestTimeoutMs, remainingMs));
    try {
      const headers = {};
      if (savedEtag) headers["if-none-match"] = savedEtag;
      else if (savedModified) headers["if-modified-since"] = savedModified;
      const response = await fetchTarkovJson(url, { cache: "no-store", signal: controller.signal, headers });
      if (response.status === 304) {
        // Handle before response.ok (ok is false for 304). Without stored
        // validators a 304 proves nothing, so fail bounded like other
        // unexpected feed statuses.
        if (!savedEtag && !savedModified) {
          lastError = new Error("Seasonal updated feed unexpectedly returned 304");
          break;
        }
        try {
          await response.body?.cancel();
        } catch {}
        return { notModified: true };
      }
      if (response.ok) {
        // Buffer inside the timeout window so a stalled body shares the
        // attempt budget and validators are staged only for a full document.
        const text = await response.text();
        return {
          notModified: false,
          etag: response.headers.get("etag"),
          lastModified: response.headers.get("last-modified"),
          text,
        };
      }
      lastError = new Error(`Seasonal updated feed HTTP ${response.status}`);
      if (![408, 429].includes(response.status) && response.status < 500) break;
    } catch (error) {
      if (runBudgetExpired(startedAt)) throw runBudgetError();
      lastError = error;
    } finally {
      clearTimeout(timeout);
    }
    if (attempt <= config.maxRetries) {
      const remainingMs = config.maxRunMs - (Date.now() - startedAt);
      const waitMs = backoff(attempt);
      if (waitMs >= remainingMs) throw runBudgetError();
      await delay(waitMs);
    }
  }
  throw lastError ?? new Error("Seasonal updated feed request failed");
}

async function processQueue(startedAt) {
  const counters = { attempted: 0, completed: 0, notFound: 0, superseded: 0, errors: 0, newSnapshots: 0 };
  const next = profileQueueSelector(db, `
    SELECT q.aid, q.feed_updated_at FROM seasonal_profile_sync_queue q
    WHERE q.cycle_id = ? AND q.status IN ('pending', 'error')
      AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid = q.aid)
      AND (q.last_run_id IS NULL OR q.last_run_id <> ?)
    ORDER BY CASE WHEN status = 'pending' THEN 0 ELSE 1 END, feed_updated_at, aid LIMIT 1
  `);
  const update = db.prepare(`
    UPDATE seasonal_profile_sync_queue
    SET status = ?, attempts = attempts + ?, http_status = ?, error = ?, last_run_id = ?, updated_at = ?
    WHERE cycle_id = ? AND aid = ? AND feed_updated_at = ?
  `);
  while (!stopping) {
    // Nothing is in flight here, so the last attempt's queue row is already
    // recorded; the reason still has to reach the SUMMARY.
    if (Date.now() - startedAt >= config.maxRunMs) {
      stopping = true;
      stopReason = "max_run_ms";
      break;
    }
    const row = next.get(cycle.cycleId, runId);
    if (!row) break;
    const aid = Number(row.aid);
    const expectedUpdatedAt = Number(row.feed_updated_at);
    counters.attempted += 1;
    const result = await syncProfile(aid, expectedUpdatedAt, startedAt);
    if (!result) break;
    if (result.kind === "completed") counters.completed += 1;
    else if (result.kind === "not_found") counters.notFound += 1;
    else if (result.kind === "superseded") counters.superseded += 1;
    else counters.errors += 1;
    if (result.snapshotInserted) counters.newSnapshots += 1;
    update.run(result.kind, result.attempts, result.status, result.error ?? null, runId, Date.now(),
      cycle.cycleId, aid, expectedUpdatedAt);
    heartbeat();
    if (counters.attempted % 100 === 0) log("PROGRESS", counters);
    log("PROFILE_RESULT", { mode: "seasonal", cycleId: cycle.cycleId, aid, expectedUpdatedAt, outcome: result.kind, httpStatus: result.status });
  }
  return counters;
}

async function syncProfile(aid, expectedUpdatedAt, startedAt) {
  // A manual refresh or an earlier queued version may have already captured
  // this target. Settle the old task without another upstream request.
  const savedUpdatedAt = Number(latestSnapshot.get(cycle.cycleId, aid)?.profile_updated_at) || 0;
  if (savedUpdatedAt >= expectedUpdatedAt) {
    return {
      kind: savedUpdatedAt === expectedUpdatedAt ? "completed" : "superseded",
      attempts: 0,
      status: 200,
      snapshotInserted: false,
    };
  }
  let lastError;
  let attempts = 0;
  for (let attempt = 1; attempt <= config.maxRetries + 1; attempt += 1) {
    attempts = attempt;
    const rateReady = await rateLimit(startedAt);
    if (!rateReady) return stopForRunBudget(startedAt, { phase: "rate_limit", aid, attempt });
    // Never let one in-flight profile outlive the run budget: both the request
    // and the ladder wait are bounded by what is left, so the collector stops
    // on time instead of being cut off by the systemd unit.
    const remainingMs = config.maxRunMs - (Date.now() - startedAt);
    if (remainingMs <= 0) return stopForRunBudget(startedAt, { phase: "capture", aid, attempt });
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), Math.min(config.requestTimeoutMs, remainingMs));
    try {
      log("PROFILE_REQUEST", { mode: "seasonal", runId, cycleId: cycle.cycleId, aid, expectedUpdatedAt, attempt });
      const response = await fetch(config.endpoint, {
        method: "POST",
        headers: {
          authorization: `Bearer ${config.secret}`,
          "content-type": "application/json",
          "x-seasonal-profile-sync-run-id": runId,
        },
        body: JSON.stringify({ aid, cycleId: cycle.cycleId, expectedUpdatedAt }),
        signal: controller.signal,
      });
      if (response.status === 404) return { kind: "not_found", attempts: attempt, status: 404, snapshotInserted: false };
      if (response.status === 409) return { kind: "superseded", attempts: attempt, status: 409, snapshotInserted: false };
      if (response.status === 401 || response.status === 403) {
        const error = new Error(`sync endpoint rejected credentials: HTTP ${response.status}`);
        error.fatal = true;
        throw error;
      }
      if (response.ok) {
        const body = await response.json();
        const actual = normalizeUpdatedAt(body?.profileUpdatedAt);
        if (actual === null || actual < expectedUpdatedAt) {
          throw retryableError("sync endpoint stored an older profile version", response.status);
        }
        return {
          kind: classifySeasonalVersion(expectedUpdatedAt, actual) === "current" ? "completed" : "superseded",
          attempts: attempt,
          status: response.status,
          snapshotInserted: body?.capture?.inserted === true,
        };
      }
      const detail = (await response.text().catch(() => "")).slice(0, 300);
      const error = new Error(`sync endpoint HTTP ${response.status}${detail ? `: ${detail}` : ""}`);
      error.status = response.status;
      error.retryable = response.status === 425 || response.status === 429 || response.status >= 500;
      throw error;
    } catch (error) {
      if (error?.fatal) throw error;
      lastError = error;
      if (attempt > config.maxRetries || error?.retryable === false) break;
      const remainingMs = config.maxRunMs - (Date.now() - startedAt);
      const waitMs = backoff(attempt);
      if (waitMs >= remainingMs) {
        return stopForRunBudget(startedAt, { phase: "backoff", aid, attempt });
      }
      await delay(waitMs);
    } finally {
      clearTimeout(timeout);
    }
  }
  return {
    kind: "error",
    attempts,
    status: lastError?.status ?? null,
    error: message(lastError),
    snapshotInserted: false,
  };
}

function getMeta(key) {
  return db.prepare("SELECT value FROM seasonal_profile_sync_meta WHERE cycle_id = ? AND key = ?")
    .get(cycle.cycleId, key)?.value ?? null;
}

function saveMeta(key, value) {
  db.prepare(`
    INSERT INTO seasonal_profile_sync_meta (cycle_id, key, value) VALUES (?, ?, ?)
    ON CONFLICT(cycle_id, key) DO UPDATE SET value = excluded.value
  `).run(cycle.cycleId, key, String(value));
}

function deleteMeta(key) {
  db.prepare("DELETE FROM seasonal_profile_sync_meta WHERE cycle_id = ? AND key = ?")
    .run(cycle.cycleId, key);
}

function runBudgetExpired(startedAt) { return Date.now() - startedAt >= config.maxRunMs; }
function runBudgetError() {
  const error = new Error("Seasonal profile sync run budget exceeded");
  error.runBudgetExceeded = true;
  return error;
}
// A cut run is a deferred run, not a clean drain: record why the ladder stopped
// so the log and the SUMMARY cannot be read as a finished pass.
function stopForRunBudget(startedAt, fields) {
  stopping = true;
  stopReason = "max_run_ms";
  log("RUN_CUT", {
    stopReason,
    remainingMs: Math.max(0, config.maxRunMs - (Date.now() - startedAt)),
    ...fields,
  });
  return null;
}

async function rateLimit(startedAt) {
  const startAt = Math.max(nextRequestAt, Date.now());
  nextRequestAt = startAt + Math.ceil(1000 / config.requestsPerSecond);
  const waitMs = startAt - Date.now();
  if (waitMs <= 0) return true;
  const remainingMs = config.maxRunMs - (Date.now() - startedAt);
  if (waitMs >= remainingMs) {
    await delay(Math.max(0, remainingMs));
    return false;
  }
  await delay(waitMs);
  return true;
}
