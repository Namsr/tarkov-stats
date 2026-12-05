import { Suspense } from "react";
import { notFound } from "next/navigation";
import { connection } from "next/server";
import RegularPlayer from "@/components/RegularPlayer";
import ModeUnavailable from "@/components/ModeUnavailable";
import { ProfileShellLoading } from "@/components/ProfileShell";
import SeasonalPlayer from "@/components/SeasonalPlayer";
import { configuredPublicCycles, resolvePublicSeason } from "@/lib/seasonal/public-cycles";
import { getSeasonalStore } from "@/lib/seasonal/storage";
import { presentSeasons } from "@/lib/seasonal/presentation";
import { cumulativeLevelBands } from "@/lib/seasonal/ui";
import { PLAYER_LEVELS_V2026_07_22 } from "@/lib/tarkov-api";
import { parsePlayerId } from "@/lib/player-id";
import { gameModeFromAppRoute } from "@/types/seasonal";
import { readLatestRegularSnapshot } from "@/lib/progression-db";
import { regularProfileOverview } from "@/lib/regular-profile-overview";

interface Props {
  params: Promise<{ segments?: string[] }>;
  searchParams: Promise<{ cycle?: string | string[]; radarDemo?: string | string[] }>;
}

export default async function CanonicalPlayerPage({ params, searchParams }: Props) {
  await connection();
  const route = await params;
  const query = await searchParams;
  const segments = route.segments ?? [];
  const routeMode = segments.length === 1 ? "regular" : segments[0];
  const mode = gameModeFromAppRoute(routeMode);
  const aid = segments.length === 1 ? segments[0] : segments[1];
  if (segments.length < 1 || segments.length > 2 || !aid || !mode) notFound();
  const parsedAid = parsePlayerId(aid);
  if (parsedAid === null) notFound();
  if (mode !== "seasonal") {
    const savedRegular = mode === "regular"
      ? await readLatestRegularSnapshot(parsedAid)
      : null;
    return (
      <RegularPlayer
        key={`${mode}:${aid}`}
        aid={aid}
        radarDemo={query.radarDemo}
        mode={mode}
        initialOverview={savedRegular ? regularProfileOverview(savedRegular.stats) : undefined}
      />
    );
  }
  const configuration = configuredPublicCycles();
  if (!configuration || Array.isArray(query.cycle)) return <ModeUnavailable seasonal />;
  const { current, now } = configuration;
  const store = await getSeasonalStore();
  const previous = await store?.listPlayerCycles(parsedAid, Math.min(current.startsAt, now)) ?? [];
  const publicCurrent = await resolvePublicSeason(current.cycleId, configuration);
  const currentProfile = !query.cycle && previous.length > 0 && publicCurrent
    ? await store?.getProfile({ mode: "seasonal", cycleId: current.cycleId, aid: parsedAid })
    : null;
  const selected = query.cycle ?? (currentProfile ? current.cycleId : previous[0]?.cycleId ?? current.cycleId);
  const season = selected === current.cycleId
    ? publicCurrent
    : previous.some((cycle) => cycle.cycleId === selected) ? await resolvePublicSeason(selected, configuration) : null;
  if (!season) return <ModeUnavailable seasonal />;
  const seasons = publicCurrent ? [current, ...previous] : previous;
  return (
    <Suspense fallback={<ProfileShellLoading mode="seasonal" aid={parsedAid} />}>
      <SeasonalPlayer
        key={`seasonal:${parsedAid}:${selected}`}
        aid={parsedAid}
        cycleId={selected}
        seasons={presentSeasons(seasons)}
        liveCycleId={configuration.live ? current.cycleId : null}
        levelBands={cumulativeLevelBands(PLAYER_LEVELS_V2026_07_22)}
      />
    </Suspense>
  );
}
