import { NextRequest, NextResponse } from "next/server";
import { requireAdmin } from "@/lib/admin-auth";
import { calendarRange, parseCalendarPeriod, type CalendarReport } from "@/lib/admin/analytics-calendar";
import { getAnalyticsStore } from "@/lib/admin/analytics-db";
import { computeCalendarReportInBackground } from "@/lib/admin/report-worker";
import { ADMIN_NO_STORE_HEADERS, parseAdminDomain } from "@/lib/admin/types";

export const runtime = "nodejs";

type Entry = { report?: CalendarReport; updatedAt?: number; pending?: Promise<CalendarReport> };
const reports = new Map<string, Entry>();
const FRESH_MS = 5 * 60_000;

export async function GET(request: NextRequest) {
  const access = await requireAdmin();
  if (!access.ok) return NextResponse.json({ error: "admin_access_denied" }, { status: access.status, headers: ADMIN_NO_STORE_HEADERS });
  const period = parseCalendarPeriod(request.nextUrl.searchParams.get("period"));
  const domain = parseAdminDomain(request.nextUrl.searchParams.get("domain"));
  if (!period || !domain) return NextResponse.json({ error: "invalid_query" }, { status: 400, headers: ADMIN_NO_STORE_HEADERS });
  const key = `${period}:${domain}`;
  const entry = reports.get(key) ?? {};
  reports.set(key, entry);
  const now = Date.now();
  const { from } = calendarRange(period, now);
  const last = entry.report?.from === from ? entry.report : undefined;
  if (!entry.pending && (now - (entry.updatedAt ?? 0) >= FRESH_MS || (entry.report && !last))) {
    entry.updatedAt = now;
    entry.pending = (async () => {
      if (!await getAnalyticsStore()) throw new Error("Admin analytics unavailable");
      const report = await computeCalendarReportInBackground({ calendar: period, domain, now });
      entry.report = report;
      return report;
    })().catch((error: unknown) => {
      // Permit a new attempt after a short cooldown when storage is busy.
      entry.updatedAt = Date.now() - FRESH_MS + 5_000;
      throw error;
    }).finally(() => { entry.pending = undefined; });
    void entry.pending.catch(() => {});
  }
  const report = last ?? await entry.pending?.catch(() => undefined);
  if (!report || report.from !== from) return NextResponse.json({ error: "calendar_unavailable" }, { status: 503, headers: ADMIN_NO_STORE_HEADERS });
  return NextResponse.json(report, { headers: ADMIN_NO_STORE_HEADERS });
}
