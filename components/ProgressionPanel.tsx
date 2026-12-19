"use client";

import { startTransition, useEffect, useMemo, useRef, useState } from "react";
import { useProfilePanels } from "./ProfilePanels";
import ProgressionTimelineChart from "@/components/ProgressionTimelineChart";
import CompactDetails from "@/components/CompactDetails";
import StatCard from "@/components/StatCard";
import { useFavorites } from "@/lib/favorites/context";
import { favoriteKey } from "@/lib/favorites/identity";
import { useI18n } from "@/lib/i18n/context";
import { loadAverageJson } from "@/lib/client-average-request";
import {
  timelineHasPlayerHistory as responseHasPlayerHistory,
  timelineHasPoints as responseHasPoints,
  validTimelineResponse as isValidTimelineResponse,
} from "@/lib/progression-timeline-response";
import type { LevelBand } from "@/lib/seasonal/ui";
import type { ProgressionTimelineResponse } from "@/types/seasonal";

const timelineCache = new Map<string, ProgressionTimelineResponse>();

interface SecondaryTimeline {
  aid: number;
  nickname: string;
  timeline: ProgressionTimelineResponse;
}

interface ComparisonSelection {
  ownerKey: string;
  aid: string;
}

export interface ProgressionRiskPayload {
  combined: number;
  static: number | null;
  progression: number | null;
  confidence: { value: number; tier: "low" | "medium" | "high" };
  staticContribution: number;
  progressionContribution: number;
  staticReasons: string[];
  reasons: string[];
}

function number(value: number | null | undefined, digits = 1): string {
  return value == null || !Number.isFinite(value)
    ? "—"
    : value.toLocaleString(undefined, { maximumFractionDigits: digits });
}

function validRisk(value: unknown): value is ProgressionRiskPayload {
  if (!value || typeof value !== "object") return false;
  const risk = value as Partial<ProgressionRiskPayload>;
  return Number.isFinite(risk.combined) &&
    (risk.static === null || Number.isFinite(risk.static)) &&
    (risk.progression === null || Number.isFinite(risk.progression)) &&
    Boolean(risk.confidence && Number.isFinite(risk.confidence.value)) &&
    Number.isFinite(risk.staticContribution) &&
    Number.isFinite(risk.progressionContribution) &&
    Array.isArray(risk.staticReasons) &&
    Array.isArray(risk.reasons);
}

function validTimelineResponse(
  value: unknown,
  expected: { aid: number; mode: string; cycleId: string },
): value is ProgressionTimelineResponse {
  if (!value || typeof value !== "object") return false;
  const timeline = value as Partial<ProgressionTimelineResponse>;
  if (!timeline.identity) return false;
  return timeline.identity.aid === expected.aid &&
    timeline.identity.mode === expected.mode &&
    timeline.identity.cycleId === expected.cycleId &&
    isValidTimelineResponse(value, expected);
}

function timelineHasPoints(timeline: ProgressionTimelineResponse | null): boolean {
  return responseHasPoints(timeline);
}

function timelineHasPlayerHistory(timeline: ProgressionTimelineResponse | null): boolean {
  if (!timeline) return false;
  const metrics = [timeline.metrics.xp, timeline.metrics.pvp_kd, timeline.metrics.ai_kd, timeline.metrics.survival];
  return metrics.some((metric) => Boolean(metric && Array.isArray(metric.player) && metric.player.length > 0)) &&
    responseHasPlayerHistory(timeline);
}

export default function ProgressionPanel({
  aid,
  onRiskChange,
  mode = "regular",
  cycleId = "persistent",
  profileUpdatedAt,
  refreshRevision = 0,
  forceRefresh = false,
}: {
  aid: number;
  hours: number;
  pmcRaids: number;
  onRiskChange?: (risk: ProgressionRiskPayload | null) => void;
  mode?: "regular" | "pve" | "seasonal";
  cycleId?: string;
  levelBands?: LevelBand[];
  profileUpdatedAt?: number | null;
  refreshRevision?: number;
  forceRefresh?: boolean;
}) {
  const { t, lang } = useI18n();
  const isProfile = useProfilePanels();
  const {
    enabled: favoritesEnabled,
    loading: favoritesLoading,
    authStatus,
    favorites,
  } = useFavorites();
  const [data, setData] = useState<ProgressionTimelineResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [secondaryAttempt, setSecondaryAttempt] = useState(0);
  const retryKey = useRef<string | null>(null);
  const secondaryRetryKey = useRef<string | null>(null);
  const mainIdentityKey = `${mode}\0${cycleId}\0${aid}`;
  const [selection, setSelection] = useState<ComparisonSelection>(() => ({ ownerKey: mainIdentityKey, aid: "" }));
  const selectedAid = selection.ownerKey === mainIdentityKey ? selection.aid : "";
  const [secondary, setSecondary] = useState<SecondaryTimeline | null>(null);
  const [secondaryLoading, setSecondaryLoading] = useState(false);
  const [secondaryError, setSecondaryError] = useState(false);
  const secondaryGeneration = useRef(0);
  const secondaryController = useRef<AbortController | null>(null);
  // The timeline does not depend on the language, but `t` is memoized on `lang` and
  // was in the load effect's dependencies, so every EN/RU switch re-ran the effect
  // and re-fetched /api/progression/timeline with unchanged parameters. The ref
  // keeps the error strings current instead. Declared before the load effect so it
  // is already up to date when that one runs.
  const translate = useRef(t);
  useEffect(() => {
    translate.current = t;
  }, [t]);

  useEffect(() => {
    const controller = new AbortController();
    const cacheKey = `${mode}\0${cycleId}\0${aid}`;
    const cached = timelineCache.get(cacheKey) ?? null;
    const retry = retryKey.current === cacheKey;
    retryKey.current = null;
    const abortForNavigation = () => controller.abort();
    window.addEventListener("profile-mode-navigate", abortForNavigation, { once: true });
    setLoading(cached === null);
    setError(false);
    setData(cached);
    onRiskChange?.(cached?.history?.ready && validRisk(cached.risk) ? cached.risk : null);

    const loadTimeline = async () => {
      try {
        const params = new URLSearchParams({
          mode,
          cycle: cycleId,
          aid: String(aid),
        });
        const result = await loadAverageJson<unknown>(`/api/progression/timeline?${params}`, {
          signal: controller.signal,
          forceRefresh: forceRefresh || refreshRevision > 0 || retry,
          retryUnavailable: true, maxUnavailableRetries: 2,
          onUpdate: (next) => {
            if (!validTimelineResponse(next, { aid, mode, cycleId })) return;
            timelineCache.set(cacheKey, next);
            startTransition(() => {
              if (controller.signal.aborted) return;
              setData(next); setError(false);
              onRiskChange?.(next.history?.ready && validRisk(next.risk) ? next.risk : null);
            });
          },
        });
        if (!validTimelineResponse(result, { aid, mode, cycleId })) {
          throw new Error(translate.current(mode === "pve" ? "progression.unavailable.pve" : "progression.unavailable"));
        }
        if (controller.signal.aborted) return;
        timelineCache.set(cacheKey, result);
        startTransition(() => {
          if (controller.signal.aborted) return;
          setData(result);
          onRiskChange?.(result.history?.ready && validRisk(result.risk) ? result.risk : null);
        });
      } catch (caught: unknown) {
        if (caught instanceof Error && caught.name === "AbortError") return;
        if (!controller.signal.aborted) setError(true);
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    };

    void loadTimeline();

    return () => {
      window.removeEventListener("profile-mode-navigate", abortForNavigation);
      controller.abort();
    };
    // `t` is read through `translate` so a language switch cannot re-run this effect.
  }, [aid, attempt, cycleId, forceRefresh, mode, onRiskChange, profileUpdatedAt, refreshRevision]);

  const history = data?.history;
  const longTerm = data?.longTerm;
  const hasPoints = timelineHasPoints(data);
  const eligibleFavorites = useMemo(
    () => favorites.filter((favorite) => favorite.aid !== aid),
    [aid, favorites],
  );
  const selectedFavorite = eligibleFavorites.find((favorite) => String(favorite.aid) === selectedAid) ?? null;
  const selectedNickname = selectedFavorite
    ? selectedFavorite.nickname?.trim() || t("progression.compare.playerId", { aid: selectedFavorite.aid })
    : "";
  const selectedCacheKey = selectedFavorite
    ? `${mode}\0${cycleId}\0${selectedFavorite.aid}`
    : null;
  const cachedSecondary = selectedCacheKey ? timelineCache.get(selectedCacheKey) ?? null : null;
  const secondaryCandidate = selectedFavorite && secondary?.aid === selectedFavorite.aid
    ? secondary.timeline
    : cachedSecondary;
  const activeSecondary = selectedFavorite && secondaryCandidate && validTimelineResponse(
    secondaryCandidate,
    { aid: selectedFavorite.aid, mode, cycleId },
  )
    ? { aid: selectedFavorite.aid, nickname: selectedNickname, timeline: secondaryCandidate }
    : null;
  const compareTitle = lang==="ru" ? "Сравнить с избранным" : "Compare with favorite";
  const compareHint = `progression-hint-${mode}-${cycleId}-${aid}`;
  const mainReady = !loading && Boolean(data) && hasPoints;
  const compareNotice = favoritesLoading
    ? t("progression.compare.loadingFavorites")
    : authStatus === "loading"
      ? t("progression.compare.authLoading")
      : !favoritesEnabled
        ? authStatus === "error"
          ? t("progression.compare.authError")
          : t("progression.compare.authRequired")
        : favorites.length === 0
          ? t("progression.compare.noFavorites")
          : eligibleFavorites.length === 0
            ? t("progression.compare.noEligible")
            : loading
              ? t("progression.compare.historyLoading")
              : !data || !hasPoints
                ? t("progression.compare.noHistory")
                : "";
  const secondaryHasPoints = timelineHasPlayerHistory(activeSecondary?.timeline ?? null);
  const showSecondaryLoading = Boolean(selectedFavorite && !activeSecondary && secondaryLoading);
  const showSecondaryError = Boolean(selectedFavorite && secondaryError);

  const selectComparison = (nextAid: string) => {
    secondaryController.current?.abort();
    secondaryController.current = null;
    secondaryGeneration.current += 1;
    setSelection({ ownerKey: mainIdentityKey, aid: nextAid });
    setSecondary(null);
    setSecondaryLoading(Boolean(nextAid));
    setSecondaryError(false);
  };

  useEffect(() => {
    secondaryController.current?.abort();
    secondaryController.current = null;
    secondaryGeneration.current += 1;
    setSelection({ ownerKey: mainIdentityKey, aid: "" });
    setSecondary(null);
    setSecondaryLoading(false);
    setSecondaryError(false);
  }, [mainIdentityKey]);

  useEffect(() => {
    if (selectedAid && !eligibleFavorites.some((favorite) => String(favorite.aid) === selectedAid)) {
      secondaryController.current?.abort();
      secondaryController.current = null;
      secondaryGeneration.current += 1;
      setSelection({ ownerKey: mainIdentityKey, aid: "" });
      setSecondary(null);
      setSecondaryLoading(false);
      setSecondaryError(false);
    }
  }, [eligibleFavorites, mainIdentityKey, selectedAid]);

  useEffect(() => {
    secondaryController.current?.abort();
    secondaryController.current = null;
    const generation = ++secondaryGeneration.current;
    const favorite = eligibleFavorites.find((item) => String(item.aid) === selectedAid);
    if (!favorite) {
      setSecondary(null);
      setSecondaryLoading(false);
      setSecondaryError(false);
      return;
    }

    const controller = new AbortController();
    secondaryController.current = controller;
    const abortForNavigation = () => controller.abort();
    window.addEventListener("profile-mode-navigate", abortForNavigation, { once: true });
    const cacheKey = `${mode}\0${cycleId}\0${favorite.aid}`;
    const retry = secondaryRetryKey.current === cacheKey;
    secondaryRetryKey.current = null;
    const cached = timelineCache.get(cacheKey) ?? null;
    const nickname = favorite.nickname?.trim() || translate.current("progression.compare.playerId", { aid: favorite.aid });
    setSecondary(cached ? { aid: favorite.aid, nickname, timeline: cached } : null);
    setSecondaryLoading(cached === null);
    setSecondaryError(false);

    const loadSecondary = async () => {
      try {
        const params = new URLSearchParams({
          mode,
          cycle: cycleId,
          aid: String(favorite.aid),
        });
        const result = await loadAverageJson<unknown>(`/api/progression/timeline?${params}`, {
          signal: controller.signal,
          forceRefresh: retry,
          retryUnavailable: true, maxUnavailableRetries: 2,
          onUpdate: (next) => {
            if (generation !== secondaryGeneration.current || !validTimelineResponse(next, { aid: favorite.aid, mode, cycleId })) return;
            timelineCache.set(cacheKey, next);
            startTransition(() => {
              if (controller.signal.aborted || generation !== secondaryGeneration.current) return;
              setSecondary({ aid: favorite.aid, nickname, timeline: next }); setSecondaryError(false);
            });
          },
        });
        if (!validTimelineResponse(result, { aid: favorite.aid, mode, cycleId })) {
          throw new Error(translate.current("progression.compare.error"));
        }
        if (controller.signal.aborted || generation !== secondaryGeneration.current) return;
        timelineCache.set(cacheKey, result);
        startTransition(() => {
          if (controller.signal.aborted || generation !== secondaryGeneration.current) return;
          setSecondary({ aid: favorite.aid, nickname, timeline: result });
          setSecondaryError(false);
        });
      } catch (caught: unknown) {
        if (caught instanceof Error && caught.name === "AbortError") return;
        if (!controller.signal.aborted && generation === secondaryGeneration.current) {
          setSecondaryError(true);
        }
      } finally {
        if (!controller.signal.aborted && generation === secondaryGeneration.current) {
          setSecondaryLoading(false);
        }
      }
    };

    void loadSecondary();
    return () => {
      window.removeEventListener("profile-mode-navigate", abortForNavigation);
      controller.abort();
      if (secondaryController.current === controller) secondaryController.current = null;
    };
    // Same reasoning as the load effect above: the comparison parameters carry no
    // language, and entering this effect aborts whatever request is in flight, so
    // `t` here cancelled and re-issued the favorite's timeline on every EN/RU toggle.
  }, [cycleId, eligibleFavorites, mode, secondaryAttempt, selectedAid]);

  return <section className="profile-progression" aria-labelledby="progression-heading">
    <div className="profile-progress-heading"><h2 id="progression-heading" className="section-heading">{t("player.progression")}</h2>
      {isProfile && !favoritesEnabled ? <span className="disabled-control-hint panel-compare-disabled" tabIndex={0} role="group" aria-describedby={compareHint} aria-label={t("progression.compare.label")}>
        <button type="button" className="profile-text-button" disabled aria-describedby={compareHint}>
          {compareTitle}
        </button>
        <span className="disabled-control-tooltip" role="tooltip" id={compareHint}>{authStatus==="unauthenticated" ? t("radar.favorite.authRequired") : compareNotice}</span>
      </span> : <CompactDetails floating={isProfile} summary={isProfile ? compareTitle : t("progression.compare.label")} className="profile-progress-favorite">
        {(!isProfile || !compareNotice) && <label htmlFor={`progression-compare-${mode}-${cycleId}-${aid}`} className="profile-select">
          <span className="sr-only">{t("progression.compare.label")}</span>
          <select id={`progression-compare-${mode}-${cycleId}-${aid}`} value={selectedAid} disabled={!mainReady || favoritesLoading || !favoritesEnabled || eligibleFavorites.length === 0} onChange={(event) => selectComparison(event.target.value)} aria-busy={showSecondaryLoading || loading}>
            <option value="">{t("progression.compare.clear")}</option>
            {eligibleFavorites.map((favorite) => <option key={favoriteKey(favorite)} value={String(favorite.aid)}>{favorite.nickname?.trim() || t("progression.compare.playerId", { aid: favorite.aid })}</option>)}
          </select>
        </label>}
        {compareNotice && <p className="profile-chart-notice" role="status">{compareNotice}</p>}
      </CompactDetails>}
    </div>
    {data?.comparison.status === "warming" && <p className="profile-chart-notice" role="status">{t("progression.comparisonWarming")}</p>}
    {showSecondaryLoading && <p className="profile-chart-notice" role="status">{t("progression.compare.loading")}</p>}
    {showSecondaryError && <div className="profile-chart-notice"><p role="status">{t("progression.compare.error")}</p><button type="button" className="profile-text-button" onClick={() => { secondaryRetryKey.current = `${mode}\0${cycleId}\0${selectedAid}`; setSecondaryAttempt((value) => value + 1); }}>{t("leaderboard.retry")}</button></div>}
    {activeSecondary && !showSecondaryLoading && !secondaryHasPoints && !showSecondaryError && <p className="profile-chart-notice" role="status">{t("progression.compare.noHistory")}</p>}
    {loading && <div className="h-72 skeleton rounded-xl" role="status" aria-label={t("common.loading")} />}
    {error && <div className="profile-chart-notice"><p role="status">{t(mode === "pve" ? "progression.unavailable.pve" : "progression.unavailable")}</p><button type="button" className="profile-text-button" onClick={() => { retryKey.current = mainIdentityKey; setAttempt((value) => value + 1); }}>{t("leaderboard.retry")}</button></div>}
    {!loading && <>
      {history && !history.ready && !hasPoints && <p className="profile-chart-notice" role="status">{t("progression.collecting")}</p>}
      {data && <ProgressionTimelineChart key={mainIdentityKey} data={data} title={t("progression.timeline.title")} comparison={activeSecondary && secondaryHasPoints ? activeSecondary : undefined} />}
      {!isProfile && history && <CompactDetails summary={t("progression.dataDetails")} className="profile-progress-details">
        <div className="seasonal-chart__meta">
          <span>{t(history.ready ? "progression.ready" : "progression.collecting")}</span>
          <span>{t("progression.snapshots", { n: history.snapshotCount })}</span>
          <span>{t("progression.intervals", { n: history.intervalCount })}</span>
          <span>{t("progression.allIntervals", { n: history.allIntervalCount ?? history.intervalCount })}</span>
          <span>{t("progression.raidIntervals", { n: history.raidIntervalCount ?? 0 })}</span>
          {history.firstObservedAt && <span>{t("progression.firstObserved", { date: new Date(history.firstObservedAt).toLocaleString(undefined, { timeZone: "Europe/Moscow" }) })}</span>}
          {history.lastObservedAt && <span>{t("progression.lastObserved", { date: new Date(history.lastObservedAt).toLocaleString(undefined, { timeZone: "Europe/Moscow" }) })}</span>}
        </div>
        {history.ready && <section className="profile-statistics"><div><h3>{t("seasonal.longTerm")}</h3><div className="data-ledger">
          <StatCard label={t("seasonal.metric.survival")} value={number(longTerm?.survivalRate)} suffix={longTerm?.survivalRate == null ? undefined : "%"} />
          <StatCard label={t("seasonal.metric.pvpKd")} value={number(longTerm?.pvpKd)} />
          <StatCard label={t("seasonal.metric.aiKd")} value={number(longTerm?.aiKd)} />
          <StatCard label={t("seasonal.metric.overallPmcKd")} value={number(longTerm?.overallPmcKd)} />
          <StatCard label={t("seasonal.metric.intervals")} value={longTerm?.intervals ?? history.intervalCount} />
          <StatCard label={t("seasonal.metric.coveredRaids")} value={longTerm?.coveredRaids ?? "—"} />
        </div></div></section>}
      </CompactDetails>}
    </>}
  </section>;
}
