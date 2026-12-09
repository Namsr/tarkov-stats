import { NextRequest, NextResponse } from "next/server";
import {
  getStore,
  parseAveragePeriod,
  parseAverageStatistic,
  parseDimension,
  type RadarMetric,
  type RangeDimension,
} from "@/lib/db";
import { isGameMode, normalizeCycleId } from "@/types/seasonal";
import { createRequestTiming } from "@/lib/observability/request-timing";
import { getPublicProfile, parseProfileStats } from "@/lib/tarkov-api";
import { ARENA_PARSER_VERSION, type getArenaCohort } from "@/lib/arena/service";
import { cohortFailureDiagnostic, computeCohortInBackground } from "@/lib/cohort-worker";
import { ARENA_MODE_KEYS, type ArenaStoredMode } from "@/types/arena";
import { getProgressionStore } from "@/lib/progression-db";
import { DynamicComputeTimeoutError, loadDynamicAverage, statisticsCacheHeaders, type StatisticsCacheResult } from "@/lib/average-dynamic-cache";
import { arenaAverageCacheVersion, arenaCohortCacheKey } from "@/lib/arena-average-cache";

export const runtime = "nodejs";

class ComparisonProfileUnavailableError extends Error {}

const RADAR_METRICS: RadarMetric[] = [
  "kd_ratio",
  "pmc_kd_ratio",
  "kills_per_raid",
  "pmc_survival_rate",
  "longest_win_streak",
  "level",
];

function emptyAverages() {
  return Object.fromEntries(
    RADAR_METRICS.map((metric) => [metric, { value: null, count: 0 }])
  );
}

function boundsAtThirtyPercent(dimension: RangeDimension, center: number) {
  if (dimension === "hours") {
    return {
      min: Math.max(0, Math.floor(center * 0.7 * 10) / 10),
      max: Math.ceil(center * 1.3 * 10) / 10,
    };
  }
  return { min: Math.max(0, Math.floor(center * 0.7)), max: Math.ceil(center * 1.3) };
}

function isArenaMode(value: string | null): value is ArenaStoredMode {
  return value === "overall" || (value !== null && (ARENA_MODE_KEYS as readonly string[]).includes(value));
}

async function arenaCohortResponse(
  request: NextRequest,
  timing: ReturnType<typeof createRequestTiming>,
) {
  const params = request.nextUrl.searchParams;
  const requestedAid = params.get("aid");
  const aid = Number(requestedAid);
  const arenaMode = params.get("arenaMode");
  const cycleId = normalizeCycleId(params.get("cycle"), "arena");
  const statistic = parseAverageStatistic(params.get("statistic"));
  const period = params.get("period");
  const validIdentity = requestedAid && Number.isSafeInteger(aid) && aid > 0 &&
    isArenaMode(arenaMode) && cycleId !== null;
  if (
    !validIdentity ||
    (statistic !== "trimmed_mean" && statistic !== "median") ||
    (period !== null && period !== "all") ||
    params.has("center") || params.has("excludeAid") || params.has("dimension")
  ) {
    const identity = validIdentity
      ? { aid, mode: "arena" as const, cycleId, arenaMode }
      : null;
    timing.finish({ operation: "average_cohort", mode: "arena", outcome: "invalid", status: 400 });
    return NextResponse.json({
      ...(identity ? { identity, percentiles: null } : {}),
      error: "Invalid Arena cohort query",
    }, { status: 400 });
  }
  const identity = { aid, mode: "arena" as const, cycleId, arenaMode };
  timing.setRequestContext({ aid });
  let cohortMs: number | undefined;
  let queueMs: number | undefined;
  let workerMs: number | undefined;
  let cache: "hit" | "miss" | undefined;
  try {
    // Same versioned key as GET /api/average/cohort/batch, so single and batch
    // requests share one entry and a sync that bumps the population version
    // retires both instead of leaving a pre-sync cohort for the LRU TTL. Read
    // before the timer starts, like the sibling routes do, so `cohortMs` keeps
    // measuring the cohort rather than this version lookup.
    const cacheVersion = await arenaAverageCacheVersion();
    const cohortStarted = timing.now();
    let loaded: StatisticsCacheResult<Awaited<ReturnType<typeof getArenaCohort>>>;
    try {
      loaded = await loadDynamicAverage(
        arenaCohortCacheKey(aid, arenaMode, statistic, cacheVersion),
        () => computeCohortInBackground({ kind: "arena", args: [aid, arenaMode, statistic] }, (phases) => {
          queueMs = phases.queueMs;
          workerMs = phases.workerMs;
        }),
        Date.now(), { fallbackKey: JSON.stringify([ARENA_PARSER_VERSION, arenaCohortCacheKey(aid, arenaMode, statistic, 0)]) },
      );
    } finally {
      cohortMs = timing.elapsedMs(cohortStarted);
    }
    cache = loaded.cache;
    const cohort = loaded.value;
    if (!cohort) {
      timing.finish({ operation: "average_cohort", mode: "arena", outcome: "unavailable", status: 503, cache, storage: "sqlite", cohortMs, queueMs, workerMs });
      return NextResponse.json({
        identity,
        percentiles: null,
        code: "comparison_unavailable",
        error: "Arena comparison storage is unavailable",
      }, { status: 503, headers: { "Cache-Control": "no-store" } });
    }
    if (cohort.aid !== aid || cohort.mode !== arenaMode) throw new Error("Arena cohort identity mismatch");
    timing.finish({ operation: "average_cohort", mode: "arena", outcome: "success", status: 200, cache, storage: "sqlite", cohortMs, queueMs, workerMs });
    // Per-aid data, centers change slowly, 60s is within the server LRU staleness envelope.
    return NextResponse.json({
      ...cohort,
      gameMode: "arena",
      schemaVersion: ARENA_PARSER_VERSION,
      identity,
      percentiles: null,
    }, {
      headers: statisticsCacheHeaders(loaded),
    });
  } catch (error) {
    console.error("Arena comparison cohort failed", error);
    timing.finish({ operation: "average_cohort", mode: "arena", outcome: "error", status: 503, ...cohortFailureDiagnostic(error), cache, storage: "sqlite", cohortMs, queueMs, workerMs });
    return NextResponse.json({
      identity,
      percentiles: null,
      code: "comparison_unavailable",
      error: "Failed to compute Arena comparison cohort",
    }, { status: 503, headers: { "Cache-Control": "no-store" } });
  }
}

export async function GET(request: NextRequest) {
  const timing = createRequestTiming();
  const response = await cohortResponse(request, timing);
  const header = timing.serverTiming();
  if (header) response.headers.set("Server-Timing", header);
  return response;
}

async function cohortResponse(request: NextRequest, timing: ReturnType<typeof createRequestTiming>) {
  timing.setRequestContext({ host: request.headers.get("x-forwarded-host") ?? request.headers.get("host"), requestId: request.headers.get("x-request-id") });
  const params = request.nextUrl.searchParams;
  const rawMode = params.get("mode") ?? "regular";
  if (rawMode === "arena") return arenaCohortResponse(request, timing);
  if (!isGameMode(rawMode)) {
    timing.finish({ operation: "average_cohort", outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid game mode" }, { status: 400 });
  }
  if (normalizeCycleId(params.get("cycle"), rawMode) === null) {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid cycle" }, { status: 400 });
  }
  const statistic = parseAverageStatistic(params.get("statistic"));
  if (!statistic) {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid statistic" }, { status: 400 });
  }
  const period = parseAveragePeriod(params.get("period"));
  if (!period || (rawMode !== "regular" && rawMode !== "pve" && period !== "all")) {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid period" }, { status: 400 });
  }
  if (rawMode === "seasonal") {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json(
      { error: "Seasonal comparison uses /api/seasonal/cohort" },
      { status: 400 },
    );
  }

  if (rawMode === "regular" || rawMode === "pve") {
    const mode = rawMode;
    const requestedAid = params.get("aid");
    const aid = Number(requestedAid);
    if (!requestedAid || !Number.isSafeInteger(aid) || aid <= 0) {
      timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
      return NextResponse.json(
        { error: "aid is required and must be a positive integer" },
        { status: 400 },
      );
    }
    timing.setRequestContext({ aid });
    let source: "stored" | "upstream" | undefined;
    let cache: "hit" | "miss" | undefined;
    let profileMs: number | undefined;
    let storeOpenMs: number | undefined;
    let storeReadMs: number | undefined;
    let cohortMs: number | undefined;
    let queueMs: number | undefined;
    let workerMs: number | undefined;
    let calculating = false;
    const loadingStarted = timing.now();
    try {
      const identityKey = JSON.stringify(["cohort", "persistent", mode, aid, statistic, period]);
      const loaded = await loadDynamicAverage(identityKey, async () => {
        if (process.env.PERSISTENT_COHORT_SNAPSHOT_BACKEND === "rust") {
          const nativeStarted = timing.now();
          calculating = true;
          try {
            const result = await computeCohortInBackground({
              kind: "persistent_snapshot", mode, args: [aid, statistic, period],
            }, (phases) => { queueMs = phases.queueMs; workerMs = phases.workerMs; });
            if (result?.identity?.aid === aid && result.identity.mode === mode && result.identity.cycleId === "persistent") {
              source = "stored";
              cohortMs = timing.elapsedMs(nativeStarted);
              return result;
            }
          } catch {
            // Missing/old workers or a failed read must not change the public
            // result. The enclosing dynamic-cache deadline still applies.
          }
          calculating = false;
          queueMs = workerMs = undefined;
        }
        const storeOpenStarted = timing.now();
        const [progressionStore, store] = await Promise.all([getProgressionStore(mode), getStore(mode)]);
        storeOpenMs = timing.elapsedMs(storeOpenStarted);
        if (!store) {
          throw new Error("Comparison storage is unavailable");
        }

        const storeReadStarted = timing.now();
        const snapshot = progressionStore ? await progressionStore.latest(aid).catch(() => null) : null;
        storeReadMs = timing.elapsedMs(storeReadStarted);
        let stats = snapshot?.stats;
        if (stats) {
          source = "stored";
        } else {
          source = "upstream";
          const profileStarted = timing.now();
          const profileResult = await getPublicProfile(aid, { mode });
          profileMs = timing.elapsedMs(profileStarted);
          if (!profileResult.profile) {
            throw new ComparisonProfileUnavailableError("Profile is not available for comparison");
          }
          stats = parseProfileStats(profileResult.profile, []);
        }

        const centerHours = Number(stats.hoursPlayed);
        const centerPmcRaids = Number(stats.pmcRaids);
        const playerMetrics = {
          kd_ratio: stats.kdRatio,
          pmc_kd_ratio: stats.pvpStatsKnown === true ? stats.pmcKdRatio : null,
          kills_per_raid: stats.killsPerRaid,
          killed_pmc_per_raid: stats.pvpStatsVersion === 1 && stats.pmcRaids > 0 && stats.pmcKilledPmc != null
            ? stats.pmcKilledPmc / stats.pmcRaids : null,
          pmc_survival_rate: stats.pmcSurvivalRate,
          longest_win_streak: stats.longestWinStreak,
          level: stats.level,
        };
        const cohortStarted = timing.now();
        calculating = true;
        cache = "miss";
        return computeCohortInBackground({
          kind: "persistent", mode,
          args: [centerHours, centerPmcRaids, aid, "hours", statistic, period, playerMetrics],
        }, (phases) => { queueMs = phases.queueMs; workerMs = phases.workerMs; })
          .finally(() => { cohortMs = timing.elapsedMs(cohortStarted); });
      }, Date.now(), { ttlMs: 60_000 });
      cache = loaded.cache;
      timing.finish({
        operation: "average_cohort", mode, outcome: "success", status: 200,
        source, cache, storage: "sqlite", profileMs, storeOpenMs, storeReadMs, cohortMs, queueMs, workerMs,
      });
      return NextResponse.json({ ...loaded.value, statistic, period }, {
        // Per-aid data, centers change slowly, 60s is within the server LRU staleness envelope.
        headers: statisticsCacheHeaders(loaded),
      });
    } catch (error) {
      if (error instanceof ComparisonProfileUnavailableError) {
        timing.finish({
          operation: "average_cohort", mode, outcome: "not_found", status: 404,
          source, storage: "sqlite", profileMs, storeOpenMs, storeReadMs,
        });
        return NextResponse.json({
          identity: { aid, mode, cycleId: "persistent" }, code: "profile_unavailable", error: error.message,
        }, { status: 404, headers: { "Cache-Control": "no-store" } });
      }
      if (error instanceof DynamicComputeTimeoutError) cohortMs ??= timing.elapsedMs(loadingStarted);
      console.error("persistent comparison cohort failed", error);
      timing.finish({
        operation: "average_cohort", mode: rawMode, outcome: "error", status: 503,
        ...(calculating || error instanceof DynamicComputeTimeoutError ? cohortFailureDiagnostic(error) : {}),
        source, cache, storage: "sqlite", profileMs, storeOpenMs, storeReadMs, cohortMs, queueMs, workerMs,
      });
      return NextResponse.json({
        identity: { aid, mode, cycleId: "persistent" },
        code: "comparison_unavailable",
        error: "Failed to compute comparison cohort",
      }, { status: 503, headers: { "Cache-Control": "no-store" } });
    }
  }

  const dimension = parseDimension(params.get("dimension"));
  const centerValue = params.get("center");
  const center = Number(centerValue);
  const excludeAid = Number(params.get("excludeAid"));
  if (!dimension) {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid dimension" }, { status: 400 });
  }
  if (centerValue == null || centerValue === "" || !Number.isFinite(center) || center < 0) {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Center must be finite and non-negative" }, { status: 400 });
  }
  if (
    !params.has("excludeAid") ||
    !Number.isSafeInteger(excludeAid) ||
    excludeAid <= 0
  ) {
    timing.finish({ operation: "average_cohort", mode: rawMode, outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "excludeAid must be a positive integer" }, { status: 400 });
  }

  const storeOpenStarted = timing.now();
  const store = await getStore(rawMode).catch((error) => {
    timing.finish({
      operation: "average_cohort", mode: rawMode, outcome: "error", status: 500,
      storage: "unavailable", storeOpenMs: timing.elapsedMs(storeOpenStarted),
    });
    throw error;
  });
  const storeOpenMs = timing.elapsedMs(storeOpenStarted);
  if (!store) {
    const noActivity = center === 0;
    const response = NextResponse.json({
      dimension,
      center,
      target: 20,
      required: 20,
      targetN: 20,
      twoDimensional: true,
      percent: noActivity ? 10 : 30,
      bounds: noActivity ? { min: 0, max: 0 } : boundsAtThirtyPercent(dimension, center),
      n: 0,
      strategy: "matched",
      quality: "unavailable",
      reason: noActivity ? "no_activity" : "above_coverage",
      averages: emptyAverages(),
      statistic,
      period,
    });
    timing.finish({
      operation: "average_cohort", mode: rawMode, outcome: "unavailable", status: 200,
      storage: "unavailable", storeOpenMs,
    });
    return response;
  }

  let cohortMs: number | undefined;
  try {
    const cohortStarted = timing.now();
    const cohort = await store.cohort(
      dimension,
      center,
      excludeAid,
      statistic,
      period,
    ).finally(() => {
      cohortMs = timing.elapsedMs(cohortStarted);
    });
    const response = NextResponse.json({ ...cohort, statistic, period }, {
      headers: { "Cache-Control": "public, max-age=60" },
    });
    timing.finish({
      operation: "average_cohort", mode: rawMode, outcome: "success", status: 200,
      storage: "sqlite", storeOpenMs, cohortMs,
    });
    return response;
  } catch (error) {
    console.error("average cohort failed", error);
    timing.finish({
      operation: "average_cohort", mode: rawMode, outcome: "error", status: 500,
      storage: "sqlite", storeOpenMs, cohortMs,
    });
    return NextResponse.json({ error: "Failed to compute comparison cohort" }, { status: 500 });
  }
}
