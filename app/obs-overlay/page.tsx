import type { Metadata } from "next";
import { ObsOverlayPreview } from "@/components/obs-overlay/ObsOverlayPreview";
import { parseOverlayConfig } from "@/lib/obs-overlay";

export const metadata: Metadata = {
  title: "TarkovStats OBS",
  robots: { index: false, follow: false },
};

export default async function ObsOverlayPage({ searchParams }: {
  searchParams: Promise<{ config?: string | string[]; reference?: string }>;
}) {
  const { config, reference } = await searchParams;
  return (
    <main className="obs-stage-standalone" data-obs-standalone>
      <ObsOverlayPreview config={parseOverlayConfig(typeof config === "string" ? config : undefined)}
        liveReference={process.env.NODE_ENV === "development" && reference === "leaderboard"} />
    </main>
  );
}
