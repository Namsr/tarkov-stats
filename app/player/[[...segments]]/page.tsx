import { Suspense } from "react";
import { notFound } from "next/navigation";
import { connection } from "next/server";
import RegularPlayer from "@/components/RegularPlayer";
import ModeUnavailable from "@/components/ModeUnavailable";
import { ProfileShellLoading } from "@/components/ProfileShell";
import SeasonalPlayer from "@/components/SeasonalPlayer";
import { configuredPublicCycles, resolvePublicSeason } from "@/lib/seasonal/public-cycles";
import { getSeasonalStore } from "@/lib/seasonal/storage";
import { cumulativeLevelBands } from "@/lib/seasonal/ui";
import { PLAYER_LEVELS_V2026_07_22 } from "@/lib/tarkov-api";
import { parsePlayerId } from "@/lib/player-id";
import { gameModeFromAppRoute } from "@/types/seasonal";
import { readLatestRegularSnapshot, readSeasonalOverview } from "@/lib/progression-db";
import { regularProfileOverview } from "@/lib/regular-profile-overview";

interface Props {
  params: Promise<{ segments?: string[] }>;
  searchParams: Promise<{ cycle?: string | string[]; radarDemo?: string | string[] }>;
}

async function SeasonalPlayerRoute({ aid, cycleId }: { aid: number; cycleId: string }) {
  // Level bands are presentation metadata. Keep the remote reference fetch
  // out of the mode-switch critical path; this versioned table is also the
  // parser's validated fallback.
  return (
    <SeasonalPlayer
      aid={aid}
      cycleId={cycleId}
      initialOverview={await readSeasonalOverview(aid, cycleId)}
      levelBands={cumulativeLevelBands(PLAYER_LEVELS_V2026_07_22)}
    />
  );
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
    const saved = mode === "arena" ? null : await readLatestRegularSnapshot(parsedAid, mode);
    return (
      <RegularPlayer
        key={`${mode}:${aid}`}
        aid={aid}
        radarDemo={query.radarDemo}
        mode={mode}
        initialOverview={saved ? regularProfileOverview(saved.stats, mode === "pve" ? "pve" : "regular") : undefined}
      />
    );
  }
  const requestedCycle = Array.isArray(query.cycle) ? null : query.cycle;
  const config = configuredPublicCycles();
  if (!config) return <ModeUnavailable seasonal />;
  let selected = requestedCycle || config.current.cycleId;
  if (!requestedCycle) {
    const store = await getSeasonalStore();
    const previous = await store?.listPlayerCycles(parsedAid, config.current.startsAt);
    if (previous?.length && !await store?.getProfile({ mode: "seasonal", cycleId: selected, aid: parsedAid })) {
      selected = previous[0].cycleId;
    }
  }
  const cycle = (await resolvePublicSeason(selected, config))?.cycle;
  if (!cycle) return <ModeUnavailable seasonal />;
  return (
    <Suspense fallback={<ProfileShellLoading mode="seasonal" aid={parsedAid} />}>
      <SeasonalPlayerRoute key={`seasonal:${parsedAid}:${cycle.cycleId}`} aid={parsedAid} cycleId={cycle.cycleId} />
    </Suspense>
  );
}
