"use client";

import { useSearchParams } from "next/navigation";
import LeaderboardPage from "@/components/LeaderboardPage";

const push = (href: string) => window.history.pushState(null, "", href);

export default function NextLeaderboardClient() {
  const searchParams = useSearchParams();
  return <LeaderboardPage searchParams={searchParams} push={push} />;
}
