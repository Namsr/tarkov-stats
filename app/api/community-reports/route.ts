import { NextRequest, NextResponse } from "next/server";
import { getSession } from "@/lib/auth/session";
import { getClientIp } from "@/lib/client-ip";
import { getCommunityReportsStore } from "@/lib/community-reports-db";
import { getStore, type CrossSectionMode } from "@/lib/db";
import { parsePlayerId } from "@/lib/player-id";
import { getProgressionStore } from "@/lib/progression-db";
import { getRateLimitHeaders } from "@/lib/rate-limiter";
import { getSeasonalStore } from "@/lib/seasonal/storage";
import { isSeasonalRolloutReady, loadSeasonalCycleConfig } from "@/lib/seasonal/config";
import { isGameMode, normalizeCycleId, type GameMode } from "@/types/seasonal";

export const runtime = "nodejs";

const noStore = { "Cache-Control": "no-store" };

function response(body: unknown, status = 200, headers: Record<string, string> = {}) {
  return NextResponse.json(body, { status, headers: { ...noStore, ...headers } });
}

function identity(body: unknown): { aid: number; mode: GameMode; cycleId: string } | null {
  if (!body || typeof body !== "object" || Array.isArray(body)) return null;
  const record = body as Record<string, unknown>;
  if (Object.keys(record).length !== 3 || !("aid" in record) || !("mode" in record) || !("cycle" in record)) return null;
  if (typeof record.aid !== "number" && typeof record.aid !== "string") return null;
  const aid = parsePlayerId(String(record.aid));
  if (aid === null || !isGameMode(record.mode)) return null;
  const cycleId = normalizeCycleId(record.cycle, record.mode);
  return cycleId === null ? null : { aid, mode: record.mode, cycleId };
}

async function profileExists(input: { aid: number; mode: GameMode; cycleId: string }): Promise<boolean> {
  if (input.mode === "seasonal") {
    // Seasonal is fail-closed: a gated-off cycle has no public profile, and the
    // request must not confirm that one exists for an arbitrary caller-supplied
    // `cycle`. Mirrors the gate in app/api/seasonal/cohort/route.ts. Reporting
    // `false` keeps the caller's "Profile not found" 404 rather than adding a
    // response that would distinguish "gated" from "absent".
    const cycle = loadSeasonalCycleConfig();
    if (!isSeasonalRolloutReady() || !cycle || cycle.cycleId !== input.cycleId || !cycle.enabled) return false;
    const store = await getSeasonalStore();
    return Boolean(store && await store.latestSnapshot(input));
  }
  if (input.mode === "regular") {
    const store = await getProgressionStore("regular");
    return Boolean(store && await store.latest(input.aid));
  }
  const store = await getStore(input.mode as CrossSectionMode);
  return Boolean(store && await store.stored(input.aid));
}

export async function GET(request: NextRequest) {
  // The read half is unauthenticated and runs on every profile view, so it needs
  // a bound of its own. A separate bucket keeps the report budget intact.
  const { allowed } = getRateLimitHeaders(getClientIp(request), { bucket: "community-reports-read", max: 60 });
  if (!allowed) return response({ error: "Rate limit exceeded" }, 429);
  const aid = parsePlayerId(request.nextUrl.searchParams.get("aid") ?? "");
  if (aid === null) return response({ error: "Invalid account ID" }, 400);
  try {
    const store = await getCommunityReportsStore();
    if (!store) return response({ error: "Storage unavailable" }, 503);
    const session = await getSession();
    return response({ count: await store.count(aid), reportedByMe: session ? await store.reportedBy(session.sub, aid) : false });
  } catch {
    return response({ error: "Storage unavailable" }, 503);
  }
}

export async function POST(request: NextRequest) {
  const { allowed, headers } = getRateLimitHeaders(getClientIp(request), { bucket: "community-reports" });
  if (!allowed) return response({ error: "Rate limit exceeded" }, 429, headers);
  const session = await getSession();
  if (!session) return response({ error: "Unauthorized" }, 401, headers);
  const input = identity(await request.json().catch(() => null));
  if (!input) return response({ error: "Invalid report identity" }, 400, headers);
  try {
    if (!await profileExists(input)) return response({ error: "Profile not found" }, 404, headers);
    const store = await getCommunityReportsStore();
    if (!store) return response({ error: "Storage unavailable" }, 503, headers);
    const result = await store.report({ ...input, userSub: session.sub });
    return response(result, 200, headers);
  } catch {
    return response({ error: "Storage unavailable" }, 503, headers);
  }
}

export async function DELETE(request: NextRequest) {
  const { allowed, headers } = getRateLimitHeaders(getClientIp(request), { bucket: "community-reports" });
  if (!allowed) return response({ error: "Rate limit exceeded" }, 429, headers);
  const session = await getSession();
  if (!session) return response({ error: "Unauthorized" }, 401, headers);
  const body: unknown = await request.json().catch(() => null);
  if (!body || typeof body !== "object" || Array.isArray(body) || Object.keys(body).length !== 1 || !("aid" in body)) {
    return response({ error: "Invalid account ID" }, 400, headers);
  }
  if (typeof body.aid !== "number" && typeof body.aid !== "string") return response({ error: "Invalid account ID" }, 400, headers);
  const aid = parsePlayerId(String(body.aid));
  if (aid === null) return response({ error: "Invalid account ID" }, 400, headers);
  try {
    const store = await getCommunityReportsStore();
    if (!store) return response({ error: "Storage unavailable" }, 503, headers);
    return response(await store.unreport(session.sub, aid), 200, headers);
  } catch {
    return response({ error: "Storage unavailable" }, 503, headers);
  }
}
