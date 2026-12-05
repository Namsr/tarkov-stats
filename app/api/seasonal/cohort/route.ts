import { NextRequest, NextResponse } from "next/server";
import { statisticsCacheHeaders } from "@/lib/average-dynamic-cache";
import {
  parseAveragePeriod,
  parseAverageStatistic,
  parseDimension,
} from "@/lib/db";
import { createRequestTiming } from "@/lib/observability/request-timing";
import { resolvePublicSeason } from "@/lib/seasonal/public-cycles";
import { querySeasonalComparisonCohort } from "@/lib/seasonal/comparison-cohort";
import { normalizeCycleId } from "@/types/seasonal";
import { parsePlayerId } from "@/lib/player-id";

export const runtime = "nodejs";

export async function GET(request: NextRequest) {
  const timing = createRequestTiming();
  const params = request.nextUrl.searchParams;
  const aid = parsePlayerId(params.get("aid") ?? "");
  const cycleId = normalizeCycleId(params.get("cycle"), "seasonal");
  const identity = {
    aid: aid ?? 0,
    mode: "seasonal" as const,
    cycleId: cycleId ?? params.get("cycle") ?? "",
  };
  timing.setRequestContext({ aid: aid ?? undefined, cycleId: cycleId ?? undefined, requestId: request.headers.get("x-request-id") });

  if ((params.has("mode") && params.get("mode") !== "seasonal") || aid === null || cycleId === null) {
    timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "invalid", status: 400 });
    return NextResponse.json({ identity, error: "aid and cycle are required" }, { status: 400 });
  }
  const statistic = parseAverageStatistic(params.get("statistic"));
  const period = parseAveragePeriod(params.get("period"));
  const dimension = parseDimension(params.get("dimension"));
  if (!statistic || !period || !dimension) {
    timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "invalid", status: 400 });
    return NextResponse.json({ identity, error: "Invalid comparison parameters" }, { status: 400 });
  }

  try {
    const season = await resolvePublicSeason(cycleId);
    if (!season || (season.archiveAt === null && request.nextUrl.pathname.endsWith("/archive"))) {
      timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "unavailable", status: 404 });
      return NextResponse.json({
        identity,
        code: "cycle_unavailable",
        error: "Seasonal cycle is unavailable",
      }, { status: 404, headers: { "Cache-Control": "no-store" } });
    }
    const cohortStarted = timing.now();
    const lookup = await querySeasonalComparisonCohort({
      aid,
      cycleId,
      dimension,
      statistic,
      period,
      now: season.archiveAt ?? undefined,
      revision: /^[a-zA-Z0-9-]{1,64}$/.test(request.nextUrl.searchParams.get("revision") ?? "")
        ? request.nextUrl.searchParams.get("revision")! : undefined,
    });
    const cohortMs = timing.elapsedMs(cohortStarted);
    if (!lookup.available) {
      timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "error", status: 503,
        source: "stored", cache: lookup.cache, storage: "unavailable", cohortMs });
      return NextResponse.json({
        identity,
        code: "comparison_unavailable",
        error: "Comparison storage is unavailable",
      }, { status: 503, headers: { "Cache-Control": "no-store" } });
    }
    if (!lookup.result) {
      timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "not_found", status: 404,
        source: "stored", cache: lookup.cache, storage: "sqlite", cohortMs });
      return NextResponse.json({
        identity,
        code: "profile_unavailable",
        error: "Seasonal profile is not available for comparison",
      }, { status: 404, headers: { "Cache-Control": "no-store" } });
    }
    timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "success", status: 200,
      source: "stored", cache: lookup.cache, storage: "sqlite", cohortMs });
    return NextResponse.json({ ...lookup.result, percentiles: null, statistic, period }, {
      headers: statisticsCacheHeaders({ stale: lookup.stale ?? false, generatedAt: lookup.generatedAt ?? Date.now() }),
    });
  } catch (error) {
    console.error("Seasonal comparison cohort failed", error);
    timing.finish({ operation: "average_cohort", mode: "seasonal", outcome: "error", status: 503 });
    return NextResponse.json({
      identity,
      code: "comparison_unavailable",
      error: "Failed to compute comparison cohort",
    }, { status: 503, headers: { "Cache-Control": "no-store" } });
  }
}
