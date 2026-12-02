import { NextResponse } from "next/server";
import { ADMIN_NO_STORE_HEADERS } from "@/lib/admin/types";
import { rejectInvalidAdminMutation } from "@/lib/admin/mutation";
import { getSupportStore } from "@/lib/admin/support-db";
import {
  readSupportMutationBody,
  normalizeSupportQr,
  SupportQrInputError,
} from "@/lib/support-payment-image";
import {
  isSupportPaymentSection,
  type SupportPaymentConfig,
  type SupportQrImage,
} from "@/lib/support-payment";

export const runtime = "nodejs";

type Action =
  | "create_donation"
  | "update_donation"
  | "delete_donation"
  | "update_bank"
  | "set_section_visibility"
  | "create_crypto"
  | "update_crypto"
  | "delete_crypto";

/**
 * Only ADMIN_GOOGLE_SUB may rewrite the payment details. AXIS editors have a
 * separate role and are intentionally not accepted here: requireAdmin() is the
 * only authorization path used by rejectInvalidAdminMutation().
 */
export async function POST(request: Request) {
  const rejected = await rejectInvalidAdminMutation(request);
  if (rejected) return rejected;

  let body: Record<string, unknown> | null = null;
  try {
    const parsed = await readSupportMutationBody(request);
    if (parsed && typeof parsed === "object") body = parsed as Record<string, unknown>;
  } catch (error) {
    if (error instanceof SupportQrInputError) return invalidQr(error);
    return bad();
  }
  if (!body) return bad();

  const action = body.action as Action | undefined;
  const store = await getSupportStore();
  if (!store) {
    return NextResponse.json({ error: "Support content failed" }, { status: 503, headers: ADMIN_NO_STORE_HEADERS });
  }

  try {
    switch (action) {
      case "create_donation": {
        if (typeof body.name !== "string" || typeof body.href !== "string") return bad();
        return ok(store.createDonation({ name: body.name, href: body.href }));
      }
      case "update_donation": {
        if (!Number.isSafeInteger(body.id)) return bad();
        if (body.name !== undefined && typeof body.name !== "string") return bad();
        if (body.href !== undefined && typeof body.href !== "string") return bad();
        const patch: { name?: string; href?: string } = {};
        if (body.name !== undefined) patch.name = body.name as string;
        if (body.href !== undefined) patch.href = body.href as string;
        return ok(store.updateDonation(Number(body.id), patch));
      }
      case "delete_donation": {
        if (!Number.isSafeInteger(body.id)) return bad();
        return ok(store.deleteDonation(Number(body.id)));
      }
      case "update_bank": {
        if (body.number !== undefined && typeof body.number !== "string") return bad();
        if (body.details !== undefined && typeof body.details !== "string") return bad();
        const patch: { number?: string; details?: string } = {};
        if (body.number !== undefined) patch.number = body.number as string;
        if (body.details !== undefined) patch.details = body.details as string;
        return ok(store.updateBankCard(patch));
      }
      case "set_section_visibility": {
        if (!isSupportPaymentSection(body.section) || typeof body.visible !== "boolean") return bad();
        return ok(store.setSectionVisible(body.section, body.visible));
      }
      case "create_crypto": {
        if (typeof body.asset !== "string" || typeof body.network !== "string" || typeof body.address !== "string") return bad();
        const qr = body.qr === undefined ? undefined : await normalizeSupportQr(body.qr);
        return ok(store.createCrypto({
          asset: body.asset,
          network: body.network,
          address: body.address,
          qr,
        }));
      }
      case "update_crypto": {
        if (!Number.isSafeInteger(body.id)) return bad();
        if (body.asset !== undefined && typeof body.asset !== "string") return bad();
        if (body.network !== undefined && typeof body.network !== "string") return bad();
        if (body.address !== undefined && typeof body.address !== "string") return bad();
        if (body.removeQr !== undefined && typeof body.removeQr !== "boolean") return bad();
        if (body.removeQr === true && body.qr !== undefined) return bad();
        let qr: SupportQrImage | null | undefined;
        if (body.removeQr === true) qr = null;
        else if (body.qr !== undefined) qr = await normalizeSupportQr(body.qr);
        const patch: { asset?: string; network?: string; address?: string; qr?: SupportQrImage | null } = {};
        if (body.asset !== undefined) patch.asset = body.asset as string;
        if (body.network !== undefined) patch.network = body.network as string;
        if (body.address !== undefined) patch.address = body.address as string;
        if (qr !== undefined) patch.qr = qr;
        return ok(store.updateCrypto(Number(body.id), patch));
      }
      case "delete_crypto": {
        if (!Number.isSafeInteger(body.id)) return bad();
        return ok(store.deleteCrypto(Number(body.id)));
      }
      default:
        return bad();
    }
  } catch (error) {
    if (error instanceof SupportQrInputError) return invalidQr(error);
    if (error instanceof TypeError || error instanceof RangeError) {
      return NextResponse.json({ error: error.message }, { status: 400, headers: ADMIN_NO_STORE_HEADERS });
    }
    console.error("admin support payment write failed", error);
    return NextResponse.json({ error: "Support content failed" }, { status: 503, headers: ADMIN_NO_STORE_HEADERS });
  }
}

function ok(config: SupportPaymentConfig) {
  return NextResponse.json({ ok: true, config }, { headers: ADMIN_NO_STORE_HEADERS });
}

function invalidQr(error: SupportQrInputError) {
  return NextResponse.json(
    { error: error.status === 413 ? "qr_too_large" : "invalid_qr" },
    { status: error.status, headers: ADMIN_NO_STORE_HEADERS }
  );
}

function bad() {
  return NextResponse.json({ error: "Invalid support payment request" }, { status: 400, headers: ADMIN_NO_STORE_HEADERS });
}
