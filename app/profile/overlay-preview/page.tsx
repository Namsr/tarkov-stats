import { notFound } from "next/navigation";
import { ObsOverlayEditor } from "@/components/obs-overlay/ObsOverlayEditor";

export const dynamic = "force-dynamic";

export default function OverlayPreviewPage() {
  if (process.env.NODE_ENV !== "development") notFound();

  return (
    <main className="page-frame max-w-5xl">
      <ObsOverlayEditor storageScope="development-sample" liveReference />
    </main>
  );
}
