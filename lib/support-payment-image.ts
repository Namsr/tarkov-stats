import "server-only";
import sharp from "sharp";
import { createHash } from "node:crypto";
import {
  SUPPORT_QR_MAX_BODY,
  SUPPORT_QR_MAX_BYTES,
  type SupportQrImage,
} from "./support-payment.ts";

const SUPPORT_QR_FORMATS = ["png", "jpeg", "webp"] as const;

export class SupportQrInputError extends Error {
  readonly status: 400 | 413;

  constructor(status: 400 | 413) {
    super(status === 413 ? "QR image is too large" : "Invalid QR image");
    this.name = "SupportQrInputError";
    this.status = status;
  }
}

/** Read the small admin JSON body without trusting Content-Length. */
export async function readSupportMutationBody(request: Request): Promise<unknown> {
  const declared = Number(request.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > SUPPORT_QR_MAX_BODY) throw new SupportQrInputError(413);
  const reader = request.body?.getReader();
  if (!reader) throw new SupportQrInputError(400);
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > SUPPORT_QR_MAX_BODY) {
        await reader.cancel();
        throw new SupportQrInputError(413);
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf8"));
  } catch {
    throw new SupportQrInputError(400);
  }
}

/**
 * Validate, rotate and downscale a QR screenshot, then re-encode it as WebP.
 * The original pixels are not needed beyond what keeps the code scannable, and
 * the revision busts both the browser and the image optimizer cache on change.
 */
export async function normalizeSupportQr(value: unknown): Promise<SupportQrImage> {
  if (typeof value !== "string" || !value.length) throw new SupportQrInputError(400);
  if (value.length > Math.ceil(SUPPORT_QR_MAX_BYTES / 3) * 4) throw new SupportQrInputError(413);
  if (value.length % 4 || !/^[A-Za-z0-9+/]+={0,2}$/.test(value)) throw new SupportQrInputError(400);
  const input = Buffer.from(value, "base64");
  if (input.length > SUPPORT_QR_MAX_BYTES) throw new SupportQrInputError(413);
  if (input.toString("base64") !== value) throw new SupportQrInputError(400);
  try {
    const image = sharp(input, { limitInputPixels: 24_000_000, failOn: "error" });
    const metadata = await image.metadata();
    if (!SUPPORT_QR_FORMATS.includes(metadata.format as (typeof SUPPORT_QR_FORMATS)[number])
      || (metadata.pages ?? 1) !== 1) throw new SupportQrInputError(400);
    const { data } = await image
      .rotate()
      .resize(1024, 1024, { fit: "inside", withoutEnlargement: true })
      .webp({ quality: 92 })
      .timeout({ seconds: 10 })
      .toBuffer({ resolveWithObject: true });
    if (data.length > SUPPORT_QR_MAX_BYTES) throw new SupportQrInputError(413);
    return {
      mime: "image/webp",
      data,
      revision: createHash("sha256").update(data).digest("hex"),
    };
  } catch (error) {
    if (error instanceof SupportQrInputError) throw error;
    throw new SupportQrInputError(400);
  }
}
