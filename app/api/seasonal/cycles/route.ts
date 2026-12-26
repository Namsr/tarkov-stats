import { configuredPublicCycles, resolvePublicSeason } from "@/lib/seasonal/public-cycles";
import { getSeasonalStore } from "@/lib/seasonal/storage";

export const runtime = "nodejs";

export async function GET() {
  const config = configuredPublicCycles();
  const headers = { "Cache-Control": "no-store" };
  if (!config || config.current.startsAt > config.now) return Response.json([], { headers });
  const { cycleId, startsAt, endsAt } = config.current;
  const store = await getSeasonalStore();
  const previous = await store?.listPlayerCycles(null, startsAt) ?? [];
  const current = await resolvePublicSeason(cycleId, config);
  return Response.json([...(current ? [{ cycleId, startsAt, endsAt }] : []),
    ...previous.map((season, i) => ({
      ...season, endsAt: Math.min(season.endsAt ?? Infinity, previous[i - 1]?.startsAt ?? startsAt),
    })),
  ], { headers });
}
