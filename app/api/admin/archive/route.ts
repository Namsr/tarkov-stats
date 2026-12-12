import { NextRequest, NextResponse } from "next/server";
import { requireAdmin } from "@/lib/admin-auth";
import { getAnalyticsStore } from "@/lib/admin/analytics-db";
import { ADMIN_NO_STORE_HEADERS as headers, parseAdminDomain } from "@/lib/admin/types";

export const runtime = "nodejs";

export async function GET(request: NextRequest) {
  const access = await requireAdmin();
  if (!access.ok) return NextResponse.json({ error: "admin_access_denied" }, { status: access.status, headers });
  const domain = parseAdminDomain(request.nextUrl.searchParams.get("domain"));
  if (!domain) return NextResponse.json({ error: "invalid_query" }, { status: 400, headers });
  const store = await getAnalyticsStore();
  return NextResponse.json({ months: store?.monthlyArchive(domain) ?? null }, { headers });
}
