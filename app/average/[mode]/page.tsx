import { connection } from "next/server";
import { notFound } from "next/navigation";
import LegacyAveragePage from "@/app/average/page";
import ArenaAverage from "@/components/ArenaAverage";
import ModeUnavailable from "@/components/ModeUnavailable";
import { resolvePublicSeason } from "@/lib/seasonal/public-cycles";
import { loadSeasonalCycleConfig } from "@/lib/seasonal/config";
import { cumulativeLevelBands } from "@/lib/seasonal/ui";
import { PLAYER_LEVELS_V2026_07_22 } from "@/lib/tarkov-api";
import { gameModeFromAppRoute } from "@/types/seasonal";

interface Props {
  params: Promise<{ mode: string }>;
  searchParams: Promise<{ cycle?: string | string[] }>;
}

export default async function CanonicalAveragePage({ params, searchParams }: Props) {
  await connection();
  const { mode: routeMode } = await params;
  const mode = gameModeFromAppRoute(routeMode);
  if (!mode) notFound();
  // Level bands are presentation metadata for the below-the-fold progression
  // chart. Do not block the mode switch on the remote reference fetch: the
  // chart can render from the known-good local snapshot while the average
  // profile request starts immediately.
  const levelBands = cumulativeLevelBands(PLAYER_LEVELS_V2026_07_22);
  const availableSeasonalCycle = loadSeasonalCycleConfig();
  if (mode === "regular" || mode === "pve") {
    return <LegacyAveragePage mode={mode} levelBands={levelBands} seasonalCycleId={availableSeasonalCycle?.cycleId} />;
  }
  if (mode === "arena") return <ArenaAverage seasonalCycleId={availableSeasonalCycle?.cycleId} />;
  const requestedCycle = (await searchParams).cycle;
  const cycle = (await resolvePublicSeason(requestedCycle || availableSeasonalCycle?.cycleId))?.cycle;
  if (!cycle || Array.isArray(requestedCycle)) {
    return <ModeUnavailable seasonal />;
  }
  return <LegacyAveragePage mode="seasonal" cycleId={cycle.cycleId} seasonalCycleId={cycle.cycleId} levelBands={levelBands} />;
}
