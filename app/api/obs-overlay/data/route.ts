import { NextRequest, NextResponse } from "next/server";
import { getClientIp } from "@/lib/client-ip";
import { leaderboardScope } from "@/lib/leaderboard/config";
import { leaderboardSorts } from "@/lib/leaderboard/display";
import { leaderboardRuntime } from "@/lib/leaderboard/runtime";
import type { OverlayStats } from "@/lib/obs-overlay";
import { checkRateLimit } from "@/lib/rate-limiter";
import { ARENA_MODE_KEYS } from "@/types/arena";
import type { LeaderboardRow, LeaderboardSort } from "@/types/leaderboard";
import { isGameMode } from "@/types/seasonal";

export const runtime = "nodejs";

const NO_STORE = { "Cache-Control": "no-store" };
const PUBLIC_CACHE = { "Cache-Control": "public, max-age=60, s-maxage=60" };

function invalid(status: 400 | 404 | 503) {
  return NextResponse.json({ error: status === 400 ? "invalid_overlay_target" : "overlay_data_unavailable" },
    { status, headers: NO_STORE });
}

function nonNegative(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function metricValue(subject: LeaderboardRow, sort: LeaderboardSort): number | null {
  if (sort === "primary") return nonNegative(subject.score);
  if (sort === "score") return nonNegative(subject.stats.performanceScore);
  if (sort === "kd" && subject.stats.deathless) return null;
  return nonNegative(subject.stats[sort]);
}

export async function GET(request: NextRequest) {
  const params = request.nextUrl.searchParams;
  const rawId = params.get("aid") ?? "";
  const aid = Number(rawId);
  const mode = params.get("mode");
  const cycleId = params.get("cycleId");
  const requestedArenaMode = params.get("arenaMode");
  const arenaMode = ARENA_MODE_KEYS.find((mode) => mode === (requestedArenaMode ?? "blastGang"));
  if (!/^[1-9]\d{0,15}$/.test(rawId) || !Number.isSafeInteger(aid) || !isGameMode(mode) ||
      ["aid", "mode", "cycleId", "arenaMode", "sort"].some((key) => params.getAll(key).length > 1) ||
      !arenaMode || (mode !== "arena" && requestedArenaMode !== null) ||
      (cycleId !== null && !/^[a-z0-9][a-z0-9._-]{0,63}$/i.test(cycleId)) ||
      (mode !== "seasonal" && cycleId !== null && cycleId !== "persistent")) return invalid(400);

  const boardMode = mode === "seasonal" ? "pvp-season" : mode;
  const defaultSort = mode === "arena" && arenaMode === "lastHero" ? "killsPerMatch" : "primary";
  const sort = leaderboardSorts(boardMode, arenaMode).find((key) => key === (params.get("sort") ?? defaultSort));
  if (!sort) return invalid(400);
  if (!checkRateLimit(getClientIp(request), { bucket: "obs-overlay-data", max: 30 }).allowed) {
    return NextResponse.json({ error: "overlay_rate_limited" }, {
      status: 429, headers: { ...NO_STORE, "Retry-After": "60" },
    });
  }

  try {
    const scope = leaderboardScope(boardMode, mode === "arena" ? arenaMode : null);
    if (!scope || (boardMode === "pvp-season" && cycleId !== null && cycleId !== scope.cycleId)) return invalid(404);
    const runtime = await leaderboardRuntime(scope);
    if (!runtime) return invalid(503);
    // Use the published snapshot only; no profile reads or newly scored candidate.
    // The existing reader checks exclusions in the relevant live tables.
    const board = runtime.reader.readRank(scope, aid);
    const subject = board?.subject;
    if (!board || !subject?.nickname || subject.status === "excluded" || subject.status === "insufficient_sample") return invalid(404);

    const value = metricValue(subject, sort);
    const kdDeathlessKills = sort === "kd" && subject.stats.deathless ? nonNegative(subject.stats.kills) : null;
    if (value === null && (!kdDeathlessKills || !Number.isSafeInteger(kdDeathlessKills))) return invalid(404);
    const { generation, generatedAt, rankedCount } = board.meta;
    const rank = sort === "primary"
      ? subject.status === "ranked" && Number.isSafeInteger(subject.primaryRank) && subject.primaryRank! >= 1 &&
        Number.isSafeInteger(rankedCount) && subject.primaryRank! <= rankedCount
        ? { place: subject.primaryRank!, population: rankedCount } : null
      : runtime.reader.readPublishedMetricRank(scope, aid, sort, generation, generatedAt);
    if (!rank) return invalid(404);

    const isArp = sort === "primary" && boardMode === "arena" && arenaMode === "blastGang";
    const bestArp = isArp ? nonNegative(subject.stats.bestArp) : null;
    const arpRankSource = isArp ? subject.stats.arpSource : null;
    return NextResponse.json({
      nickname: subject.nickname,
      ranks: { [sort]: rank },
      rankValues: value === null ? {} : { [sort]: value },
      ...(kdDeathlessKills !== null ? { kdDeathlessKills } : {}),
      ...(bestArp !== null ? { bestArp } : {}),
      ...(arpRankSource === "current" || arpRankSource === "best" ? { arpRankSource } : {}),
    } satisfies OverlayStats, { headers: PUBLIC_CACHE });
  } catch {
    return invalid(503);
  }
}
