"use client";

import { useMemo } from "react";
import ProgressionTimelineChart from "@/components/ProgressionTimelineChart";
import { useI18n } from "@/lib/i18n/context";
import type { HomeProgressionTimeline } from "@/lib/home-progression";
import type { ProgressionPoint } from "@/types/seasonal";

function chartData(timeline: HomeProgressionTimeline) {
  const metrics = Object.fromEntries(Object.entries(timeline.metrics).map(([key, series]) => {
    const points = (rows: Pick<ProgressionPoint, "pmcRaids" | "value">[], kind: string) =>
      rows.map((row, i): ProgressionPoint => ({
        pointId: `${key}:${kind}:${i}`, date: "", observedAt: null, seriesId: null,
        p25: null, p75: null, n: 0, sampleN: null, preliminary: false, confidence: 0,
        ...row,
      }));
    return [key, { player: points(series.player, "player"), overall: points(series.overall ?? [], "overall") }];
  }));
  return { identity: timeline.identity, metrics };
}

export default function HomeProgress({ timeline, name, onRetry }: {
  timeline: HomeProgressionTimeline | null | undefined;
  name: string;
  onRetry?: () => void;
}) {
  const { t } = useI18n();
  const data = useMemo(() => timeline && chartData(timeline), [timeline]);
  if (!data) return <>
    <p className="home-empty" role="status">{t(timeline === undefined ? "common.loading" : "progression.unavailable")}</p>
    {timeline === null && onRetry && <button type="button" className="home-text-link" onClick={onRetry}>{t("leaderboard.retry")}</button>}
  </>;
  return <ProgressionTimelineChart
    key={`${data.identity.mode}:${data.identity.cycleId}:${data.identity.aid}`}
    data={data} variant="home" primaryLabel={name} title={t("home.chartAlt", { name })}
  />;
}
