import { NextRequest, NextResponse } from "next/server";
import { statisticsCacheHeaders } from "@/lib/average-dynamic-cache";
import {
  getCachedProgressionBundle,
} from "@/lib/seasonal/progression-cache";
import { parseProgressionRequest } from "@/lib/seasonal/progression";
import { resolvePublicSeason } from "@/lib/seasonal/public-cycles";

export const runtime = "nodejs";

function errorResponse(error: string, status: number) {
  return NextResponse.json(
    { error },
    { status, headers: { "Cache-Control": "no-store" } },
  );
}

export async function GET(request: NextRequest) {
  const input = parseProgressionRequest(request.nextUrl.searchParams, "seasonal");
  if (!input) return errorResponse("Invalid progression request", 400);
  try {
    if (!await resolvePublicSeason(input.cycleId)) {
      return errorResponse("Seasonal progression unavailable", 404);
    }
    const result = await getCachedProgressionBundle(input.mode, input.cycleId, input.aid);
    if (result.status === "unavailable") {
      return errorResponse("Progression unavailable", 503);
    }
    if (result.status === "not-found") {
      return errorResponse("Season cycle not found", 404);
    }
    return NextResponse.json(result.bundle[input.kind], {
      headers: statisticsCacheHeaders({ stale: result.stale ?? false, generatedAt: result.generatedAt ?? Date.now() }),
    });
  } catch (error) {
    console.error("seasonal progression failed", error);
    return errorResponse("Failed to query progression", 500);
  }
}
