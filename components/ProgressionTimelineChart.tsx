"use client";

import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useI18n } from "@/lib/i18n/context";
import { loadAverageJson } from "@/lib/client-average-request";
import { useProfilePanels } from "./ProfilePanels";
import ChartCrosshair from "@/components/ChartCrosshair";
import { chartPointAtPointer } from "@/lib/chart-interaction";
import { useChartWidth } from "@/components/home/useChartWidth";
import { profileChartTicks, profileProgressionSegments, profileProgressionTime, type ProfileProgressMetric } from "@/lib/profile-progression";
import { cumulativeLevelBands, levelAtExperience } from "@/lib/seasonal/ui";
import { PLAYER_LEVELS_V2026_07_22 } from "@/lib/tarkov-api";
import type { ProgressionAverageResponse, ProgressionPoint, ProgressionTimelineResponse } from "@/types/seasonal";

const LEVEL_BANDS = cumulativeLevelBands(PLAYER_LEVELS_V2026_07_22);
function metricDisplayValue(value:number, metric:ProfileProgressMetric) {
  return metric === "level" ? levelAtExperience(value,LEVEL_BANDS) : value;
}

function experienceBounds(min:number,max:number) {
  const lower = LEVEL_BANDS.findLast(b=>b.experience<=min)?.experience ?? 0;
  const upper = LEVEL_BANDS.find(b=>b.experience>max)?.experience ?? max;
  const padding = Math.max(1,(upper-lower)*.04);
  return {low:Math.max(0,lower-padding), high:upper+padding};
}

// Reserve the player's level and the end points before adding intermediate grid lines.
function levelTicks(low:number, high:number, height:number, experience?:number) {
  const visible = LEVEL_BANDS.filter(b => b.experience >= low && b.experience <= high);
  const level = experience == null ? null : levelAtExperience(experience, LEVEL_BANDS);
  const candidates = [
    visible.find(b => b.level === level), visible[0], visible.at(-1),
    ...visible.filter(b=>b.level % 10 === 0),
    ...visible.filter(b=>b.level % 5 === 0),
    ...visible,
  ];
  const ticks: {value:number; label:string}[] = [];
  const gap = (high-low) * 24/height;
  for (const band of candidates) {
    if (band && ticks.every(tick => Math.abs(band.experience-tick.value) >= gap)) {
      ticks.push({value:band.experience,label:String(band.level)});
    }
  }
  return ticks.sort((a,b)=>a.value-b.value);
}

type ChartPoint = { point: ProgressionPoint; x: number; y: number; kind: "player" | "overall" | "selected" };

type ChartData = {
  identity: ProgressionTimelineResponse["identity"];
  metrics: Partial<Record<keyof ProgressionTimelineResponse["metrics"], { player: ProgressionPoint[]; overall: ProgressionPoint[] }>>;
};

type ProgressionTimelineChartProps = {
  data: ChartData;
  title?: string;
  comparison?: { aid: number; nickname: string; timeline: ProgressionTimelineResponse };
  variant?: "profile" | "compare" | "home";
  primaryLabel?: string;
  comparisonLabel?: string;
};

export default function ProgressionTimelineChart({
  data,
  title,
  comparison,
  variant = "profile",
  primaryLabel,
  comparisonLabel,
}: ProgressionTimelineChartProps) {
  const { t, lang } = useI18n();
  const [metric, setMetric] = useState<ProfileProgressMetric>("level");
  const [historySelection, setHistorySelection] = useState(false);
  const allHistory = variant === "compare" || historySelection;
  const [selectedAxis, setAxis] = useState<"raids" | "days">("raids");
  const axis = variant === "compare" ? "raids" : selectedAxis;
  const [overall, setOverall] = useState(true);
  const isHome = variant === "home";
  const isProfile = useProfilePanels() && variant === "profile";
  const interactive = isHome || isProfile;
  // The profile owns one zoom transition. Each metric projects it onto its own data range.
  const [zoom,setZoom] = useState({ focused: isHome, progress: isHome ? 1 : 0 });
  const zoomFrame = useRef(0);
  const [fullRange, setFullRange] = useState(false);
  const [active, setActive] = useState<ChartPoint | null>(null);
  const [shown, setShown] = useState<ChartPoint | null>(null);
  const [fallback, setFallback] = useState<{ key: string; points: ProgressionPoint[] } | null>(null);
  const { ref, width } = useChartWidth(1120);
  const svgRef = useRef<SVGSVGElement>(null);
  const titleId = useId(), clipId = useId();
  const key = metric === "level" ? "xp" : metric === "kd" ? data.identity.mode === "pve" ? "ai_kd" : "pvp_kd" : "survival";
  const series = data.metrics[key];
  const fallbackKey = `${data.identity.mode}:${data.identity.cycleId}`;
  const needsFallback = !data.metrics.xp?.overall.length;

  useEffect(() => {
    if (variant !== "profile" || !needsFallback) return;
    const controller = new AbortController();
    const params = new URLSearchParams({ mode: data.identity.mode, cycle: data.identity.cycleId });
    const pointsFrom = (body: ProgressionAverageResponse) =>
      body.mode === data.identity.mode && body.cycleId === data.identity.cycleId && Array.isArray(body.series?.cumulative?.overall)
        ? body.series.cumulative.overall : null;
    loadAverageJson<ProgressionAverageResponse>(`/api/progression/average?${params}`, {
      signal: controller.signal, retryUnavailable: true,
      onUpdate: (body) => {
        const points = pointsFrom(body);
        if (points) setFallback({ key: fallbackKey, points });
      },
    })
      .then((body) => {
        return body.mode === data.identity.mode && body.cycleId === data.identity.cycleId && Array.isArray(body.series?.cumulative?.overall)
          ? body.series.cumulative.overall : null;
      })
      .then((points) => { if (points && !controller.signal.aborted) setFallback({ key: fallbackKey, points }); })
      .catch(() => undefined);
    return () => controller.abort();
  }, [data.identity.mode, data.identity.cycleId, fallbackKey, needsFallback, variant]);

  const overallLabel = isProfile && lang==="ru" ? (data.identity.mode === "pve" ? "Медиана PvE" : "Медиана PvP") : t(data.identity.mode === "pve" ? "progression.series.overall.pve" : "progression.series.overall");
  const playerLabel = variant !== "profile" && primaryLabel?.trim() ? primaryLabel.trim() : isProfile && lang==="ru" ? "Игрок" : t("radar.series.player");
  const selectedLabel = variant === "compare" && comparisonLabel?.trim()
    ? comparisonLabel.trim()
    : comparison?.nickname ?? t("radar.series.player");
  const source = series?.player ?? [];
  const segments = profileProgressionSegments(source, metric, allHistory);
  const player = segments.flat();
  const current = profileProgressionSegments(source, metric, false).flat();
  const averageSource = series?.overall.length ? series.overall : metric === "level" && fallback?.key === fallbackKey ? fallback.points : [];
  const average = averageSource.filter(point => Number.isFinite(point.pmcRaids) && Number.isFinite(point.value) && (metric !== "level" || point.value >= 0));
  const comparisonSource = comparison?.timeline.metrics[key]?.player ?? [];
  const selectedSegments = profileProgressionSegments(comparisonSource, metric, allHistory);
  const selected = selectedSegments.flat();
  const coordinate = (point: ProgressionPoint) => axis === "raids" ? point.pmcRaids : profileProgressionTime(point);
  const makePoints = (points: readonly ProgressionPoint[], kind: ChartPoint["kind"]): ChartPoint[] => points.flatMap((point) => {
    const x = coordinate(point);
    return x != null && Number.isFinite(x) && Number.isFinite(point.value) ? [{ point, kind, x, y: point.value }] : [];
  });
  const playerPoints = makePoints(player, "player"), selectedPoints = makePoints(selected, "selected");
  const playerX = [...playerPoints, ...selectedPoints].map((p) => p.x);
  const showOverall = overall && axis === "raids" && average.length > 0;
  const domainStart = axis === "raids" ? 0 : playerX.length ? Math.min(...playerX) : 0;
  const playerMax = playerX.length ? Math.max(...playerX) : 0;
  const defaultEnd = axis === "days" ? Math.max(domainStart + 1, playerMax) : showOverall && (interactive || fullRange || !playerPoints.length)
    ? Math.max(1, playerMax, ...average.map((p) => p.pmcRaids)) : Math.max(30, Math.ceil(playerMax / 10 + 1) * 10);
  const median = showOverall ? makePoints(average, "overall").sort((a,b) => a.x-b.x) : [];
  const ownX = playerPoints.map(p => p.x);
  const firstX = ownX.length ? Math.min(...ownX) : domainStart;
  const lastX = ownX.length ? Math.max(...ownX) : defaultEnd;
  const padding = Math.max(axis === "days" ? 60000 : 1, Math.ceil((lastX-firstX)*.06));
  const focusStart = Math.max(domainStart, firstX-padding);
  const focusEnd = Math.min(defaultEnd, lastX+padding);
  const canZoom = interactive && ownX.length > 0 && (focusStart > domainStart || focusEnd < defaultEnd);
  const focused = canZoom && zoom.focused;
  const progress = canZoom ? zoom.progress : 0;
  const moving = progress > 0 && progress < 1;
  useEffect(() => () => cancelAnimationFrame(zoomFrame.current), []);
  // Interpolate the displayed span logarithmically, even for very short histories.
  const span = defaultEnd-domainStart;
  const ratio = (focusEnd-focusStart)/span;
  const blend = moving && ratio > 0 && ratio < 1 ? (1-Math.pow(ratio,progress))/(1-ratio) : progress;
  const minX = domainStart + (focusStart-domainStart)*blend;
  const maxX = defaultEnd + (focusEnd-defaultEnd)*blend;
  const inside = (p:ChartPoint) => p.x >= minX && p.x <= maxX;
  const overallPoints = median.filter(inside);
  const all = [...overallPoints, ...selectedPoints.filter(inside), ...playerPoints.filter(inside)];
  function animateZoom(next:boolean) {
    clear();
    cancelAnimationFrame(zoomFrame.current);
    const target = next ? 1 : 0;
    const duration = window.matchMedia("(prefers-reduced-motion: reduce)").matches ? 0 : 420*Math.abs(target-progress);
    let start: number | undefined;
    function draw(now:number) {
      start ??= now;
      const t = duration ? Math.min(1,Math.max(0,(now-start)/duration)) : 1;
      const eased = t*t*(3-2*t);
      setZoom({focused:next,progress:t===1 ? target : progress+(target-progress)*eased});
      if (t<1) zoomFrame.current=requestAnimationFrame(draw);
    }
    if (duration) zoomFrame.current=requestAnimationFrame(draw);
    else draw(0);
  }
  function toggleZoom() { animateZoom(!focused); }
  function resetZoom() { if (focused) animateZoom(false); else clear(); }
  const medianLine = progress > 0 ? median : overallPoints;
  function bounds(points:ChartPoint[]) {
    const values = points.map(p=>p.y);
    const min = values.length ? Math.min(...values) : 0, max = values.length ? Math.max(...values) : 1;
    if (metric === "level") return experienceBounds(min,max);
    const range = max - min || Math.max(1, max * .2);
    let low = Math.max(0, min - range * .12), high = max + range * .15;
    if (metric === "survival") high = Math.min(100, high);
    if (high <= low) low = Math.max(0, high - 1);
    return {low,high};
  }
  const full = bounds(progress ? [...median,...playerPoints,...selectedPoints] : all);
  const close = progress ? bounds([
    ...playerPoints,...selectedPoints.filter(p=>p.x>=focusStart && p.x<=focusEnd),
    ...median.filter((_,i)=>(median[i+1]?.x ?? median[i].x)>=focusStart && (median[i-1]?.x ?? median[i].x)<=focusEnd)
  ]) : full;
  const low = full.low+(close.low-full.low)*progress, high = full.high+(close.high-full.high)*progress;
  const height = isHome ? (width < 500 ? 182 : 218) : width < 500 ? 235 : 270, left = metric === "survival" ? 66 : width < 400 ? 44 : 54, right = 18, top = 20, bottom = 34;
  const x = (v: number) => left + (v - minX) / Math.max(1, maxX - minX) * (width - left - right);
  const y = (v: number) => height - bottom - (v - low) / Math.max(1e-9, high - low) * (height - top - bottom);
  const n = (v: number, digits = 0) => v.toLocaleString(lang, { maximumFractionDigits: digits });
  const date = (at: number | null) => at == null ? "—" : new Date(at).toLocaleDateString(lang, { day: "numeric", month: "short", timeZone: "Europe/Moscow" });
  const format = (v: number) => n(metricDisplayValue(v,metric), metric === "level" ? 0 : metric === "kd" ? 2 : 1) + (metric === "survival" ? "%" : "");
  const metricLabel = t(metric === "level" ? "metric.level" : metric === "kd" ? data.identity.mode === "pve" ? "progression.timeline.metric.aiKd" : "metric.pmc_kd_ratio" : "metric.survival_rate");
  const ticks = profileChartTicks(axis === "days" ? [minX, (minX + maxX) / 2, maxX] : [minX, minX+(maxX-minX)/3, minX+(maxX-minX)*2/3, maxX], (v) => axis === "days" ? date(v) : n(v));
  const yTicks = metric === "level"
    ? levelTicks(low, high, height-top-bottom, current.at(-1)?.value)
    : profileChartTicks(Array.from({ length: 4 }, (_, i) => low + (high - low) * i / 3), v => n(v,1));
  const path = (points: ChartPoint[]) => points.map((p, i) => `${i ? "L" : "M"}${x(p.x)},${y(p.y)}`).join(" ");
  const last = current.at(-1), first = current[0], change = first && last ? metricDisplayValue(last.value,metric) - metricDisplayValue(first.value,metric) : null;
  const hasPrevious = new Set(source.map((p) => p.seriesId)).size > 1;

  useLayoutEffect(() => {
    const labels = [...(svgRef.current?.querySelectorAll<SVGTextElement>(".profile-chart-x-label") ?? [])];
    const accepted: DOMRect[] = [];
    for (const label of [...new Set([labels[0], labels.at(-1), ...labels.slice(1, -1)])]) {
      if (!label) continue;
      label.style.visibility = "visible";
      const box = label.getBBox();
      if (accepted.some((other) => box.x < other.x + other.width + 10 && box.x + box.width + 10 > other.x)) label.style.visibility = "hidden";
      else accepted.push(box);
    }
  }, [axis, width, minX, maxX, lang]);
  function show(item: ChartPoint) {
    setActive(item);
    setShown(item);
  }
  const clear = () => setActive(null);
  const displayed = shown && all.find((item) => item.kind === shown.kind && item.point.pointId === shown.point.pointId);
  const shownColor = displayed?.kind === "overall" ? "var(--profile-positive)" : displayed?.kind === "selected" ? "var(--profile-other)" : "var(--foreground)";
  const pointLabel = (item: ChartPoint) => `${item.kind === "overall" ? overallLabel : item.kind === "selected" ? selectedLabel : playerLabel}, ${item.kind === "overall" ? t("profile.raidRange", { min: item.point.raidMin ?? item.point.pmcRaids, max: item.point.raidMax ?? item.point.pmcRaids }) : date(profileProgressionTime(item.point))}: ${metricLabel} ${format(item.y)}, ${t("home.pointRaids", { n: n(item.point.pmcRaids) })}`;

  const historyControl = variant === "profile" && <label className="profile-select"><span className="sr-only">{t("profile.historyPeriod")}</span><select value={allHistory ? "all" : "current"} onChange={(event) => { setHistorySelection(event.target.value === "all"); clear(); }}><option value="current">{t("profile.currentSeries")}</option><option value="all">{t("profile.allHistory")}</option></select></label>;
  const options = ["level","kd","survival"] as const;
  const labelFor = (v:ProfileProgressMetric) => t(v==="level"?"metric.level":v==="survival"?"metric.survival_rate":data.identity.mode==="pve"?"progression.timeline.metric.aiKd":"metric.pmc_kd_ratio");
  const choose = (v:ProfileProgressMetric) => { setMetric(v); clear(); };
  return <section className="profile-progress-chart" aria-labelledby={titleId}>
    <h3 id={titleId} className="sr-only">{title ?? t("progression.timeline.title")}</h3>
    <div className="profile-progress-controls">
      <div className="profile-segments" role="group" aria-label={t("home.chartMetric")}>
        {options.map(value => <button key={value} type="button" data-metric={value} aria-pressed={metric === value} onClick={()=>choose(value)}>
          {labelFor(value)}
          {isProfile && <MetricPreview metric={value} data={data} lang={lang}/>}
        </button>)}
      </div>
      {!isProfile && historyControl}
    </div>
    <div className="profile-progress-topline">
      {isHome ? <span className="home-axis">{t("metric.pmc_raids")}</span> : <div className="profile-progress-summary">{last ? <>{!isProfile && <div><strong>{format(last.value)}</strong>{change != null && <span className={change < 0 ? "is-negative" : undefined}>{change > 0 ? "+" : change < 0 ? "−" : ""}{n(Math.abs(change), metric === "level" ? 0 : metric === "kd" ? 2 : 1)}{metric === "survival" ? ` ${t("home.percentPoints")}` : ""}</span>}</div>}<p>{date(profileProgressionTime(player[0] ?? last))} – {date(profileProgressionTime(last))}{variant === "profile" && allHistory && hasPrevious ? ` · ${t("profile.currentSeries")}: ${date(first ? profileProgressionTime(first) : null)}` : ""}</p></> : null}</div>}
      <div className="profile-chart-legend"><span><i aria-hidden="true" />{playerLabel}</span>{isHome ? (average.length > 0 && <span><i className="is-overall" aria-hidden="true" />{overallLabel}</span>) : <button type="button" className="profile-legend-toggle" aria-pressed={overall && axis === "raids"} disabled={!average.length} onClick={() => { if (axis === "days") { setAxis("raids"); setOverall(true); } else setOverall((value) => !value); clear(); }}><i className="is-overall" aria-hidden="true" />{overallLabel}</button>}{variant === "compare" ? <span><i className="is-other" aria-hidden="true" />{selectedLabel}</span> : comparison && <span><i className="is-other" aria-hidden="true" />{comparison.nickname}</span>}</div>
    </div>
    <div ref={ref} className="profile-line-chart" style={{ height }}>
      {all.length ? <svg ref={svgRef} viewBox={`0 0 ${width} ${height}`} role="group" aria-label={title ?? t("progression.timeline.title")}
        style={canZoom ? {cursor:focused ? "zoom-out" : "zoom-in",touchAction:"manipulation"} : undefined}
        onKeyDown={event => { if (event.key==="Escape") resetZoom(); }}
        onPointerMove={(event) => {
          if (moving || event.pointerType === "touch") return; const index = chartPointAtPointer(all.map((item) => ({ x: x(item.x), y: y(item.y) })), event); if (index == null) clear(); else show(all[index]); }}
        onPointerLeave={(event) => { if (event.pointerType !== "touch" && !event.currentTarget.querySelector(":focus-visible")) clear(); }}
        onClick={(event) => { if (canZoom) { toggleZoom(); return; }
          const index = chartPointAtPointer(all.map((item) => ({ x: x(item.x), y: y(item.y) })), event); if (index == null) clear(); else show(all[index]); }}>
        <defs><clipPath id={clipId}><rect x={left - 6} y={top - 6} width={width - left - right + 12} height={height - top - bottom + 12} /></clipPath></defs>
        {yTicks.map((tick) => <g key={tick.label} aria-hidden="true"><line x1={left} x2={width - right} y1={y(tick.value)} y2={y(tick.value)} stroke="var(--card-border)" /><text data-chart-tick x={left - 10} y={y(tick.value) + 4} textAnchor="end">{tick.label}</text></g>)}
        {ticks.map((tick, i) => {
          const anchor = i === 0 ? "start" as const : i === ticks.length - 1 ? "end" as const : "middle" as const;
          const obscure = interactive && active && displayed && Math.abs(x(tick.value)-x(displayed.x)) < (axis==="days" ? 78 : 54);
          return <text key={tick.label} className="profile-chart-x-label" data-chart-tick x={x(tick.value)} y={height - 6} textAnchor={anchor} fillOpacity={obscure ? 0 : undefined}>{tick.label}</text>;
        })}
        <g clipPath={`url(#${clipId})`}>
          {medianLine.length > 0 && <path className="profile-chart-line is-overall" data-series="overall" d={path(medianLine)} />}
          {comparison && selectedSegments.map((segment, i) => <path key={`selected-${i}`} data-series="selected" className="profile-chart-line is-selected" d={path(makePoints(segment, "selected"))} />)}
          {segments.map((segment, i) => <path key={i} data-series={segment[0]?.seriesId ?? "player"} className={`profile-chart-line ${segment[0]?.seriesId !== source.at(-1)?.seriesId ? "is-old" : ""}`} d={path(makePoints(segment, "player"))} />)}
          {all.map((item, i) => <g key={`${item.kind}:${item.point.pointId}:${i}`}>
            {item.kind === "overall" ? <rect x={x(item.x) - 3} y={y(item.y) - 3} width="6" height="6" fill="var(--profile-positive)" /> : <circle cx={x(item.x)} cy={y(item.y)} r="4" fill="var(--background)" stroke={item.kind === "selected" ? "var(--profile-other)" : "var(--foreground)"} strokeWidth="2" />}
          </g>)}
        </g>
        <ChartCrosshair point={displayed ? { x: x(displayed.x), y: y(displayed.y), xLabel: axis === "days" ? date(displayed.x) : n(displayed.x), yLabel: format(displayed.y), color: shownColor } : null} visible={!!active} left={left} bottom={height - bottom} labelY={height - 6} width={width} />
        {all.map((item) => <circle key={`${item.kind}:${item.point.pointId}`} className="profile-chart-hit" style={canZoom ? {cursor:"inherit"} : undefined} data-kind={item.kind} cx={x(item.x)} cy={y(item.y)} r="13" fill="transparent" role="button" tabIndex={0} aria-label={pointLabel(item)}
          onFocus={() => show(item)} onBlur={clear} onKeyDown={(event) => { if (event.key === "Escape") clear(); if (event.key === "Enter" || event.key === " ") { event.preventDefault(); if (canZoom) toggleZoom(); else show(item); } }} />)}
      </svg> : <p className="profile-chart-notice" role="status">{t("progression.noHistory")}</p>}
    </div>
    {variant === "profile" && <>
      <div className="profile-progress-foot">
        {isProfile ? <>
          {hasPrevious && historyControl}
          <label className="progress-choice">
            <span className="sr-only">{t("progression.timeline.axisHorizontal")}</span>
            <select value={axis} onChange={event=>{setAxis(event.target.value==="days"?"days":"raids");clear();}}>
              <option value="raids">{t("progression.timeline.axisPmcRaids")}</option>
              <option value="days">{t("progression.timeline.axisDays")}</option>
            </select>
          </label>
        </> : <div className="profile-segments" role="group" aria-label={t("progression.timeline.axisHorizontal")}><button type="button" aria-pressed={axis === "raids"} onClick={() => { setAxis("raids"); clear(); }}>{t("progression.timeline.axisPmcRaids")}</button><button type="button" aria-pressed={axis === "days"} onClick={() => { setAxis("days"); clear(); }}>{t("progression.timeline.axisDays")}</button></div>}
        {!isProfile && axis === "raids" && average.length > 0 && <button className="profile-text-button" type="button" aria-pressed={fullRange} onClick={() => { setFullRange((value) => !value); setOverall(true); clear(); }}>{t(fullRange ? "profile.playerRange" : "profile.fullRange")}</button>}
        {allHistory && hasPrevious && <span className="profile-history-key">{t("profile.previousCharacter")}</span>}
      </div>
      {!average.length && <p className="profile-chart-notice">{t("profile.averageUnavailable")}</p>}
    </>}
    {variant === "compare" && !average.length && <p className="profile-chart-notice" role="status">{t("profile.averageUnavailable")}</p>}
  </section>;
}

function MetricPreview({metric,data,lang}:{metric:ProfileProgressMetric;data:ChartData;lang:string}) {
  const key = metric==="level"?"xp":metric==="survival"?"survival":data.identity.mode==="pve"?"ai_kd":"pvp_kd";
  const points = profileProgressionSegments(data.metrics[key]?.player ?? [],metric,false).flat();
  const last = points.at(-1);
  if (!last) return null;
  const values = points.map(p=>p.value);
  const low = Math.min(...values), span = Math.max(...values)-low;
  const line = values.map((value,i)=>[2+64*i/Math.max(1,values.length-1),span ? 22-18*(value-low)/span : 13].join(",")).join(" ");
  return <span className="metric-preview">
    <strong>{metricDisplayValue(last.value,metric).toLocaleString(lang,{maximumFractionDigits:metric==="kd"?2:1})}{metric==="survival"?"%":""}</strong>
    <svg aria-hidden="true" viewBox="0 0 68 26" width="68" height="26"><polyline points={line} fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinejoin="round" /></svg>
  </span>;
}
