"use client";

import { useCallback } from "react";
import { useRouter, useSearchParams } from "next/navigation";
import ComparePage from "@/components/ComparePage";

export default function NextCompareClient({ seasonalCycleId }: { seasonalCycleId?: string | null }) {
  const router = useRouter();
  const searchParams = useSearchParams();
  const replace = useCallback((href: string, restore?: boolean) => {
    if (restore) window.history.replaceState(null, "", href);
    else router.replace(href, { scroll: false });
  }, [router]);
  return <ComparePage seasonalCycleId={seasonalCycleId} searchParams={searchParams} replace={replace} />;
}
