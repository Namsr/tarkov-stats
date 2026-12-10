import { NextRequest, NextResponse } from "next/server";
import { leaderboardSorts } from "@/lib/leaderboard/display";
import { normalizeOverlayRank, type OverlayStats } from "@/lib/obs-overlay";
import { ARENA_MODE_KEYS } from "@/types/arena";
import type { LeaderboardPageResponse, LeaderboardRow, LeaderboardSort } from "@/types/leaderboard";

export const runtime = "nodejs";

// Local UI preview only. Read the unfocused public board, not the route that
// temporarily inserts a selected player's counters into its publication.
const MODES = ["regular", "pve", "arena", "pvp-season"] as const;
const ORIGIN = "https://tarkovstats.online";
const headers = { "Cache-Control": "no-store" };

function number(value: number | null | undefined) {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function tableValue(row: LeaderboardRow, sort: LeaderboardSort) {
  if (sort === "primary") return number(row.score);
  if (sort === "score") return number(row.stats.performanceScore);
  if (sort === "kd" && row.stats.deathless) return null;
  return number(row.stats[sort]);
}

function unavailable(status: number) {
  return new NextResponse(null, { status, headers });
}

export async function GET(request: NextRequest) {
  if (process.env.NODE_ENV !== "development") return unavailable(404);
  const params = request.nextUrl.searchParams;
  const mode = MODES.find((option) => option === params.get("mode"));
  const rawArenaMode = params.get("arenaMode");
  const arenaMode = ARENA_MODE_KEYS.find((option) => option === (rawArenaMode ?? "blastGang"));
  if (!mode || !arenaMode || (mode !== "arena" && rawArenaMode !== null) ||
    ["mode", "arenaMode", "sort"].some((key) => params.getAll(key).length > 1)) return unavailable(400);
  const sort = leaderboardSorts(mode, arenaMode).find((option) => option === params.get("sort"));
  if (!sort) return unavailable(400);

  try {
    const search = new URLSearchParams({ mode, sort, limit: "10" });
    if (mode === "arena") search.set("arenaMode", arenaMode);
    const result = await fetch(ORIGIN + "/api/leaderboard?" + search, {
      next: { revalidate: 120 }, signal: AbortSignal.timeout(7_500),
    });
    if (!result.ok) return unavailable(result.status === 404 ? 404 : 503);
    const source = await result.json() as LeaderboardPageResponse;
    for (const row of source.top) {
      if (!row.nickname?.trim() || row.status === "excluded" || row.status === "insufficient_sample" ||
          (sort === "primary" && row.status !== "ranked")) continue;
      const place = sort === "primary" ? row.primaryRank : row.position;
      if (typeof place !== "number" || !Number.isSafeInteger(place) || place < 1) continue;
      const value = tableValue(row, sort);
      const kdDeathlessKills = sort === "kd" && row.stats.deathless ? number(row.stats.kills) : null;
      if (value === null && (!kdDeathlessKills || !Number.isSafeInteger(kdDeathlessKills))) continue;
      const rank = sort === "primary" ? normalizeOverlayRank(place, source.meta.rankedCount) : null;
      if (sort === "primary" && !rank) continue;

      const isArp = sort === "primary" && mode === "arena" && arenaMode === "blastGang";
      const bestArp = isArp ? number(row.stats.bestArp) : null;
      const arpRankSource = isArp ? row.stats.arpSource : null;
      const data: OverlayStats = {
        nickname: row.nickname,
        // The leaderboard API only exposes the primary board's denominator.
        // Never attach that count to an ordinal from a different order.
        ...(rank ? { ranks: { [sort]: rank } } : { observedPlaces: { [sort]: place } }),
        rankValues: value === null ? {} : { [sort]: value },
        ...(kdDeathlessKills !== null ? { kdDeathlessKills } : {}),
        ...(bestArp !== null ? { bestArp } : {}),
        ...(arpRankSource === "current" || arpRankSource === "best" ? { arpRankSource } : {}),
      };
      return NextResponse.json(data, { headers });
    }
    return unavailable(404);
  } catch {
    return unavailable(503);
  }
}
