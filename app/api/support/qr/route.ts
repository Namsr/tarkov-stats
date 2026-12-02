import { getSupportStore } from "@/lib/admin/support-db";

export const runtime = "nodejs";

const QR_HEADERS = {
  "X-Content-Type-Options": "nosniff",
  "Content-Disposition": "inline",
};

/** Uploaded QR images are public; the revision in the URL makes them immutable. */
export async function GET(request: Request) {
  const params = new URL(request.url).searchParams;
  const id = Number(params.get("id"));
  const revision = params.get("v");
  if (!Number.isSafeInteger(id) || id <= 0 || !revision || !/^[a-f0-9]{64}$/.test(revision)) {
    return Response.json({ error: "invalid_qr" }, { status: 400, headers: QR_HEADERS });
  }
  try {
    const store = await getSupportStore();
    const image = store?.readCryptoQr(id);
    if (!image || image.revision !== revision) {
      return new Response(null, { status: 404, headers: QR_HEADERS });
    }
    return new Response(new Uint8Array(image.data), {
      headers: {
        ...QR_HEADERS,
        "Content-Type": image.mime,
        "Content-Length": String(image.data.byteLength),
        "Cache-Control": "public, max-age=31536000, immutable",
      },
    });
  } catch (error) {
    console.warn("support QR read failed", error);
    return new Response(null, { status: 503, headers: QR_HEADERS });
  }
}
