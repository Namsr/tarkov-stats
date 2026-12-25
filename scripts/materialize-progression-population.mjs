import { execFile, spawnSync } from "node:child_process";
import { promisify } from "node:util";
import { setTimeout as delay } from "node:timers/promises";
import { DatabaseSync } from "node:sqlite";
import { dirname, resolve } from "node:path";
import { existsSync } from "node:fs";
import { materializeRegularProgression, PERSISTENT_MATERIALIZATION_VERSION } from "../lib/regular-progression.ts";
import { refreshSqliteProgressionAggregates } from "../lib/seasonal/daily-aggregates.ts";
import {
  INTERVAL_METRIC_VERSION, materializeSqlitePopulationSnapshot,
} from "../lib/seasonal/progression-db.ts";
import { initializeSeasonalSchema, upsertSqliteSeasonCycle } from "../lib/seasonal/storage.ts";
import { loadSeasonalCycleConfig } from "../lib/seasonal/config.ts";
import { backfillRegularRiskReferences } from "../lib/regular-risk-reference-backfill.ts";
import { retrySqliteBusy } from "../lib/sqlite-busy-retry.ts";
import {
  ACHIEVEMENT_BASELINE_PUBLICATION_SCHEMA,
  materializeAchievementBaseline,
  materializeRegularRiskAchievementOwners,
  readPublishedAchievementBaseline,
} from "../lib/achievement-baseline-publication.ts";

const intervalMs = 21_600_000;
export const retryIntervalMs = 15 * 60_000;
const configuredInitialDelayMs = Number(process.env.PROGRESSION_MATERIALIZE_INITIAL_DELAY_MS);
const initialDelayMs = Number.isFinite(configuredInitialDelayMs) && configuredInitialDelayMs >= 0
  ? configuredInitialDelayMs
  : 300_000;
const databasePath = process.env.PROGRESSION_SQLITE_PATH || process.env.PROGRESSION_DB_PATH || "/data/progression.db";
const playersDatabasePath = process.env.SQLITE_PATH || "/data/players.db";
let running = false;
const execFileAsync = promisify(execFile);

function rustBackendExecutable() {
  return process.env.RUST_API_BIN || resolve("rust/backend/target/release",
    process.platform === "win32" ? "tarkov-backend.exe" : "tarkov-backend");
}

async function runRustProgressionCommand(executable, args, signal) {
  signal?.throwIfAborted();
  const operation = execFileAsync(executable, args, { windowsHide: true });
  let killTimer;
  const stop = () => {
    operation.child.kill("SIGTERM");
    killTimer = setTimeout(() => operation.child.kill("SIGKILL"), 5000);
    killTimer.unref();
  };
  signal?.addEventListener("abort", stop, { once: true });
  try {
    // execFile settles after the child closes, so its SQLite locks are gone.
    const { stdout } = await operation;
    signal?.throwIfAborted();
    return stdout;
  } catch (error) {
    signal?.throwIfAborted();
    if (error.code === 5 || error.code === 6 || error.code === 75) {
      error.errcode = error.code === 75 ? 5 : error.code;
    }
    throw error;
  } finally {
    clearTimeout(killTimer);
    signal?.removeEventListener("abort", stop);
  }
}

export function materializeDueAchievementBaselines(db, { now = Date.now(), publish = materializeAchievementBaseline } = {}) {
  db.exec(ACHIEVEMENT_BASELINE_PUBLICATION_SCHEMA);
  const published = [];
  const errors = [];
  const phases = [];
  for (const mode of ["regular", "pve"]) {
    const startedAt = Date.now();
    try {
      const current = readPublishedAchievementBaseline(db, mode);
      const age = current ? now - current.generatedAt : Infinity;
      const riskReferencesReady = mode !== "regular" || db.prepare(
        "SELECT 1 FROM regular_risk_reference_state WHERE id = 1"
      ).get();
      if (!riskReferencesReady) {
        const started = Date.now();
        materializeRegularRiskAchievementOwners(db, now);
        phases.push({ mode, phase: "risk_owners", durationMs: Date.now() - started });
      }
      if (age >= 0 && age < intervalMs) continue;
      const publishStarted = Date.now();
      published.push(publish(db, mode, now));
      phases.push({ mode, phase: "baseline_publish", durationMs: Date.now() - publishStarted });
    } catch (error) {
      errors.push({ mode, error: error instanceof Error ? error.message : String(error) });
      phases.push({ mode, phase: "failed", durationMs: Date.now() - startedAt });
    }
  }
  return { published, errors, phases };
}

export function nativeAchievementEstimate(mode, path = playersDatabasePath) {
  const binary = process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
    `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`);
  const input = JSON.stringify({ version: 1, id: 1, args: [{ kind: "achievement_publication", mode, args: [] }] }) + "\n";
  const result = spawnSync(binary, [], {
    input, encoding: "utf8", timeout: 120_000, maxBuffer: 1024 * 1024,
    env: { ...process.env, SQLITE_PATH: path },
  });
  if (result.error || result.status !== 0) return null;
  try {
    const reply = JSON.parse(result.stdout);
    const candidate = reply.id === 1 ? reply.result : null;
    if (!candidate || candidate.mode !== mode || !Number.isSafeInteger(candidate.total)
      || candidate.total < 0 || !Array.isArray(candidate.achievements)) return null;
    const unique = new Set();
    for (const row of candidate.achievements) {
      if (typeof row?.ach_id !== "string" || !row.ach_id || unique.has(row.ach_id) || !Number.isSafeInteger(row.owners)
        || row.owners < 1 || row.owners > candidate.total
        || ![row.meanHours, row.stdHours, row.earlyHours, row.unlockHours].every(value => Number.isFinite(value) && value >= 0)) return null;
      unique.add(row.ach_id);
    }
    return candidate;
  } catch { return null; }
}

function materializeAchievementBaselines(reason) {
  const startedAt = Date.now();
  let db;
  let snapshots;
  let riskBackfillMs = 0;
  try {
    db = new DatabaseSync(playersDatabasePath);
    db.exec("PRAGMA busy_timeout = 5000");
    // On first startup the population step below creates the snapshot database.
    if (existsSync(databasePath)) {
      snapshots = new DatabaseSync(databasePath, { readOnly: true });
      const backfillStarted = Date.now();
      const riskRows = backfillRegularRiskReferences(db, snapshots);
      riskBackfillMs = Date.now() - backfillStarted;
      if (riskRows) console.log("regular risk references backfilled", { updated: riskRows });
    }
    const result = materializeDueAchievementBaselines(db, {
      publish: process.env.ACHIEVEMENT_PUBLICATION_BACKEND === "rust"
        ? (db, mode, now) => {
          const estimate = nativeAchievementEstimate(mode);
          if (!estimate) throw new Error("Rust achievement estimate unavailable; previous publication retained");
          return materializeAchievementBaseline(db, mode, now, estimate);
        }
        : undefined,
    });
    const published = result.published.map(({ mode, generation, generatedAt, total, achievements }) => ({
      mode, generation, generatedAt, total, achievements: achievements.length,
    }));
    if (reason === "startup" || published.length || result.errors.length) {
      console.log(`achievement baselines checked (${reason}) in ${Date.now() - startedAt}ms`, { published, errors: result.errors, riskBackfillMs, phases: result.phases });
    }
    return { skipped: published.length === 0 && result.errors.length === 0, ...result };
  } catch (error) {
    console.warn(`achievement baseline materialization failed (${reason}): ${error instanceof Error ? error.message : String(error)}`);
    return { skipped: false, error };
  } finally {
    snapshots?.close();
    db?.close();
  }
}

const compatibleAchievementOrder = /^(?:en|ru)(?:-|$)/i.test(new Intl.Collator().resolvedOptions().locale);

export function nativePopulationPublisher(databasePath, { signal } = {}) {
  const executable = rustBackendExecutable();
  return async (db, mode, cycleId, now) => {
    signal?.throwIfAborted();
    if (!compatibleAchievementOrder) {
      throw new Error("Rust progression population does not support the configured achievement locale");
    }
    const stdout = await runRustProgressionCommand(executable, [
      "materialize-progression-population", databasePath, mode, cycleId, String(now),
    ], signal);
    const result = JSON.parse(stdout);
    if (result?.fallback === true) {
      throw new Error("Rust progression population declined the source; previous publication retained");
    }
    if (!Number.isSafeInteger(result?.generation) || !Number.isSafeInteger(result?.generatedAt)) {
      throw new Error("Rust progression population returned an invalid generation");
    }
    return result;
  };
}

export async function materializeDuePopulations(db, scopes, {
  now = Date.now(), refresh, refreshAggregates = refreshSqliteProgressionAggregates,
  publish = materializeSqlitePopulationSnapshot, signal,
} = {}) {
  const published = [];
  const errors = [];
  const phases = [];
  for (const { mode, cycleId } of scopes) {
    if (signal?.aborted) break;
    const current = db.prepare(`SELECT c.generated_at,
      CASE WHEN json_valid(g.payload) THEN json_type(g.payload, '$.average') END AS average_type,
      CASE WHEN json_valid(g.payload) THEN json_type(g.payload, '$.intervalMetricVersion') = 'integer'
        AND json_extract(g.payload, '$.intervalMetricVersion') = ? END AS compatible
      FROM progression_population_current c JOIN progression_population_generations g
        ON g.mode = c.mode AND g.cycle_id = c.cycle_id AND g.generation = c.generation
      WHERE c.mode = ? AND c.cycle_id = ?`).get(INTERVAL_METRIC_VERSION, mode, cycleId);
    const age = now - Number(current?.generated_at);
    if (current?.average_type === "object" && current.compatible === 1 && age >= 0 && age < intervalMs) continue;
    const startedAt = Date.now();
    const phase = { mode, cycleId, normalizeMs: 0, normalizedPlayers: 0, refreshMs: 0, publishMs: 0 };
    let activePhase = "refreshMs";
    let phaseStarted = Date.now();
    try {
      let refreshStarted = Date.now();
      if (refresh) await retrySqliteBusy(() => refresh(db, mode, cycleId));
      else if (mode === "regular") {
        // Captures need the same writer. Commit one complete player's repair at
        // a time; a failed publication continues serving its previous generation.
        // The identity index and revision tables are small. Avoid reading every
        // unchanged raw history daily; unmarked legacy identities still repair.
        activePhase = "normalizeMs";
        phaseStarted = Date.now();
        const normalizationStarted = phaseStarted;
        const aids = db.prepare(`SELECT DISTINCT s.aid FROM progression_snapshots s
          LEFT JOIN progression_normalizations n ON n.mode = s.mode AND n.cycle_id = s.cycle_id AND n.aid = s.aid
          LEFT JOIN progression_personal_revisions r ON r.mode = s.mode AND r.cycle_id = s.cycle_id AND r.aid = s.aid
          WHERE s.mode = 'regular' AND s.cycle_id = 'persistent'
            AND (n.aid IS NULL OR n.version != ? OR n.revision != COALESCE(r.revision, 0))
          ORDER BY s.aid`).all(PERSISTENT_MATERIALIZATION_VERSION);
        phase.normalizedPlayers = 0;
        for (const { aid } of aids) {
          // A stale WAL read snapshot must be rolled back and retried. Keep
          // already committed players instead of restarting the whole scope.
          signal?.throwIfAborted();
          await retrySqliteBusy(() => materializeRegularProgression(db, Number(aid), { refreshAggregates: false }));
          phase.normalizedPlayers += 1;
        }
        phase.normalizeMs = Date.now() - normalizationStarted;
        refreshStarted = Date.now();
        activePhase = "refreshMs";
        phaseStarted = refreshStarted;
        await retrySqliteBusy(() => refreshAggregates(db, mode, cycleId));
      }
      else await retrySqliteBusy(() => refreshAggregates(db, mode, cycleId));
      phase.refreshMs = Date.now() - refreshStarted;
      const publishStarted = Date.now();
      activePhase = "publishMs";
      phaseStarted = publishStarted;
      published.push({ mode, cycleId, ...await retrySqliteBusy(() => {
        signal?.throwIfAborted();
        return publish(db, mode, cycleId, now);
      }) });
      phase.publishMs = Date.now() - publishStarted;
    } catch (error) {
      phase[activePhase] = Date.now() - phaseStarted;
      if (signal?.aborted) break;
      errors.push({ mode, cycleId, error: error instanceof Error ? error.message : String(error) });
    } finally {
      phases.push({ ...phase, totalMs: Date.now() - startedAt });
    }
  }
  return { published, errors, phases };
}

export async function materializeProgressionPopulation(reason = "manual", { signal } = {}) {
  if (running) return { skipped: true };
  if (signal?.aborted) return { skipped: true };
  running = true;
  const startedAt = Date.now();
  let db;
  try {
    db = new DatabaseSync(databasePath);
    db.exec("PRAGMA busy_timeout = 250");
    await retrySqliteBusy(() => initializeSeasonalSchema(db));
    const cycleConfig = loadSeasonalCycleConfig();
    if (cycleConfig) await retrySqliteBusy(() => upsertSqliteSeasonCycle(db, cycleConfig));
    const cycles = db.prepare("SELECT cycle_id FROM season_cycles WHERE mode = 'seasonal' AND enabled = 1")
      .all().map((row) => String(row.cycle_id));
    const configuredCycle = process.env.SEASONAL_ENABLED === "true" ? process.env.SEASONAL_CYCLE_ID?.trim() : null;
    if (configuredCycle && !cycles.includes(configuredCycle)) cycles.push(configuredCycle);
    const result = await materializeDuePopulations(db, [
      { mode: "regular", cycleId: "persistent" },
      { mode: "pve", cycleId: "persistent" },
      ...cycles.map((cycleId) => ({ mode: "seasonal", cycleId })),
    ], {
      refreshAggregates: process.env.RUST_PROGRESSION_AGGREGATES_ENABLED === "true"
        ? (_db, mode, cycleId) => runRustProgressionCommand(rustBackendExecutable(),
          ["refresh-progression-aggregates", databasePath, mode, cycleId], signal)
        : refreshSqliteProgressionAggregates,
      signal,
      publish: process.env.RUST_PROGRESSION_POPULATION_WRITER_ENABLED === "true"
        ? nativePopulationPublisher(databasePath, { signal }) : undefined,
    });
    if (result.published.length || result.errors.length) {
      console.log(`progression population checked (${reason}) in ${Date.now() - startedAt}ms`, result);
    }
    return { skipped: false, ...result };
  } catch (error) {
    console.warn(`progression population materialization failed (${reason}): ${error instanceof Error ? error.message : String(error)}`);
    return { skipped: false, error };
  } finally {
    db?.close();
    running = false;
  }
}

if (process.argv[1]?.replaceAll("\\", "/").endsWith("/scripts/materialize-progression-population.mjs")) {
  // Population sorts can exceed the worker's /tmp tmpfs; use the writable data volume.
  process.env.SQLITE_TMPDIR ||= dirname(playersDatabasePath);
  const once = process.env.PROGRESSION_MATERIALIZE_ONCE === "true";
  const controller = new AbortController();
  const { signal } = controller;
  const timers = [];
  const stop = (name, code) => {
    if (signal.aborted) return;
    process.exitCode = code;
    controller.abort(new Error("Progression materialization interrupted by " + name));
    timers.forEach(clearInterval);
  };
  process.on("SIGINT", () => stop("SIGINT", 130));
  process.on("SIGTERM", () => stop("SIGTERM", 143));

  const baselines = materializeAchievementBaselines("startup");
  if (!once && initialDelayMs > 0) {
    try {
      await delay(initialDelayMs, undefined, { signal });
    } catch (error) {
      if (!signal.aborted) throw error;
    }
  }
  const populations = await materializeProgressionPopulation("startup", { signal });
  if (!signal.aborted) {
    if (once) {
      if (baselines.error || baselines.errors?.length || populations.error || populations.errors?.length) {
        process.exitCode = 1;
      }
    } else {
      // Failed publications retain their old generation and remain due.
      timers.push(setInterval(() => { void materializeAchievementBaselines("retry-check"); }, retryIntervalMs));
      timers.push(setInterval(() => { void materializeProgressionPopulation("retry-check", { signal }); }, retryIntervalMs));
    }
  }
}
