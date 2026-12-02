import { NextResponse } from "next/server";
import { getSupportStore } from "@/lib/admin/support-db";
import { DEFAULT_SUPPORT_PAYMENT, type SupportPaymentConfig } from "@/lib/support-payment";

export const runtime = "nodejs";

// Same fail-open policy as the notice/goal endpoint: an unavailable database
// shows the shipped payment details instead of an empty support page.
const PUBLIC_CACHE = { "Cache-Control": "public, max-age=15, s-maxage=30" };

function respond(config: SupportPaymentConfig) {
  return NextResponse.json(config, { headers: PUBLIC_CACHE });
}

export async function GET() {
  try {
    const store = await getSupportStore();
    return respond(store ? store.getPaymentConfig() : DEFAULT_SUPPORT_PAYMENT);
  } catch (error) {
    console.warn("support payment content read failed", error);
    return respond(DEFAULT_SUPPORT_PAYMENT);
  }
}
