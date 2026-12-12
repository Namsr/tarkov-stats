import { NextRequest, NextResponse } from "next/server";
import { parseAverageStatistic } from "@/lib/db";
import { createRequestTiming } from "@/lib/observability/request-timing";
import { ARENA_PARSER_VERSION } from "@/lib/arena/service";
import { computeCohortInBackground } from "@/lib/cohort-worker";
import {
  ARENA_MODE_KEYS,
  type ArenaCohortResult,
  type ArenaModeKey,
  type ArenaStatistic,
} from "@/types/arena";
import {
  readAverageMatches,
  shouldFallbackToPopulation,
  toArenaPopulationCohort,
} from "@/components/arena-ui";
import { loadDynamicAverage, statisticsCacheHeaders } from "@/lib/average-dynamic-cache";
import {
  arenaAverageCacheKey,
  arenaAverageCacheVersion,
  arenaCohortCacheKey,
  loadCachedArenaAverage,
} from "@/lib/arena-average-cache";
import { readAveragePublication, standardArenaVariant } from "@/lib/average-publication";

export const runtime = "nodejs";

export type ArenaModeBaselinesPurpose = "matches" | "comparison";

function isPurpose(value: string | null): value is ArenaModeBaselinesPurpose {
  return value === "matches" || value === "comparison";
}

function parseModes(value: string | null): ArenaModeKey[] | null {
  if (value == null) return [...ARENA_MODE_KEYS];
  const modes = value.split(",").map((mode) => mode.trim()).filter((mode) => mode !== "");
  if (modes.length === 0) return null;
  const seen = new Set<string>();
  const parsed: ArenaModeKey[] = [];
  for (const mode of modes) {
    if (!(ARENA_MODE_KEYS as readonly string[]).includes(mode) || seen.has(mode)) return null;
    seen.add(mode);
    parsed.push(mode as ArenaModeKey);
  }
  return parsed;
}

/**
 * Population cohort for one mode. Prefers the pre-materialized publication
 * (the same payload `publicationOnly=1` serves) and computes the average
 * live when publications are disabled, still warming, or predate
 * averageMatches, so mode bars keep their markers instead of silently
 * falling back to the legacy max-scale.
 */
async function populationCohort(
  aid: number,
  mode: ArenaModeKey,
  statistic: ArenaStatistic,
  needsMatches: boolean,
  cacheVersion: number,
  metadata: Array<{ stale: boolean; generatedAt: number }>,
): Promise<ArenaCohortResult | null> {
  const publication = await readAveragePublication<Record<string, unknown>>(
    "arena",
    standardArenaVariant(mode, statistic),
  );
  if (publication) {
    const cohort = toArenaPopulationCohort(
      { mode: "arena", schemaVersion: ARENA_PARSER_VERSION, ...publication.payload },
      aid,
      mode,
      statistic,
      ARENA_PARSER_VERSION,
    );
    const matches = readAverageMatches(cohort);
    const hasRequiredMatches = matches != null && matches.value !== null && matches.count >= 20;
    if (cohort && !shouldFallbackToPopulation(cohort) && (!needsMatches || hasRequiredMatches)) {
      metadata.push({ stale: publication.stale, generatedAt: publication.generatedAt });
      return cohort;
    }
  }
  // Same versioned LRU key and same tagged loader as GET /api/average, so the
  // two routes share one entry: a sync that bumps the population version
  // retires it instead of leaving a pre-sync cohort in place for the TTL.
  // `cacheVersion` is the one the batch already read for the per-aid cohorts,
  // so both halves of a response describe the same population.
  const dynamicKey = arenaAverageCacheKey(mode, statistic, "matches", "players", [null, null, null, null], cacheVersion);
  const loaded = await loadDynamicAverage(dynamicKey, () =>
    loadCachedArenaAverage(mode, statistic, "matches", "players", null, null, null, null, cacheVersion), Date.now(), {
      fallbackKey: JSON.stringify([ARENA_PARSER_VERSION, arenaAverageCacheKey(mode, statistic, "matches", "players", [null, null, null, null], 0)]),
    });
  metadata.push(loaded);
  if (!loaded.value) return null;
  return toArenaPopulationCohort(
    { mode: "arena", schemaVersion: ARENA_PARSER_VERSION, ...loaded.value },
    aid,
    mode,
    statistic,
    ARENA_PARSER_VERSION,
  );
}

async function comparisonCohort(
  aid: number,
  mode: ArenaModeKey,
  statistic: ArenaStatistic,
  needsMatches: boolean,
  cacheVersion: number,
  metadata: Array<{ stale: boolean; generatedAt: number }>,
  scheduling: "interactive" | "batch",
): Promise<ArenaCohortResult | null> {
  // Same LRU key as GET /api/average/cohort, so batch and single requests share entries.
  const loaded = await loadDynamicAverage(
    arenaCohortCacheKey(aid, mode, statistic, cacheVersion),
    () => computeCohortInBackground({ kind: "arena", args: [aid, mode, statistic] }, undefined, scheduling),
    Date.now(), { fallbackKey: JSON.stringify([ARENA_PARSER_VERSION, arenaCohortCacheKey(aid, mode, statistic, 0)]) },
  );
  metadata.push(loaded);
  const cohort = loaded.value;
  if (!cohort) return null;
  if (!shouldFallbackToPopulation(cohort)) return cohort;
  return (await populationCohort(aid, mode, statistic, needsMatches, cacheVersion, metadata).catch(() => null)) ?? cohort;
}

async function batchResponse(request: NextRequest, timing: ReturnType<typeof createRequestTiming>) {
  const params = request.nextUrl.searchParams;
  const requestedAid = params.get("aid");
  const aid = Number(requestedAid);
  const statistic = parseAverageStatistic(params.get("statistic"));
  const purposeParam = params.get("purpose");
  const purpose: ArenaModeBaselinesPurpose = purposeParam == null ? "comparison" : purposeParam as ArenaModeBaselinesPurpose;
  const modes = parseModes(params.get("arenaModes"));
  if (
    !requestedAid || !Number.isSafeInteger(aid) || aid <= 0 ||
    (statistic !== "trimmed_mean" && statistic !== "median") ||
    !isPurpose(purpose) ||
    !modes
  ) {
    timing.finish({ operation: "average_cohort", mode: "arena", outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid Arena baselines query" }, { status: 400 });
  }
  timing.setRequestContext({ aid });
  const selectedPurpose: ArenaModeBaselinesPurpose = purpose;
  let cohortMs: number | undefined;
  try {
    // One read per request, shared by the per-aid cohort keys and by the
    // population fallback they can both reach, so one response never mixes two
    // population versions.
    const cacheVersion = await arenaAverageCacheVersion();
    const batchStarted = timing.now();
    const metadata: Array<{ stale: boolean; generatedAt: number }> = [];
    const entries = await Promise.all(modes.map(async (mode) => {
      try {
        const cohort = await comparisonCohort(
          aid,
          mode,
          statistic,
          selectedPurpose === "matches",
          cacheVersion,
          metadata,
          modes.length > 1 ? "batch" : "interactive",
        );
        return [mode, cohort] as const;
      } catch {
        return [mode, null] as const;
      }
    })).finally(() => {
      cohortMs = timing.elapsedMs(batchStarted);
    });
    const cohorts = Object.fromEntries(entries) as Record<ArenaModeKey, ArenaCohortResult | null>;
    if (entries.every(([, cohort]) => cohort == null)) {
      timing.finish({ operation: "average_cohort", mode: "arena", outcome: "unavailable", status: 503, cohortMs });
      return NextResponse.json({
        identity: { aid, mode: "arena", cycleId: "persistent" },
        code: "comparison_unavailable",
        error: "Arena comparison storage is unavailable",
      }, { status: 503, headers: { "Cache-Control": "no-store" } });
    }
    const unavailable = entries.filter(([, cohort]) => cohort == null).map(([mode]) => mode);
    timing.finish({ operation: "average_cohort", mode: "arena", outcome: "success", status: 200, cohortMs });
    // Per-aid data, same 60s envelope as the single-cohort route.
    return NextResponse.json({
      gameMode: "arena",
      schemaVersion: ARENA_PARSER_VERSION,
      aid,
      statistic,
      purpose: selectedPurpose,
      cohorts,
      unavailable,
    }, {
      headers: statisticsCacheHeaders({
        stale: unavailable.length > 0 || metadata.some((entry) => entry.stale),
        generatedAt: Math.min(Date.now(), ...metadata.map((entry) => entry.generatedAt)),
      }),
    });
  } catch (error) {
    console.error("Arena baselines batch failed", error);
    timing.finish({ operation: "average_cohort", mode: "arena", outcome: "error", status: 503, cohortMs });
    return NextResponse.json({
      identity: { aid, mode: "arena", cycleId: "persistent" },
      code: "comparison_unavailable",
      error: "Failed to compute Arena mode baselines",
    }, { status: 503, headers: { "Cache-Control": "no-store" } });
  }
}

export async function GET(request: NextRequest) {
  const timing = createRequestTiming();
  timing.setRequestContext({ host: request.headers.get("x-forwarded-host") ?? request.headers.get("host"), requestId: request.headers.get("x-request-id") });
  const rawMode = request.nextUrl.searchParams.get("mode") ?? "regular";
  if (rawMode !== "arena") {
    timing.finish({ operation: "average_cohort", outcome: "invalid", status: 400 });
    return NextResponse.json({ error: "Invalid game mode" }, { status: 400 });
  }
  return batchResponse(request, timing);
}
