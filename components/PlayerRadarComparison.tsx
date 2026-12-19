"use client";

import { useEffect, useId, useMemo, useRef, useState } from "react";
import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { useFavorites } from "@/lib/favorites/context";
import { useI18n } from "@/lib/i18n/context";
import { loadAverageJson } from "@/lib/client-average-request";
import { loadPlayerProfileResponse, PlayerProfileResponseError } from "@/lib/client-profile-request";
import type { ProfileBenchmarks } from "@/components/useProfileBenchmarks";
import { useProfilePanels } from "./ProfilePanels";
import ProfileRadar from "@/components/ProfileRadar";
import StatCard from "@/components/StatCard";
import AverageComparison from "@/components/AverageComparison";
import { killedPmcPerRaid } from "@/lib/killed-pmc-per-raid";
import type { ParsedPlayerStats } from "@/types/tarkov";
import type { ProfileComparisonStats } from "@/types/profile-view";
import type { AveragePeriod, AverageStatistic } from "@/lib/db";
import { comparisonCohortMetricValue, finiteNonNegativeMetricValue } from "@/lib/profile-cohort";
import type { GameMode } from "@/types/seasonal";

type Dimension = "hours" | "pmc_raids";
type MetricKey =
  | "kd_ratio"
  | "pmc_kd_ratio"
  | "kills_per_raid"
  | "killed_pmc_per_raid"
  | "pmc_survival_rate"
  | "longest_win_streak"
  | "level";

interface CohortMetricObject {
  value: number | null;
  count: number;
}

type CohortMetric = number | null | CohortMetricObject;

interface CohortResponse {
  strategy?: "matched" | "population";
  identity?: { aid?: number; mode?: GameMode; cycleId?: string };
  twoDimensional?: boolean;
  period?: AveragePeriod;
  statistic?: AverageStatistic;
  dimension?: Dimension;
  center?: number;
  targetN?: number;
  target?: number;
  required?: number;
  percent?: number;
  n?: number;
  quality?: "sufficient" | "unavailable";
  reason?: string;
  bounds?: {
    min?: number;
    max?: number;
    lo?: number;
    hi?: number;
  };
  min?: number;
  max?: number;
  averages?: Partial<Record<MetricKey, CohortMetric>>;
  ranges?: {
    hours?: { min?: number; max?: number; percent?: number };
    pmcRaids?: { min?: number; max?: number; percent?: number };
    raids?: { min?: number; max?: number; percent?: number };
  };
  actualRanges?: {
    hours?: { min?: number; max?: number } | null;
    pmcRaids?: { min?: number; max?: number } | null;
    raids?: { min?: number; max?: number } | null;
  };
}

type ComparisonStats = ParsedPlayerStats | ProfileComparisonStats;

interface CohortRange {
  min: number;
  max: number;
  percent: number;
}

interface NormalizedCohort {
  requestId: string;
  strategy: "matched" | "population";
  dimension: Dimension;
  center: number;
  targetN: number;
  percent: number;
  n: number;
  quality: "sufficient" | "unavailable";
  required: number;
  reason: string;
  twoDimensional: boolean;
  hoursRange: CohortRange | null;
  raidsRange: CohortRange | null;
  averages: Record<MetricKey, { value: number | null; count: number }>;
}

interface Props {
  onBenchmarks?: (group: ProfileBenchmarks) => void;
  aid: number;
  stats: ComparisonStats;
  mode?: GameMode;
  cycleId?: string;
  demo?: boolean;
  nickname?: string;
}

interface MetricDefinition {
  key: MetricKey;
  labelKey: string;
  get: (stats: ComparisonStats) => number | null;
  decimals: number;
  suffix?: string;
}

const METRICS: MetricDefinition[] = [
  { key: "kd_ratio", labelKey: "radar.metric.kd", get: (s) => s.kdRatio, decimals: 2 },
  { key: "pmc_kd_ratio", labelKey: "radar.metric.pmcKd", get: (s) => s.pmcKdRatio, decimals: 2 },
  {
    key: "kills_per_raid",
    labelKey: "radar.metric.killsPerRaid",
    get: (s) => s.killsPerRaid,
    decimals: 2,
  },
  {
    key: "pmc_survival_rate",
    labelKey: "radar.metric.pmcSurvival",
    get: (s) => s.pmcSurvivalRate,
    decimals: 1,
    suffix: "%",
  },
  {
    key: "longest_win_streak",
    labelKey: "radar.metric.winStreak",
    get: (s) => s.longestWinStreak,
    decimals: 0,
  },
  { key: "level", labelKey: "radar.metric.level", get: (s) => s.level, decimals: 0 },
  {
    key: "killed_pmc_per_raid", labelKey: "metric.killed_pmc_per_raid", decimals: 2,
    get: (s) => "killedPmcPerRaid" in s ? finiteNonNegativeMetricValue(s.killedPmcPerRaid) : killedPmcPerRaid(s),
  },
];

const DEMO_AVERAGES: Record<MetricKey, number> = {
  killed_pmc_per_raid: 0.8,
  kd_ratio: 4.1,
  pmc_kd_ratio: 1.55,
  kills_per_raid: 3.2,
  pmc_survival_rate: 47,
  longest_win_streak: 7,
  level: 35,
};

const DEMO_PLAYER: Record<MetricKey, number> = {
  killed_pmc_per_raid: 1.6,
  kd_ratio: 6.4,
  pmc_kd_ratio: 2.35,
  kills_per_raid: 4.15,
  pmc_survival_rate: 61,
  longest_win_streak: 11,
  level: 44,
};

const DEMO_FAVORITE: Record<MetricKey, number> = {
  killed_pmc_per_raid: 0.6,
  kd_ratio: 3.2,
  pmc_kd_ratio: 1.1,
  kills_per_raid: 2.65,
  pmc_survival_rate: 39,
  longest_win_streak: 16,
  level: 29,
};

function finiteNonNegative(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

function rangeFromInput(input: { min?: number; max?: number; percent?: number } | undefined, fallbackPercent: number): CohortRange | null {
  if (!input || !Number.isFinite(Number(input.min)) || !Number.isFinite(Number(input.max))) return null;
  return {
    min: Number(input.min),
    max: Number(input.max),
    percent: Number(input.percent ?? fallbackPercent),
  };
}

function finiteCount(value: unknown): number {
  const count = Number(value);
  return Number.isFinite(count) && count >= 0 ? count : 0;
}

function normalizeResponse(
  input: CohortResponse,
  hoursCenter: number,
  raidsCenter: number,
  sourceAid: number,
  mode: GameMode,
  cycleId: string,
  statistic: AverageStatistic,
  period: AveragePeriod
): NormalizedCohort {
  const rawN = Number(input.n ?? 0);
  const n = finiteNonNegative(rawN) ? rawN : 0;
  const averages = {} as NormalizedCohort["averages"];
  for (const metric of METRICS) {
    const raw = input.averages?.[metric.key];
    averages[metric.key] =
      typeof raw === "number"
        ? { value: finiteNonNegative(raw) ? raw : null, count: n }
        : raw && typeof raw === "object"
          ? {
              value: finiteNonNegative(raw.value) ? raw.value : null,
              count: finiteCount(raw.count),
            }
          : { value: null, count: 0 };
  }

  const rawTargetN = Number(input.required ?? input.targetN ?? input.target ?? 20);
  const rawRequired = Number(input.required ?? input.targetN ?? input.target ?? 20);
  return {
    requestId: `${sourceAid}:${mode}:${cycleId}:${hoursCenter}:${raidsCenter}:${input.statistic ?? statistic}:${input.period ?? period}`,
    dimension: "hours",
    center: hoursCenter,
    targetN: Math.max(20, finiteNonNegative(rawTargetN) ? rawTargetN : 20),
    required: Math.max(20, finiteNonNegative(rawRequired) ? rawRequired : 20),
    percent: Number(input.percent ?? 30),
    n,
    quality: input.quality === "sufficient" ? "sufficient" : "unavailable",
    strategy: input.strategy === "population" ? "population" : "matched",
    reason: input.reason ?? "insufficient",
    twoDimensional: input.twoDimensional === true || Boolean(input.ranges?.hours && (input.ranges.pmcRaids ?? input.ranges.raids)),
    hoursRange: rangeFromInput(
      input.actualRanges ? input.actualRanges.hours ?? undefined : input.ranges?.hours,
      Number(input.percent ?? 30),
    ),
    raidsRange: rangeFromInput(
      input.actualRanges
        ? input.actualRanges.pmcRaids ?? input.actualRanges.raids ?? undefined
        : input.ranges?.pmcRaids ?? input.ranges?.raids,
      Number(input.percent ?? 30),
    ),
    averages,
  };
}

function demoCohort(
  hoursCenter: number,
  raidsCenter: number,
  statistic: AverageStatistic,
  period: AveragePeriod
): NormalizedCohort {
  const percent = 15;
  return {
    requestId: `demo:${hoursCenter}:${raidsCenter}:${statistic}:${period}`,
    strategy: "matched",
    dimension: "hours",
    center: hoursCenter,
    targetN: 20,
    percent,
    n: 184,
    quality: "sufficient",
    required: 20,
    reason: "",
    twoDimensional: true,
    hoursRange: {
      min: Math.floor(hoursCenter * (1 - percent / 100)),
      max: Math.ceil(hoursCenter * (1 + percent / 100)),
      percent,
    },
    raidsRange: {
      min: Math.floor(raidsCenter * (1 - percent / 100)),
      max: Math.ceil(raidsCenter * (1 + percent / 100)),
      percent,
    },
    averages: Object.fromEntries(
      METRICS.map((metric) => [metric.key, { value: DEMO_AVERAGES[metric.key], count: 184 }])
    ) as NormalizedCohort["averages"],
  };
}

function valuesFromStats(stats: ComparisonStats): Record<MetricKey, number | null> {
  return Object.fromEntries(
    METRICS.map((metric) => [metric.key, finiteNonNegativeMetricValue(metric.get(stats))]),
  ) as Record<MetricKey, number | null>;
}

export default function PlayerRadarComparison({ aid, stats, mode = "regular", cycleId = "persistent", demo = false, nickname, onBenchmarks }: Props) {
  const { t, lang } = useI18n();
  const isProfile = useProfilePanels();
  const favoriteHintId = useId();
  const pathname = usePathname();
  const router = useRouter();
  const searchParams = useSearchParams();
  const statistic: AverageStatistic =
    isProfile || searchParams.get("statistic") === "median" ? "median" : "trimmed_mean";
  const urlPeriod: AveragePeriod =
    mode !== "arena" && searchParams.get("period") === "90d" ? "90d" : "all";
  const [selectedPeriod, setSelectedPeriod] = useState<AveragePeriod>(urlPeriod);
  const period = mode === "arena" ? "all" : isProfile ? "90d" : selectedPeriod;
  const { authStatus, favorites } = useFavorites();
  const [remoteCohort, setRemoteCohort] = useState<NormalizedCohort | null>(null);
  const [cohortLoading, setCohortLoading] = useState(!demo);
  // A flag, not a string: the effect that sets it no longer re-runs on a language
  // switch, so a stored message would keep rendering in the language it was
  // created in. Translated at render instead, as the panel does for its series.
  const [cohortError, setCohortError] = useState(false);
  const [showFavorite, setShowFavorite] = useState(demo);
  const [selectedAid, setSelectedAid] = useState<number | null>(null);
  const [favoriteProfile, setFavoriteProfile] = useState<{
    requestId: string;
    stats: ComparisonStats;
  } | null>(null);
  const [favoriteLoading, setFavoriteLoading] = useState(false);
  // `key` is translated at render so the message tracks the language; `message`
  // carries a transport-level string that no dictionary can own, and `null` means
  // "fall back to `key`". Nothing thrown locally may put dictionary text there.
  const [favoriteError, setFavoriteError] = useState<{ key: string; message: string | null } | null>(null);

  useEffect(() => setSelectedPeriod(urlPeriod), [urlPeriod]);

  // Similarity is intentionally two-dimensional in both modes. The values
  // below are only request identity hints for legacy handlers; the server
  // derives the trusted centers from aid and the verified profile snapshot.
  const hoursCenter = Number.isFinite(Number(stats.hoursPlayed)) ? Number(stats.hoursPlayed) : 0;
  const raidsCenter = Number.isFinite(Number(stats.pmcRaids)) ? Number(stats.pmcRaids) : 0;
  const cohortRequestId = `${aid}:${mode}:${cycleId}:${hoursCenter}:${raidsCenter}:${statistic}:${period}`;

  // Neither request below carries a language: the cohort parameters are the aid,
  // mode, cycle, centers, statistic and period, and the favorite is identified by
  // mode/cycle/aid. `t` is memoized on `lang`, so it changed identity on every
  // EN/RU toggle and re-ran both effects with unchanged inputs — a fetch on every
  // EN/RU toggle, a browser-cached re-parse of the same cohort at best and a round
  // trip once max-age=60 has expired, plus a setCohortLoading(true) and a
  // setFavoriteProfile(null) that flashed the whole comparison into loading (and
  // left it aria-busy) for data that had not moved. The ref keeps the throws
  // current; the render body translates the two error states, which no longer
  // re-run on a switch. Declared before both effects so it is up to date when
  // they run.
  const translate = useRef(t);
  useEffect(() => {
    translate.current = t;
  }, [t]);

  useEffect(() => {
    if (demo) return;
    const controller = new AbortController();
    const params = new URLSearchParams({
      aid: String(aid),
      cycle: cycleId,
      mode,
      statistic,
      period,
    });
    // Arena remains on the legacy endpoint; persistent PvE now uses the same
    // server-derived two-dimensional cohort as regular PvP.
    if (mode === "arena") {
      params.set("dimension", "hours");
      params.set("center", String(hoursCenter));
      params.set("excludeAid", String(aid));
    }
    setCohortLoading(true);
    setCohortError(false);
    const endpoint = mode === "seasonal" ? "/api/seasonal/cohort" : "/api/average/cohort";
    const apply = (payload: CohortResponse) => {
        if (payload.identity && (
          (payload.identity.aid != null && payload.identity.aid !== aid) ||
          (payload.identity.mode != null && payload.identity.mode !== mode) ||
          (payload.identity.cycleId != null && payload.identity.cycleId !== cycleId)
        )) {
          throw new Error(translate.current("radar.error.cohort"));
        }
        const normalized = normalizeResponse(payload, hoursCenter, raidsCenter, aid, mode, cycleId, statistic, period);
        if (!controller.signal.aborted && normalized.requestId === cohortRequestId) {
          setRemoteCohort(normalized); setCohortError(false); setCohortLoading(false);
        }
    };
    loadAverageJson<CohortResponse>(`${endpoint}?${params.toString()}`, {
      signal: controller.signal, retryUnavailable: true, onUpdate: apply,
    })
      .then(apply)
      .catch(() => {
        if (controller.signal.aborted) return;
        setRemoteCohort(null);
        // Browser fetch errors are implementation details (for example,
        // "Failed to fetch"). Keep them behind the localized app message, which
        // the render body resolves against the current language.
        setCohortError(true);
      })
      .finally(() => {
        if (!controller.signal.aborted) setCohortLoading(false);
      });
    return () => controller.abort();
    // `t` is read through `translate` so a language switch cannot re-run this effect
    // and re-request the cohort with unchanged parameters.
  }, [aid, cohortRequestId, cycleId, demo, hoursCenter, mode, period, raidsCenter, statistic]);

  function changeStatistic(next: AverageStatistic) {
    if (next === statistic) return;
    const params = new URLSearchParams(searchParams.toString());
    if (next === "median") params.set("statistic", next);
    else params.delete("statistic");
    const query = params.toString();
    router.replace((query ? `${pathname}?${query}` : pathname) + window.location.hash, { scroll: false });
  }

  function changePeriod(next: AveragePeriod) {
    if (next === period) return;
    setSelectedPeriod(next);
    const params = new URLSearchParams(searchParams.toString());
    if (next === "90d") params.set("period", next);
    else params.delete("period");
    const query = params.toString();
    router.replace((query ? `${pathname}?${query}` : pathname) + window.location.hash, { scroll: false });
  }

  const eligibleFavorites = useMemo(
    () => favorites.filter((favorite) => favorite.aid !== aid),
    [aid, favorites]
  );
  const defaultFavoriteAid =
    eligibleFavorites.find((favorite) => favorite.isMain)?.aid ?? eligibleFavorites[0]?.aid ?? null;
  const effectiveFavoriteAid = eligibleFavorites.some((favorite) => favorite.aid === selectedAid)
    ? selectedAid
    : defaultFavoriteAid;
  const favoriteRequestId =
    effectiveFavoriteAid == null ? null : `${mode}:${cycleId}:${effectiveFavoriteAid}`;
  const favoriteStats =
    favoriteProfile?.requestId === favoriteRequestId ? favoriteProfile.stats : null;

  useEffect(() => {
    if (
      demo ||
      !showFavorite ||
      authStatus !== "authenticated" ||
      !effectiveFavoriteAid ||
      !favoriteRequestId
    ) {
      return;
    }
    let cancelled = false;
    setFavoriteLoading(true);
    setFavoriteError(null);
    setFavoriteProfile(null);
    const favoriteParams = new URLSearchParams({
      aid: String(effectiveFavoriteAid),
      mode,
      cycle: cycleId,
    });
    loadPlayerProfileResponse<{
          identity?: { aid?: number; mode?: GameMode; cycleId?: string };
          stats?: ParsedPlayerStats;
          comparisonStats?: ProfileComparisonStats;
        }>(`/api/player/profile?${favoriteParams}`)
      .then(({ ok, body: payload }) => {
        const nextStats = payload.comparisonStats ?? payload.stats;
        const identityMatches = payload.identity?.aid === effectiveFavoriteAid
            && payload.identity.mode === mode
            && payload.identity.cycleId === cycleId;
        if (!ok || !nextStats || !identityMatches) {
          // Whatever is thrown here lands in `message` and is rendered verbatim, so
          // it must not be dictionary text: a translated throw would freeze in the
          // language of the failure. This class is the one the catch below maps to
          // `message: null`, which hands the render back to the stored key.
          throw new PlayerProfileResponseError();
        }
        return nextStats;
      })
      .then((payload) => {
        if (!cancelled) {
          setFavoriteProfile({ requestId: favoriteRequestId, stats: payload });
        }
      })
      .catch(() => {
        if (!cancelled) {
          setFavoriteError({
            key: "radar.error.favorite",
            message: null,
          });
        }
      })
      .finally(() => {
        if (!cancelled) setFavoriteLoading(false);
      });
    return () => {
      cancelled = true;
    };
    // Same reasoning as the cohort effect above: the favorite is identified by
    // mode/cycle/aid, so `t` here re-blanked the card on every EN/RU toggle.
  }, [authStatus, cycleId, demo, effectiveFavoriteAid, favoriteRequestId, mode, showFavorite]);

  const cohort = demo
    ? demoCohort(hoursCenter, raidsCenter, statistic, period)
    : remoteCohort?.requestId === cohortRequestId
      ? remoteCohort
      : null;
  const playerStatsKnown = demo || mode === "arena" || stats.pvpStatsKnown !== false;
  const favoriteStatsKnown = demo || mode === "arena" || favoriteStats?.pvpStatsKnown !== false;
  const playerValues = demo ? DEMO_PLAYER : playerStatsKnown ? valuesFromStats(stats) : null;
  const favoriteValues = demo
    ? DEMO_FAVORITE
    : favoriteStats && favoriteStatsKnown
      ? valuesFromStats(favoriteStats)
      : null;

  const favoriteDisabledReason = demo ? "" : authStatus === "loading" ? t("radar.favorite.sessionLoading")
    : authStatus === "unauthenticated" ? t("radar.favorite.authRequired")
    : authStatus === "error" ? t("radar.favorite.authError")
    : eligibleFavorites.length === 0 ? t("radar.favorite.empty") : "";
  const favoriteDisabled = Boolean(favoriteDisabledReason);
  const useFavorite = showFavorite && !favoriteDisabled;
  const otherName = useFavorite
    ? demo ? t("radar.demoFavorite") : eligibleFavorites.find((favorite) => favorite.aid === effectiveFavoriteAid)?.nickname || t("radar.series.favorite")
    : isProfile && period === "90d" ? (lang === "ru" ? "Медиана · 90 дней" : "90-day median") : t("radar.series.average");
  const rows = METRICS.map((metric, index) => {
    const average = cohort?.averages[metric.key];
    const baseline = cohort?.quality === "sufficient" && cohort.twoDimensional
      ? comparisonCohortMetricValue(cohort.strategy, average ?? { value: null, count: 0 })
      : null;
    return {
      key: metric.key, label: t(metric.labelKey),
      shortLabel: t(["radar.metric.kd", "radar.metric.pmcKd", "home.radarKills", "home.radarSurvival", "home.radarStreak", "metric.level"][index] ?? metric.labelKey),
      a: playerValues?.[metric.key] ?? null, b: useFavorite ? favoriteValues?.[metric.key] ?? null : baseline,
      baseline, digits: metric.decimals, percent: metric.suffix === "%",
    };
  });
  const kd = rows.find((row) => row.key === "pmc_kd_ratio")?.baseline ?? null;
  const survival = rows.find((row) => row.key === "pmc_survival_rate")?.baseline ?? null;
  useEffect(() => {
    onBenchmarks?.({ kd, survival, median: statistic === "median" });
  }, [kd, survival, statistic, onBenchmarks]);

  const killedPmcRow = rows.find((row) => row.key === "killed_pmc_per_raid")!;
  const formatRate = (value: number | null) => value === null ? t("common.notAvailable")
    : value.toLocaleString(lang, { minimumFractionDigits: 2, maximumFractionDigits: 2 });

  return <div className="profile-comparison" aria-busy={cohortLoading || (useFavorite && favoriteLoading) || undefined}>
    <h2 className="section-heading">{t("profile.section.comparison")}</h2>
    <div className="profile-comparison-controls">
      <div className="profile-segments" role="group" aria-label={t("home.compareWith")}>
        <button type="button" aria-pressed={!useFavorite} onClick={() => setShowFavorite(false)}>{t("home.averagePlayer")}</button>
        <span className={favoriteDisabled ? "disabled-control-hint" : undefined} tabIndex={favoriteDisabled ? 0 : undefined} role={favoriteDisabled ? "group" : undefined} aria-label={favoriteDisabled ? t("home.anotherPlayer") : undefined} aria-describedby={favoriteDisabled ? favoriteHintId : undefined}>
          <button type="button" aria-pressed={useFavorite} disabled={favoriteDisabled} aria-describedby={favoriteDisabled ? favoriteHintId : undefined} onClick={() => setShowFavorite(true)}>{t("home.anotherPlayer")}</button>
          {favoriteDisabled && <span id={favoriteHintId} role="tooltip" className="disabled-control-tooltip">{favoriteDisabledReason}</span>}
        </span>
      </div>
      {useFavorite && <label className="profile-select"><span className="sr-only">{t("radar.favorite.select")}</span><select value={demo ? "demo" : effectiveFavoriteAid ?? ""} onChange={(event) => setSelectedAid(Number(event.target.value))}>
        {demo ? <option value="demo">{t("radar.demoFavorite")}</option> : eligibleFavorites.map((favorite) => <option key={favorite.aid} value={favorite.aid}>{favorite.nickname || `#${favorite.aid}`}</option>)}
      </select></label>}
    </div>
    {!isProfile && <div className="profile-comparison-method">
      <label className="profile-select"><span className="sr-only">{t("average.statistic.label")}</span><select value={statistic} onChange={(event) => changeStatistic(event.target.value as AverageStatistic)}><option value="trimmed_mean">{t("average.statistic.trimmedMean")}</option><option value="median">{t("average.statistic.median")}</option></select></label>
      {mode !== "arena" && <label className="profile-select"><span className="sr-only">{t("average.period.label")}</span><select value={period} onChange={(event) => changePeriod(event.target.value as AveragePeriod)}><option value="all">{t("average.period.all")}</option><option value="90d">{t("average.period.last90Days")}</option></select></label>}
    </div>}
    {(cohortLoading || cohortError || (useFavorite && (favoriteLoading || favoriteError))) && <p className="profile-chart-notice" role="status">{cohortError
      ? t("radar.error.cohort")
      : useFavorite && favoriteError
        ? favoriteError.message ?? t(favoriteError.key)
        : t("common.loading")}</p>}
    {!playerStatsKnown && <p className="profile-chart-notice" role="status">{t("radar.incompletePvp.player")}</p>}
    {useFavorite && favoriteStats && !favoriteStatsKnown && <p className="profile-chart-notice" role="status">{t("radar.incompletePvp.favorite")}</p>}
    <ProfileRadar key={`${aid}:${mode}:${cycleId}:${statistic}:${period}:${useFavorite}:${effectiveFavoriteAid}`} metrics={isProfile ? rows : rows.filter((row) => row.key !== "killed_pmc_per_raid")} playerName={nickname || ("nickname" in stats ? stats.nickname : t("radar.series.player"))} otherName={otherName} />
    {!isProfile && <div className="profile-comparison-rate" data-compare-metric="killedPmcPerRaid">
      <div><StatCard label={t("metric.killed_pmc_per_raid")} value={formatRate(killedPmcRow.a)} />
        <AverageComparison value={killedPmcRow.a} average={killedPmcRow.baseline} />
      </div>
      <StatCard label={t("radar.series.average")} value={formatRate(killedPmcRow.baseline)} />
      {useFavorite && <StatCard className="profile-comparison-rate__favorite" label={otherName} value={formatRate(killedPmcRow.b)} />}
    </div>}
  </div>;
}
