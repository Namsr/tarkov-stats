import { unstable_cache } from "next/cache";
import { NextRequest, NextResponse } from "next/server";
import { fetchTarkovJson } from "@/lib/tarkov-api";
import { parsePlayerId } from "@/lib/player-id";
import { profilePortraitUrl } from "@/lib/profile-portrait";
import { cachedPortraitImage, PortraitCooldownError } from "@/lib/portrait-image-cache";
import { getClientIp } from "@/lib/client-ip";
import { getRateLimitHeaders } from "@/lib/rate-limiter";
import { isGameMode } from "@/types/seasonal";
import { configuredPublicCycles } from "@/lib/seasonal/public-cycles";
import { seasonalProfileUrl } from "@/lib/seasonal/fetch";

export const runtime = "nodejs";

const loadPortrait = unstable_cache(async (url: string, aid: number) => {
  const response = await fetchTarkovJson(url, { cache: "no-store", signal: AbortSignal.timeout(8_000) });
  if (response.status === 404) return null;
  if (!response.ok) throw new Error(`Portrait profile fetch failed: ${response.status}`);
  return profilePortraitUrl(await response.json(), aid);
}, ["player-portrait-v1"], { revalidate: 300 });

// Cache the image itself so the browser does not repeat our render request.
// Throw on failures: a renderer error must not become a cached missing portrait.
const loadPortraitImage = (url: string) => cachedPortraitImage(url, async () => {
  const response = await fetchTarkovJson(url, { cache: "no-store", signal: AbortSignal.timeout(15_000) });
  if (!response.ok) {
    await response.body?.cancel();
    throw new Error(`Portrait render fetch failed: ${response.status}`);
  }
  if (response.headers.get("content-type")?.split(";")[0].trim().toLowerCase() !== "image/webp") {
    await response.body?.cancel();
    throw new Error("Portrait renderer did not return a WebP image");
  }
  const image = Buffer.from(await response.arrayBuffer());
  if (image.length === 0) throw new Error("Portrait renderer returned an empty image");
  // The bounded process cache stores complete images as base64 strings.
  return image.toString("base64");
});

/** A negative answer is stable, so let the browser and CDN remember it. */
const notAvailableHeaders = { "Cache-Control": "public, max-age=300, s-maxage=300" };

function unavailable(status: number) {
  return new NextResponse(null, { status, headers: { "Cache-Control": "no-store" } });
}

/** No portrait for this aid/mode. Stable, so the 404 itself is cacheable. The
 *  rollout/cycle mismatch is deliberately not routed here. */
function notAvailable() {
  return new NextResponse(null, { status: 404, headers: notAvailableHeaders });
}

export async function GET(request: NextRequest) {
  const params = request.nextUrl.searchParams;
  const aid = parsePlayerId(params.get("aid") ?? "");
  const mode = params.get("mode");
  if (aid === null || !isGameMode(mode)) return unavailable(400);

  let upstream: string | null;
  if (mode === "seasonal") {
    const configuration = configuredPublicCycles();
    // Not `notAvailable()`: a rollout miss is not a stable answer. It flips when
    // the cycle window opens or `SEASONAL_ENABLED` changes, and a cached 404 would
    // keep hiding the portrait for up to max-age after that.
    if (!configuration?.live || params.get("cycle") !== configuration.current.cycleId) return unavailable(404);
    upstream = seasonalProfileUrl(aid);
  } else {
    const path = mode === "regular" ? "profile" : mode;
    upstream = `https://players.tarkov.dev/${path}/${aid}.json`;
  }
  if (!upstream) return notAvailable();
  const { allowed } = getRateLimitHeaders(getClientIp(request), { bucket: "portrait", max: 30 });
  if (!allowed) return unavailable(429);

  try {
    const url = await loadPortrait(upstream, aid);
    if (!url) return notAvailable();
    try {
      const { image, stale } = await loadPortraitImage(url);
      return new NextResponse(Buffer.from(image, "base64"), {
        headers: {
          "Content-Type": "image/webp",
          "Cache-Control": stale ? "no-store" : "public, max-age=300, s-maxage=300",
          ...(stale ? { "Retry-After": "30" } : {}),
          "X-Content-Type-Options": "nosniff",
        },
      });
    } catch (error) {
      // A transient renderer failure must not become a missing portrait, nor
      // send the browser back to the same failing renderer on every visit.
      if (!(error instanceof PortraitCooldownError)) console.warn("player portrait render fetch failed", {
        aid, mode, message: error instanceof Error ? error.message : String(error),
      });
      return new NextResponse(null, { status: 503, headers: {
        "Cache-Control": "no-store",
        "Retry-After": String(error instanceof PortraitCooldownError ? error.retryAfter : 30),
      } });
    }
  } catch (error) {
    // The upstream status used to be discarded here, which turned every
    // failure into an indistinguishable bare 502. Keep it in the log and in a
    // header so a Cloudflare 403 is distinguishable from a tarkov.dev 500.
    const message = error instanceof Error ? error.message : String(error);
    const upstreamStatus = /failed: (\d{3})/.exec(message)?.[1] ?? null;
    console.error("player portrait upstream fetch failed", { aid, mode, upstreamStatus, message });
    return new NextResponse(null, {
      status: 502,
      headers: {
        "Cache-Control": "no-store",
        ...(upstreamStatus ? { "X-Upstream-Status": upstreamStatus } : {}),
      },
    });
  }
}
