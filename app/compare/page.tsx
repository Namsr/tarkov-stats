import { connection } from "next/server";
import { Suspense } from "react";
import ComparePage from "@/components/ComparePage";
import { configuredPublicCycles, resolvePublicSeason } from "@/lib/seasonal/public-cycles";

export default async function CompareRoutePage({ searchParams }: {
  searchParams: Promise<{ mode?: string | string[]; cycle?: string | string[] }>;
}) {
  await connection();
  const { mode, cycle } = await searchParams;
  const configured = configuredPublicCycles();
  const seasonalCycleId = configured?.live ? configured.current.cycleId : null;
  const selected = mode === "seasonal" && typeof cycle === "string"
    ? await resolvePublicSeason(cycle, configured) : null;
  return (
    <Suspense fallback={<main className="page-frame" aria-busy="true" />}>
      <ComparePage seasonalCycleId={seasonalCycleId} archivedCycleId={selected?.archiveAt != null ? selected.cycle.cycleId : null} />
    </Suspense>
  );
}
