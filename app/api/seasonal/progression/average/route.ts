import { NextResponse } from "next/server";
import { statisticsCacheHeaders } from "@/lib/average-dynamic-cache";
import { getPublishedProgressionAverage } from "@/lib/seasonal/progression-average-publication";
import { resolvePublicSeason } from "@/lib/seasonal/public-cycles";

export const runtime = "nodejs";

export async function GET(request: Request) {
  const params = new URL(request.url).searchParams;
  const noStore = { "Cache-Control": "no-store" };
  try {
    const season = params.getAll("cycle").length === 1 ? await resolvePublicSeason(params.get("cycle")) : null;
    if (season?.archiveAt == null) {
      return NextResponse.json({ error: "Archived season unavailable" }, { status: 404, headers: noStore });
    }
    const average = await getPublishedProgressionAverage("seasonal", season.cycle.cycleId);
    if (average) {
      return NextResponse.json(average.value, {
        headers: statisticsCacheHeaders({ stale: false, generatedAt: average.generatedAt }),
      });
    }
  } catch (error) {
    console.error("archived progression average failed", error);
  }
  return NextResponse.json({ error: "Archived progression average unavailable" }, { status: 503, headers: noStore });
}
