import { resolve } from "node:path";
import { ComputeWorker } from "../lib/compute-worker.ts";
import { DatabaseSync } from "node:sqlite";
import { computeAverage } from "../lib/average-compute.ts";
import { MAX_HISTOGRAM_BINS } from "../lib/histogram.ts";
import { ARENA_MODE_KEYS } from "../types/arena.ts";
import { getArenaAveragePublicationPayloads } from "../lib/arena/service.ts";
import { getSeasonalAveragePublicationPayloads } from "../lib/seasonal/average-db.ts";
import {
  averagePublicationDue,
  beginAveragePublication,
  failAveragePublication,
  getAveragePublicationStates,
  publishAverageScope,
  seasonalPublicationScope,
  standardAverageVariant,
  standardArenaVariant,
} from "../lib/average-publication.ts";
import { STANDARD_AVERAGE_PERIODS, STANDARD_AVERAGE_STATISTICS } from "../lib/average-publication-variants.ts";

const statistics = STANDARD_AVERAGE_STATISTICS;
const periods = STANDARD_AVERAGE_PERIODS;
const pollMs = 30_000;
const scopePauseMs = 500;
const arenaSyncLeaseMaxAgeMs = 30 * 60_000;
let running = false;
let stopping = false;
// Scopes that failed to publish. Counted instead of thrown so the long-running
// mode can keep retrying on its schedule, while the one-shot mode can report it.
let failedScopes = 0;
let deferred = false;

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function arenaProfileSyncActive(now = Date.now()) {
  let db;
  try {
    db = new DatabaseSync(process.env.SQLITE_PATH || "/data/players.db", { readOnly: true });
    const table = db.prepare(
      "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'arena_profile_sync_lease'"
    ).get();
    if (!table) return false;
    const lease = db.prepare("SELECT heartbeat_at FROM arena_profile_sync_lease WHERE id = 1").get();
    const heartbeatAt = Number(lease?.heartbeat_at);
    const age = now - heartbeatAt;
    return Number.isFinite(heartbeatAt) && age >= 0 && age < arenaSyncLeaseMaxAgeMs;
  } catch {
    return false;
  } finally {
    db?.close();
  }
}

function scopes() {
  const result = ["regular", "pve", "arena"];
  const cycle = process.env.SEASONAL_ENABLED === "true" ? process.env.SEASONAL_CYCLE_ID?.trim() : "";
  if (cycle) result.push(seasonalPublicationScope(cycle));
  return result;
}

async function regularPayloads(mode) {
  if (process.env.PERSISTENT_PUBLICATION_BACKEND === "rust") {
    const variants = new Map(Object.entries(await nativePublication("persistent_publication", [MAX_HISTOGRAM_BINS, Date.now()], mode)));
    if (variants.size !== statistics.length * periods.length) throw new Error("Incomplete persistent batch");
    for (const statistic of statistics) for (const period of periods) {
      const body = variants.get(standardAverageVariant(statistic, period));
      if (body?.mode !== mode || body.cycleId !== "persistent" || body.dimension !== "hours" ||
          body.metric !== "players" || body.statistic !== statistic || body.period !== period) {
        throw new Error("Unexpected persistent publication identity");
      }
    }
    return variants;
  }
  const payloads = new Map();
  for (const statistic of statistics) {
    for (const period of periods) {
      const result = await computeAverage(mode, "hours", "players", MAX_HISTOGRAM_BINS, statistic, period, null, null, true);
      if (result.storage !== "sqlite") throw new Error(`${mode} storage unavailable`);
      payloads.set(standardAverageVariant(statistic, period), result.body);
    }
  }
  return payloads;
}

async function nativePublication(kind, args, mode) {
  // A dedicated offline worker cannot starve the website's comparison FIFO.
  const worker = new ComputeWorker({
    name: kind,
    executable: process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
      `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`),
    timeoutMs: 120_000,
  });
  try {
    return await worker.compute({ kind, args, mode });
  } finally {
    worker.stop();
  }
}

async function nativeSeasonalBatch(cycleId, now) {
  const { payloads, timings } = await nativePublication("seasonal_publication", [cycleId, now]);
  const variants = new Map(Object.entries(payloads));
  if (variants.size !== statistics.length * periods.length) throw new Error("Incomplete Seasonal batch");
  for (const [key, body] of variants) {
    if (body?.mode !== "seasonal" || body.cycleId !== cycleId || body.dimension !== "hours" ||
        body.metric !== "players" || key !== standardAverageVariant(body.statistic, body.period)) {
      throw new Error("Unexpected Seasonal publication identity");
    }
  }
  return { payloads: variants, timings };
}

async function seasonalPayloads(scope) {
  const cycleId = scope.slice("seasonal:".length);
  const startedAt = Date.now();
  // Single shared portrait scan for all four standard variants. The previous
  // per-variant cross-section query re-evaluated the latest-snapshot portrait
  // CTE ~38 times per variant (152 scans total), which dominated the ~9 minute
  // production build. The full variant set is still published atomically below.
  const native = process.env.SEASONAL_PUBLICATION_BACKEND === "rust";
  const batch = native ? await nativeSeasonalBatch(cycleId, startedAt)
    : await getSeasonalAveragePublicationPayloads(cycleId);
  if (!batch) throw new Error("seasonal average storage unavailable");
  const { payloads, timings } = batch;
  for (const statistic of statistics) {
    for (const period of periods) {
      if (!payloads.has(standardAverageVariant(statistic, period))) {
        throw new Error(`seasonal cycle ${cycleId} unavailable`);
      }
    }
  }
  console.log("seasonal average variants completed", {
    scope,
    cycleId,
    portraitRows: timings.portraitRows,
    portraitFetchMs: timings.portraitFetchMs,
    backend: native ? "rust" : "typescript",
    variants: timings.variants ?? [...payloads.keys()],
    periods: timings.periods,
    sqlPhases: { portraitFetchMs: timings.portraitFetchMs },
    totalMs: Date.now() - startedAt,
  });
  return payloads;
}

async function arenaPayloads() {
  if (process.env.ARENA_PUBLICATION_BACKEND === "rust") {
    const variants = new Map(Object.entries(await nativePublication("arena_publication", [])));
    if (variants.size !== ARENA_MODE_KEYS.length * statistics.length) throw new Error("Incomplete Arena batch");
    for (const mode of ARENA_MODE_KEYS) for (const statistic of statistics) {
      const identity = variants.get(standardArenaVariant(mode, statistic))?.filterIdentity;
      if (identity?.mode !== mode || identity.statistic !== statistic || identity.dimension !== "matches" ||
          identity.metric !== "players" || [identity.minMatches, identity.maxMatches, identity.minHours, identity.maxHours].some(v => v !== null)) {
        throw new Error("Unexpected Arena publication identity");
      }
    }
    return variants;
  }
  const payloads = await getArenaAveragePublicationPayloads();
  if (!payloads) throw new Error("arena storage unavailable");
  return payloads;
}

async function materialize(scope, reason) {
  const startedAt = Date.now();
  await beginAveragePublication(scope, startedAt);
  try {
    const payloads = scope === "regular" || scope === "pve"
      ? await regularPayloads(scope)
      : scope === "arena"
        ? await arenaPayloads()
        : await seasonalPayloads(scope);
    const publication = await publishAverageScope(scope, payloads, startedAt);
    console.log(`average publication completed (${reason})`, { scope, ...publication, durationMs: Date.now() - startedAt });
  } catch (error) {
    await failAveragePublication(scope, error);
    failedScopes += 1;
    console.warn(`average publication failed (${reason})`, { scope, error: error instanceof Error ? error.message : String(error) });
  }
}

async function runDue(reason, force = false) {
  if (running || stopping) return;
  if (arenaProfileSyncActive()) {
    deferred = true;
    return;
  }
  running = true;
  try {
    const states = new Map((await getAveragePublicationStates()).map((state) => [state.scope, state]));
    for (const scope of scopes()) {
      if (stopping) break;
      if (arenaProfileSyncActive()) {
        deferred = true;
        break;
      }
      if (force || averagePublicationDue(states.get(scope))) {
        await materialize(scope, reason);
        if (!stopping) await sleep(scopePauseMs);
      }
    }
  } finally {
    running = false;
  }
}

process.once("SIGTERM", () => { stopping = true; });
process.once("SIGINT", () => { stopping = true; });

const initialStates = await getAveragePublicationStates();
const missing = scopes().some((scope) => !initialStates.some((state) => state.scope === scope && state.generation !== null));
if (!missing && process.env.AVERAGE_MATERIALIZE_ONCE !== "true") await sleep(30_000);
await runDue("startup");
// A one-shot run exists to be observed by an operator or CI: a scope that never
// published must fail the run instead of reporting success. The exit code is only
// ever raised, never forced, so a nonzero code set by a failure path survives.
if (process.env.AVERAGE_MATERIALIZE_ONCE === "true") {
  if (failedScopes > 0) process.exitCode = 1;
  else if (deferred) {
    console.warn("average publication deferred: Arena profile sync lease is active");
    process.exitCode = 75;
  }
} else {
  // The long-running mode stays lenient on purpose: runDue retries every failed
  // scope on the next scheduled pass, so a failure must not end the process.
  const timer = setInterval(() => void runDue("scheduled"), pollMs);
  timer.unref?.();
  while (!stopping) await sleep(30_000);
  clearInterval(timer);
}
