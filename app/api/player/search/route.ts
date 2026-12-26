import { NextRequest, NextResponse } from "next/server";
import {
  getPlayerIndexStore,
  type PersistentPlayerIndexMode,
  type PlayerIndexResult,
} from "@/lib/db";
import { getRateLimitHeaders } from "@/lib/rate-limiter";
import { readNativeIndexBatch, readNativeNicknameIndex, readNativeSeasonalIndex } from "@/lib/nickname-index-worker";
import { getClientIp } from "@/lib/client-ip";
import { createRequestTiming } from "@/lib/observability/request-timing";
import { groupPlayerSearchResults, type PlayerSearchIndexMatch } from "@/lib/player-search";
import { resolvePublicSeason } from "@/lib/seasonal/public-cycles";
import { isSeasonalRolloutReady, loadSeasonalCycleConfig } from "@/lib/seasonal/config";
import { getSeasonalPlayerIndexStore } from "@/lib/seasonal/search-index";
import type { GameMode } from "@/types/seasonal";

export const runtime = "nodejs";

const NICKNAME_RE = /^[a-zA-Z0-9_-]{1,15}$/;
const SEARCH_LIMIT = 12;
const SEARCH_MODES = ["regular", "pve", "arena", "seasonal"] as const;
type SearchMode = GameMode | "all";

function searchMode(value: string | null): SearchMode | null {
  if (value === null || value === "all") return "all";
  return SEARCH_MODES.includes(value as GameMode) ? value as GameMode : null;
}

async function searchPersistentMode(
  mode: PersistentPlayerIndexMode,
  nickname: string,
  aids?: readonly number[],
  fromBatch?: PlayerIndexResult[] | null,
): Promise<{ available: boolean; matches: PlayerSearchIndexMatch[] }> {
  if (aids?.length === 0) return { available: true, matches: [] };
  let rows = fromBatch === undefined ? await readNativeNicknameIndex(mode, aids ?? nickname) : fromBatch;
  if (rows === null) {
    if (process.env.PLAYER_INDEX_BACKEND === "rust") return { available: false, matches: [] };
    const index = await getPlayerIndexStore(mode);
    if (!index || !(await index.isReady())) return { available: false, matches: [] };
    rows = aids ? await index.byIds(aids) : await index.search(nickname, SEARCH_LIMIT);
  }
  return {
    available: true,
    matches: rows.map((row: PlayerIndexResult) => ({
      aid: row.aid,
      name: row.name,
      mode,
      cycleId: "persistent",
      updatedAt: row.updatedAt,
    })),
  };
}

async function searchSeasonalMode(
  nickname: string,
  selectedCycle: string | null,
  aids?: readonly number[],
  fromBatch?: PlayerIndexResult[] | null,
): Promise<{ available: boolean; matches: PlayerSearchIndexMatch[] }> {
  const cycle = selectedCycle ? (await resolvePublicSeason(selectedCycle))?.cycle : loadSeasonalCycleConfig();
  if (!cycle || (!selectedCycle && !isSeasonalRolloutReady())) return { available: false, matches: [] };
  if (aids?.length === 0) return { available: true, matches: [] };
  let rows = fromBatch === undefined ? await readNativeSeasonalIndex(cycle.cycleId, aids ?? nickname) : fromBatch;
  if (rows === null) {
    if (process.env.SEASONAL_PLAYER_INDEX_BACKEND === "rust") return { available: false, matches: [] };
    const index = await getSeasonalPlayerIndexStore(cycle.cycleId);
    if (!index || !(await index.isReady())) return { available: false, matches: [] };
    rows = aids ? await index.byIds(aids) : await index.search(nickname, SEARCH_LIMIT);
  }
  return {
    available: true,
    matches: rows.map((row) => ({
      aid: row.aid,
      name: row.name,
      mode: "seasonal",
      cycleId: cycle.cycleId,
      updatedAt: row.updatedAt,
    })),
  };
}

export async function GET(request: NextRequest) {
  const timing = createRequestTiming();
  timing.setRequestContext({
    host: request.headers.get("x-forwarded-host") ?? request.headers.get("host"),
  });
  const ip = getClientIp(request);

  const { allowed, headers } = getRateLimitHeaders(ip, { bucket: "search", max: 120 });
  // `getRateLimitHeaders` no longer emits anything, which used to leave the
  // 429/503/502 paths with no Cache-Control at all and a shared cache free to
  // store and replay a rate-limit or outage error for another visitor.
  const noStore = { ...headers, "Cache-Control": "no-store" };
  if (!allowed) {
    timing.finish({ operation: "player_search", outcome: "rate_limited", status: 429 });
    return NextResponse.json(
      { error: "Rate limit exceeded" },
      { status: 429, headers: noStore }
    );
  }

  const names = request.nextUrl.searchParams.getAll("name");
  const modes = request.nextUrl.searchParams.getAll("mode");
  const name = names[0]?.trim();
  const mode = searchMode(modes[0] ?? null);
  if (names.length !== 1 || modes.length > 1 || !name || !NICKNAME_RE.test(name) || !mode) {
    timing.finish({ operation: "player_search", outcome: "invalid", status: 400 });
    return NextResponse.json(
      { error: "Invalid nickname. Use alphanumeric characters, dashes, or underscores (1-15 chars)." },
      { status: 400, headers: noStore }
    );
  }

  try {
    const selectedCycle = mode === "seasonal" ? request.nextUrl.searchParams.get("cycle") : null;
    const requestedModes = mode === "all"
      ? SEARCH_MODES.filter((requestedMode) => requestedMode !== "seasonal" || isSeasonalRolloutReady())
      : [mode];
    const cycleId = requestedModes.includes("seasonal") ? loadSeasonalCycleConfig()?.cycleId ?? null : null;
    const batch = mode === "all" ? await readNativeIndexBatch(requestedModes, cycleId, name) : null;
    const settled = await Promise.allSettled(requestedModes.map((requestedMode) => {
      const rows = batch ? batch[requestedMode] ?? null : undefined;
      return requestedMode === "seasonal"
        ? searchSeasonalMode(name, selectedCycle, undefined, rows)
        : searchPersistentMode(requestedMode, name, undefined, rows);
    }));
    const available = settled.flatMap((result) =>
      result.status === "fulfilled" && result.value.available ? [result.value] : []
    );
    if (available.length === 0 || available.length !== requestedModes.length) {
      timing.finish({ operation: "player_search", outcome: "unavailable", status: 503 });
      return NextResponse.json(
        { error: "Player nickname index is not ready" },
        { status: 503, headers: noStore }
      );
    }
    const matched = groupPlayerSearchResults(
      available.flatMap((result) => result.matches),
      name,
      SEARCH_LIMIT,
    );
    // Once an account matches, include its other modes even when their
    // nicknames differ. Otherwise a newer profile could never be selected.
    const aids = matched.map((player) => player.aid);
    const hydration = mode === "all" && aids.length ? await readNativeIndexBatch(requestedModes, cycleId, aids) : null;
    const profiles = await Promise.all(requestedModes.map((requestedMode) => {
      const rows = hydration ? hydration[requestedMode] ?? null : undefined;
      return requestedMode === "seasonal"
        ? searchSeasonalMode(name, selectedCycle, aids, rows)
        : searchPersistentMode(requestedMode, name, aids, rows);
    }));
    if (profiles.some(profile => !profile.available)) {
      timing.finish({ operation: "player_search", outcome: "unavailable", status: 503 });
      return NextResponse.json(
        { error: "Player nickname index is not ready" },
        { status: 503, headers: noStore }
      );
    }
    const results = groupPlayerSearchResults(profiles.flatMap((result) => result.matches), name, SEARCH_LIMIT);
    const exact = results.find((player) =>
      player.profiles.some((profile) => profile.name.trim().toLowerCase() === name.toLowerCase())
    );
    timing.setRequestContext({ aid: exact?.aid, nickname: exact?.name ?? null });
    timing.finish({
      operation: "player_search",
      mode: mode === "all" ? undefined : mode,
      outcome: results.length ? "success" : "not_found",
      status: 200,
      source: "index",
    });
    return NextResponse.json(results, { headers: noStore });
  } catch {
    timing.finish({ operation: "player_search", outcome: "error", status: 502 });
    return NextResponse.json(
      { error: "Failed to search players" },
      { status: 502, headers: noStore }
    );
  }
}
