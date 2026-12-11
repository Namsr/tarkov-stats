import { NextRequest, NextResponse } from "next/server";
import { requireAdmin } from "@/lib/admin-auth";
import { getAnalyticsStore } from "@/lib/admin/analytics-db";
import { fetchCloudflareTrafficRange } from "@/lib/admin/cloudflare-analytics";
import { ADMIN_NO_STORE_HEADERS, hasEventDetails, parseAdminDomain, parseAdminPeriod, periodMilliseconds } from "@/lib/admin/types";
import { getSuspiciousSummary } from "@/lib/admin/moderation-db";

export const runtime = "nodejs";

export async function GET(request: NextRequest) {
  const access = await requireAdmin();
  if (!access.ok) return NextResponse.json({ error: "admin_access_denied" }, { status: access.status, headers: ADMIN_NO_STORE_HEADERS });
  const period = parseAdminPeriod(request.nextUrl.searchParams.get("period"));
  const domain = parseAdminDomain(request.nextUrl.searchParams.get("domain"));
  if (!period || !domain) return NextResponse.json({ error: "invalid_query" }, { status: 400, headers: ADMIN_NO_STORE_HEADERS });

  const now = Date.now();
  const duration = periodMilliseconds(period);
  const store = await getAnalyticsStore();
  const [traffic, previousTraffic, suspicious] = await Promise.all([
    fetchCloudflareTrafficRange(now - duration, now, domain),
    fetchCloudflareTrafficRange(now - duration * 2, now - duration, domain),
    getSuspiciousSummary().catch(() => null),
  ]);
  const detailed = hasEventDetails(period) ? store : null;
  const local = detailed?.summary(period, domain, now, false) ?? null;
  const previousLocal = detailed?.summary(period, domain, now - duration, false) ?? null;
  const own = detailed?.pageviewSummary(period, domain, now) ?? null;
  const previousOwn = detailed?.pageviewSummary(period, domain, now - duration, false) ?? null;
  const metrics = {
    visits: traffic.visits,
    pageviews: traffic.pageviews,
    accountRequests: local?.accountRequests ?? null,
    newSuspicious: suspicious?.new ?? 0,
    severeRisk: suspicious?.severe ?? 0,
    errors: local?.errors ?? null,
  };
  const previous = {
    visits: previousTraffic.visits,
    pageviews: previousTraffic.pageviews,
    accountRequests: previousLocal?.accountRequests ?? null,
    newSuspicious: 0,
    severeRisk: 0,
    errors: previousLocal?.errors ?? null,
  };
  return NextResponse.json({
    generatedAt: now,
    period,
    domain,
    metrics,
    previous,
    series: traffic.series,
    own,
    previousOwn,
    health: local?.health ?? null,
    freshness: local?.freshness ?? null,
    auth: local?.auth ?? store?.authSummary(period, now) ?? null,
    audience: store?.audienceSummary(period, domain, now) ?? null,
    suspicious,
    storageAvailable: Boolean(store),
    traffic: { available: traffic.available, reason: traffic.reason, sampled: traffic.sampled, from: traffic.from, to: traffic.to },
  }, { headers: ADMIN_NO_STORE_HEADERS });
}
