"use client";

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useI18n } from "@/lib/i18n/context";
import { HOME_RADAR_METRICS, homePercentageDifference, homeRadarRatio, type HomeProfile, type HomeCohort } from "@/lib/home-showcase";
import { loadPlayerProfileResponse } from "@/lib/client-profile-request";
import { comparisonCohortMetricValue, finiteNonNegativeMetricValue } from "@/lib/profile-cohort";
import { useFavorites } from "@/lib/favorites/context";
import type { GameMode } from "@/types/seasonal";
import { useChartWidth } from "./useChartWidth";

export default function HomeComparison({ profile, cohort, gameMode, cycleId, onRetryCohort }: {
  profile: HomeProfile | null | undefined;
  cohort: HomeCohort | null | undefined;
  onRetryCohort?: () => void;
  /** Game mode of the displayed snapshot: the block never mixes modes. */
  gameMode: GameMode;
  /** Cycle of the displayed snapshot, carried by the seasonal favorite request. */
  cycleId: string | null;
}) {
  const { t, lang } = useI18n();
  const [mode, setMode] = useState<"average" | "favorite">("average");
  const [active, setActive] = useState<{ index: number; x: number; y: number } | null>(null);
  const [favAid, setFavAid] = useState<number | null>(null);
  const [attempt, setAttempt] = useState(0);
  const retryKey = useRef<string | null>(null);
  const [favoriteResult, setFavoriteResult] = useState<{ key: string; profile: HomeProfile | null } | null>(null);
  const { favorites, authStatus, loading: favsLoading } = useFavorites();
  const tooltipRef = useRef<HTMLDivElement>(null);
  const { ref, width } = useChartWidth(720);
  const mobile = width < 500, height = mobile ? 280 : 290, radius = mobile ? Math.max(32, Math.min(92, (width - 168) / 1.75)) : 94;
  const name = profile?.viewModel.identity.nickname ?? "";
  const isGuest = authStatus === "unauthenticated";
  // Favorites are pinned globally by AID (one row per account, whatever mode
  // it was first starred in). The picker lists every pin; only the radar fetch
  // below is scoped to the showcased mode and cycle.
  const defaultFavAid = favorites.find((favorite) => favorite.isMain)?.aid ?? favorites[0]?.aid ?? null;
  const effectiveFavAid = favAid != null && favorites.some((favorite) => favorite.aid === favAid) ? favAid : defaultFavAid;
  const canCompareFavorite = authStatus === "authenticated" && !favsLoading && effectiveFavAid != null;
  // One cache key per aid and mode: the previous mode's payload must never be
  // read as the current one while the next request is in flight.
  const favoriteKey = effectiveFavAid == null ? null : `${gameMode}:${cycleId ?? "persistent"}:${effectiveFavAid}`;
  const favProfile = canCompareFavorite && favoriteResult?.key === favoriteKey ? favoriteResult.profile : undefined;
  const favEntry = favorites.find((favorite) => favorite.aid === effectiveFavAid);
  const favName = favProfile?.viewModel.identity.nickname ?? favEntry?.nickname ?? (effectiveFavAid != null ? `AID ${effectiveFavAid}` : "");
  const otherName = mode === "average" ? t("home.median90") : favName;
  useEffect(() => {
    if (mode !== "favorite" || !canCompareFavorite || effectiveFavAid == null || favoriteKey == null || (gameMode === "seasonal" && cycleId == null)) return;
    const key: string = favoriteKey;
    const controller = new AbortController();
    const force = retryKey.current === key;
    retryKey.current = null;
    setFavoriteResult(null);
    const params = new URLSearchParams({ aid: String(effectiveFavAid), mode: gameMode });
    if (cycleId != null) params.set("cycle", cycleId);
    async function loadFavorite() {
      try {
        const response = await loadPlayerProfileResponse<HomeProfile>(`/api/player/profile?${params}`, { force, signal: controller.signal });
        const body = response.body;
        const identityMatches = body.identity?.aid === effectiveFavAid && body.identity?.mode === gameMode
          && body.identity?.cycleId === (cycleId ?? "persistent");
        if (!controller.signal.aborted) setFavoriteResult({ key, profile: response.ok && identityMatches && body.viewModel ? body : null });
      } catch { if (!controller.signal.aborted) setFavoriteResult({ key, profile: null }); }
    }
    void loadFavorite();
    return () => { controller.abort(); };
  }, [mode, canCompareFavorite, effectiveFavAid, favoriteKey, gameMode, cycleId, attempt]);

  const favProfileKnown = favProfile && favProfile.comparisonStats?.pvpStatsKnown !== false;
  const loading = profile === undefined || (mode === "average" && cohort === undefined) || (mode === "favorite" && (favsLoading || (canCompareFavorite && favProfile === undefined)));
  const ready = Boolean(profile) && profile?.comparisonStats?.pvpStatsKnown !== false && (mode === "average" ? cohort?.quality === "sufficient" : Boolean(favProfileKnown));
  const statusKey = mode === "favorite" && isGuest ? "home.favoriteNeedAuth"
    : mode === "favorite" && authStatus === "error" ? "home.comparisonUnavailable"
    : mode === "favorite" && !favsLoading && favorites.length === 0 ? "home.noFavorites"
    : loading ? "common.loading" : "home.comparisonUnavailable";
  // The homepage passes a normalized cohort, but a payload without radar
  // averages must still degrade to an empty baseline set instead of throwing.
  const averages: HomeCohort["averages"] = cohort?.averages ?? {};
  const cohortStrategy = cohort?.strategy ?? "matched";
  const metrics = HOME_RADAR_METRICS.map((metric) => {
    const average = averages[metric.key];
    const baseline = comparisonCohortMetricValue(cohortStrategy, average ?? { value: null, count: 0 });
    const playerValue = finiteNonNegativeMetricValue(profile?.comparisonStats?.[metric.stat]);
    const favoriteValue = finiteNonNegativeMetricValue(favProfile?.comparisonStats?.[metric.stat]);
    return { ...metric, baseline: mode === "average" ? baseline : Math.max(playerValue ?? 0, favoriteValue ?? 0) || 1, a: playerValue, b: mode === "average" ? baseline : favoriteValue };
  });
  const point = (index: number, r: number) => { const angle = ([-150, -90, -30, 30, 90, 150][index] * Math.PI) / 180; return { x: width / 2 + Math.cos(angle) * r, y: height / 2 + Math.sin(angle) * r }; };
  const polygon = (points: { x: number; y: number }[]) => points.map((p) => `${p.x},${p.y}`).join(" ");
  const number = (value: number | null, digits: number) => value == null || !Number.isFinite(value) || value < 0 ? "—" : value.toLocaleString(lang, { minimumFractionDigits: digits, maximumFractionDigits: digits });
  const valueText = (value: number | null, index: number) => number(value, metrics[index].digits) + (value != null && index === 3 ? "%" : "");
  const differenceText = (index: number) => { const difference = homePercentageDifference(metrics[index].a, metrics[index].b); return difference == null ? "—" : `${difference > 0 ? "+" : difference < 0 ? "−" : ""}${number(Math.abs(difference), 1)}%`; };
  const differenceLabel = t("home.radarDifference", { name: mode === "average" ? t("home.median90") : otherName });
  const selected = active ? metrics[active.index] : null;

  useLayoutEffect(() => {
    const tooltip = tooltipRef.current;
    if (!active || !tooltip) return;
    const { width: tipWidth, height: tipHeight } = tooltip.getBoundingClientRect();
    const left = active.x + 14 + tipWidth > width - 8 ? active.x - tipWidth - 14 : active.x + 14;
    const top = active.y + 14 + tipHeight > height - 8 ? active.y - tipHeight - 14 : active.y + 14;
    tooltip.style.left = `${Math.max(8, Math.min(left, width - tipWidth - 8))}px`;
    tooltip.style.top = `${Math.max(8, Math.min(top, height - tipHeight - 8))}px`;
  }, [active, width, height, lang]);

  function show(index: number, p: { x: number; y: number }, event?: { clientX: number; clientY: number; currentTarget: SVGCircleElement }) {
    const bounds = event?.currentTarget.ownerSVGElement?.getBoundingClientRect();
    setActive({ index, x: event && bounds ? event.clientX - bounds.left : p.x, y: event && bounds ? event.clientY - bounds.top : p.y });
  }

  return <>
    <div className="home-segments home-compare-switch" role="group" aria-label={t("home.compareWith")}>
      <button type="button" aria-pressed={mode === "average"} onClick={() => { setMode("average"); setActive(null); }}>{t("home.averagePlayer")}</button>
      <button type="button" aria-pressed={mode === "favorite"} aria-disabled={isGuest} title={isGuest ? t("home.favoriteNeedAuth") : undefined}
        onClick={() => { if (!isGuest) { setMode("favorite"); setActive(null); } }}>{t("home.favoritePlayer")}</button>
    </div>

    {mode === "favorite" && !isGuest && !favsLoading && favorites.length > 0 && <label className="home-compare-favorite">
      <span>{t("home.favoritePlayer")}</span>
      <select value={effectiveFavAid ?? ""} onChange={(event) => { setFavAid(Number(event.target.value)); setActive(null); }}>
        {favorites.map((favorite) => <option key={favorite.aid} value={favorite.aid}>{favorite.nickname ?? `AID ${favorite.aid}`}</option>)}
      </select>
    </label>}
    {mode === "average" && onRetryCohort && <button type="button" className="home-text-link" onClick={onRetryCohort}>{t("leaderboard.retry")}</button>}
    {mode === "favorite" && canCompareFavorite && favProfile === null && <button type="button" className="home-text-link" onClick={() => { retryKey.current = favoriteKey; setAttempt((value) => value + 1); }}>{t("leaderboard.retry")}</button>}
    {ready && mode === "favorite" && <p className="home-risk-note">{t("home.favoriteScale")}</p>}
    {ready && <div className="home-radar-legend"><span><i aria-hidden="true" />{name}</span><span><i className="home-other-key" aria-hidden="true" />{otherName}</span></div>}
    <div ref={ref} className="home-comparison-chart">
      {!ready ? <p className="home-empty" role="status">{t(statusKey)}</p> : <>
        <svg viewBox={`0 0 ${width} ${height}`} role="group" aria-label={t("home.radarTitle")}>
          {[.25, .5, .75, 1].map((ratio) => <polygon key={ratio} points={polygon(metrics.map((_, index) => point(index, radius * ratio)))} fill="none" stroke="var(--card-border)" strokeWidth={ratio === 1 ? 1.5 : 1} />)}
          {metrics.map((metric, index) => { const p = point(index, radius); return <line key={metric.key} x1={width / 2} y1={height / 2} x2={p.x} y2={p.y} stroke="var(--card-border)" />; })}
          {(["b", "a"] as const).map((series) => {
            const points = metrics.map((metric, index) => { const ratio = homeRadarRatio(metric[series], metric.baseline); return ratio == null ? null : point(index, ratio * radius); });
            const color = series === "a" ? "var(--foreground)" : "var(--muted-strong)";
            return <g key={series}>
              {points.every((p) => p != null) && <polygon className="home-radar-series" points={polygon(points)} fill={series === "a" ? color : "none"} fillOpacity=".06" stroke={color} strokeWidth={2.5} strokeDasharray={series === "b" ? "7 6" : undefined} />}
              {points.map((p, index) => p && <g key={index}>{series === "a" ? <circle cx={p.x} cy={p.y} r={4} fill={color} /> : <rect x={p.x - 3.5} y={p.y - 3.5} width={7} height={7} fill={color} />}</g>)}
            </g>;
          })}
          {metrics.map((metric, index) => {
            const p = point(index, radius + (index !== 1 && index !== 4 ? 62 : 28)), side = index !== 1 && index !== 4, right = index === 2 || index === 3;
            const x = mobile && side ? right ? width - 4 : 4 : p.x;
            const axisKey = ["radar.metric.kd", "radar.metric.pmcKd", "home.radarKills", "home.radarSurvival", "home.radarStreak", "metric.level"][index];
            return <text key={metric.key} x={x} y={p.y} textAnchor={mobile && side ? right ? "end" : "start" : "middle"} className="home-radar-label" dy={side ? -7 : -5}>{t(axisKey).split("|").map((line, row) => <tspan key={row} x={x} dy={row ? 17 : 0}>{line}</tspan>)}
              <tspan x={x} dy="16" fill={metric.a == null || metric.b == null || metric.a === metric.b ? "var(--foreground)" : metric.a > metric.b ? "var(--profile-positive)" : "var(--danger)"}>
                {metric.a == null || metric.b == null || metric.a === metric.b ? "" : metric.a > metric.b ? "↑ " : "↓ "}{valueText(metric.a, index)}
              </tspan><tspan fill="var(--foreground)"> / {valueText(metric.b, index)}</tspan>
            </text>;
          })}
          {metrics.flatMap((metric, index) => (["b", "a"] as const).map((series) => {
            const ratio = homeRadarRatio(metric[series], metric.baseline);
            if (ratio == null) return null;
            const p = point(index, ratio * radius);
            return <circle key={`${metric.key}-${series}`} className="home-radar-hit" data-series={series} data-metric={metric.key} cx={p.x} cy={p.y} r={16} fill="transparent" tabIndex={series === "a" ? 0 : -1} role="button"
              aria-label={`${t(metric.label)}: ${name} ${valueText(metric.a, index)}, ${otherName} ${valueText(metric.b, index)}. ${differenceLabel}: ${differenceText(index)}`}
              onPointerEnter={(event) => show(index, p, event)} onPointerMove={(event) => show(index, p, event)} onPointerLeave={(event) => { if (!event.currentTarget.matches(":focus-visible")) setActive(null); }}
              onFocus={() => show(index, p)} onBlur={() => setActive(null)} onClick={(event) => show(index, p, event)}
              onKeyDown={(event) => { if (event.key === "Escape") setActive(null); if (event.key === "Enter" || event.key === " ") { event.preventDefault(); show(index, p); } }} />;
          }))}
        </svg>
        {active && selected && <div ref={tooltipRef} className="home-radar-tooltip" role="status">
          <strong>{t(selected.label)}</strong><div><span>{name}</span><b>{valueText(selected.a, active.index)}</b></div><div><span>{otherName}</span><b>{valueText(selected.b, active.index)}</b></div>
          <div className="home-radar-difference"><span>{differenceLabel}</span><b>{differenceText(active.index)}</b></div>
          {selected.b === 0 && selected.a !== 0 && <p>{t("home.noPercentage")}</p>}
        </div>}
      </>}
    </div>
    {ready && <div className="sr-only"><table><caption>{t("home.radarTitle")}</caption><thead><tr><th scope="col">{t("home.metric")}</th><th scope="col">{name}</th><th scope="col">{otherName}</th></tr></thead><tbody>{metrics.map((metric, index) => <tr key={metric.key}><th scope="row">{t(metric.label)}</th><td>{valueText(metric.a, index)}</td><td>{valueText(metric.b, index)}</td></tr>)}</tbody></table></div>}
  </>;
}
