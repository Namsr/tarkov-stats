import type { IntervalStatus, ProgressionMode, SeasonalCounters } from "../../types/seasonal";
import {
  DAY_MS,
  buildSequentialIntervals,
  combineCheaterRisk,
  intervalAnomaly,
  percentileRank,
  progressionRisk,
  pvpKillsFor,
  type AnomalyMetric,
  type AnomalyPercentiles,
  type IntervalAnomalyResult,
  type IntervalMetrics,
} from "./analytics.ts";

export type ProgressionRiskReason =
  | "pmc_kills_per_raid"
  | "pvp_kd"
  | "survival_rate"
  | "xp_per_pmc_raid"
  | "all_kills_per_pmc_raid"
  | "pmc_raids_per_day";

/**
 * Interval DTO. SQLite queries map their rows to
 * this shape after restricting the query to one cycle, `mode = 'seasonal'`, and
 * non-banned profiles. `localDate` is the Moscow date persisted with the interval.
 */
export interface ProgressionDetailIntervalRow {
  mode: ProgressionMode;
  cycleId: string;
  aid: number;
  localDate: string;
  endedAt: number;
  elapsedDays: number;
  status: IntervalStatus;
  changes: SeasonalCounters;
}

export interface ProgressionRiskMarker {
  /** Exact interval endpoint used to bind the marker to a plotted point. */
  endedAt: number;
  date: string;
  score: number;
  reasons: ProgressionRiskReason[];
}

/** Compatible with the optional `risk` payload consumed by SeasonalPlayer. */
export interface SeasonalRiskPayload {
  combined: number;
  static: number;
  progression: number | null;
  confidence: { value: number; tier: "low" | "medium" | "high" };
  staticContribution: number;
  progressionContribution: number;
  staticReasons: string[];
  reasons: ProgressionRiskReason[];
  markers: ProgressionRiskMarker[];
}

/** Compatible with the optional `longTerm` payload consumed by SeasonalPlayer. */
export interface SeasonalLongTermPayload {
  xpPerDay: number | null;
  raidsPerDay: number | null;
  pmcKillsPerDay: number | null;
  pmcKillsPerRaid: number | null;
  nonPmcKillsPerDay: number | null;
  nonPmcKillsPerRaid: number | null;
  survivalRate: number | null;
  pvpKd: number | null;
  aiKd: number | null;
  overallPmcKd: number | null;
  intervals: number;
  coveredRaids: number;
}

export interface SeasonalProgressionDetails {
  risk: SeasonalRiskPayload;
  longTerm: SeasonalLongTermPayload;
}

export interface BuildSeasonalProgressionDetailsInput {
  mode?: ProgressionMode;
  cycleId: string;
  aid: number;
  /** Must be calculated by trusted server code; it is never accepted from a client request. */
  trustedStaticScore: number;
  /** Factor keys from the trusted existing single-profile score. */
  staticReasons?: readonly string[];
  /** All candidate rows for the cycle, not only rows belonging to the requested player. */
  intervals: readonly ProgressionDetailIntervalRow[];
  /** Materialized cycle-wide daily distributions; omitted by legacy callers. */
  populationPercentiles?: ProgressionPercentileDistributions;
  /** False while the shared comparison snapshot is warming. */
  comparisonsReady?: boolean;
}

export type ProgressionPercentileDistributions = Record<
  string,
  Partial<Record<AnomalyMetric, number[]>>
>;

interface ScoredInterval {
  row: ProgressionDetailIntervalRow;
  metrics: IntervalMetrics;
  anomaly: IntervalAnomalyResult;
}

const REASON_BY_METRIC: Record<AnomalyMetric, ProgressionRiskReason> = {
  killedPmcPerRaid: "pmc_kills_per_raid",
  pvpKd: "pvp_kd",
  survivalRate: "survival_rate",
  xpPerPmcRaid: "xp_per_pmc_raid",
  allPmcKillsPerRaid: "all_kills_per_pmc_raid",
  pmcRaidsPerDay: "pmc_raids_per_day",
};

const PER_RAID_METRICS = new Set<AnomalyMetric>([
  "killedPmcPerRaid",
  "survivalRate",
  "xpPerPmcRaid",
  "allPmcKillsPerRaid",
]);

function metricsFor(row: ProgressionDetailIntervalRow): IntervalMetrics | null {
  if (
    !(Number.isFinite(row.elapsedDays) && row.elapsedDays > 0) ||
    !Object.values(row.changes).every(Number.isFinite)
  ) return null;
  const result = buildSequentialIntervals([
    { profileUpdatedAt: 0, counters: exactIntervalBaseline() },
    { profileUpdatedAt: row.elapsedDays * DAY_MS, counters: row.changes },
  ])[0];
  return result?.status === "valid" ? result.metrics : null;
}

function zeroCounters(): SeasonalCounters {
  return {
    experience: 0,
    pmcRaids: 0,
    scavRaids: 0,
    pmcSurvived: 0,
    pmcDeaths: 0,
    pmcKills: 0,
    killedPmc: 0,
  };
}

/** Synthetic start-of-range snapshot for a single interval. It offers an exact
 *  counter so buildSequentialIntervals accepts an interval row's exact delta
 *  instead of falling back to `killedPmc`, which also contains Scav kills in
 *  regular/PvE rows. This must stay separate from `zeroCounters()`, which seeds
 *  the cross-interval sum: adding the key there would make a range with no exact
 *  counter anywhere report an exact zero rather than the legacy fallback. */
function exactIntervalBaseline(): SeasonalCounters {
  return { ...zeroCounters(), pmcKilledPmc: 0 };
}

function metricValue(metrics: IntervalMetrics, metric: AnomalyMetric): number | null {
  return metrics[metric];
}

export function buildProgressionPercentileDistributions(
  intervals: Iterable<ProgressionDetailIntervalRow>,
): ProgressionPercentileDistributions {
  const distributions: ProgressionPercentileDistributions = {};
  for (const row of intervals) {
    if (row.status !== "valid") continue;
    const metrics = metricsFor(row);
    if (!metrics) continue;
    const daily = distributions[row.localDate] ?? {};
    for (const metric of Object.keys(REASON_BY_METRIC) as AnomalyMetric[]) {
      if (PER_RAID_METRICS.has(metric) && row.changes.pmcRaids <= 0) continue;
      const value = metricValue(metrics, metric);
      if (value == null || !Number.isFinite(value)) continue;
      (daily[metric] ??= []).push(value);
    }
    distributions[row.localDate] = daily;
  }
  return distributions;
}

function uniqueReasons(anomaly: IntervalAnomalyResult): ProgressionRiskReason[] {
  return [...new Set(anomaly.reasons.map((reason) => REASON_BY_METRIC[reason.metric]))];
}

function buildLongTerm(rows: readonly { row: ProgressionDetailIntervalRow; metrics: IntervalMetrics }[]): SeasonalLongTermPayload {
  if (rows.length === 0) {
    return {
      xpPerDay: null,
      raidsPerDay: null,
      pmcKillsPerDay: null,
      pmcKillsPerRaid: null,
      nonPmcKillsPerDay: null,
      nonPmcKillsPerRaid: null,
      survivalRate: null,
      pvpKd: null,
      aiKd: null,
      overallPmcKd: null,
      intervals: 0,
      coveredRaids: 0,
    };
  }

  const totals = rows.reduce(
    (sum, entry) => {
      sum.days += entry.row.elapsedDays;
      for (const key of Object.keys(sum.changes) as (keyof SeasonalCounters)[]) {
        // Use the exact delta when present, preserving the existing legacy
        // fallback on intervals whose original exact counter is unavailable.
        const delta = key === "killedPmc" ? pvpKillsFor(entry.row.changes) : Number(entry.row.changes[key] ?? 0);
        sum.changes[key] = Number(sum.changes[key] ?? 0) + delta;
      }
      return sum;
    },
    { days: 0, changes: zeroCounters() },
  );
  const changes = totals.changes;
  const metrics = buildSequentialIntervals([
    { profileUpdatedAt: 0, counters: zeroCounters() },
    { profileUpdatedAt: totals.days * DAY_MS, counters: changes },
  ])[0]?.metrics;
  if (!metrics) throw new TypeError("valid intervals must produce aggregate metrics");

  return {
    xpPerDay: metrics.xpPerDay,
    raidsPerDay: metrics.pmcRaidsPerDay,
    pmcKillsPerDay: metrics.killedPmcPerDay,
    pmcKillsPerRaid: metrics.killedPmcPerRaid,
    nonPmcKillsPerDay: metrics.nonPmcKillsPerDay,
    nonPmcKillsPerRaid: metrics.nonPmcKillsPerRaid,
    survivalRate: metrics.survivalRate == null ? null : metrics.survivalRate * 100,
    pvpKd: metrics.pvpKd,
    aiKd: metrics.aiScavKd,
    overallPmcKd: metrics.overallPmcKd,
    intervals: rows.length,
    coveredRaids: changes.pmcRaids,
  };
}

export function buildSeasonalProgressionDetails(
  input: BuildSeasonalProgressionDetailsInput,
): SeasonalProgressionDetails {
  if (!Number.isFinite(input.trustedStaticScore)) {
    throw new TypeError("trustedStaticScore must be finite");
  }
  const eligible = input.intervals
    .filter((row) => row.mode === (input.mode ?? "seasonal") && row.cycleId === input.cycleId && row.status === "valid")
    .map((row) => ({ row, metrics: metricsFor(row) }))
    .filter((entry): entry is { row: ProgressionDetailIntervalRow; metrics: IntervalMetrics } => entry.metrics !== null);

  const populations = Object.groupBy(eligible, (entry) => entry.row.localDate);

  const player = eligible
    .filter((entry) => entry.row.aid === input.aid)
    .sort((a, b) => a.row.endedAt - b.row.endedAt);
  const scored: ScoredInterval[] = input.comparisonsReady === false ? [] : player.map((entry) => {
    const daily = populations[entry.row.localDate] ?? [];
    const percentiles = {} as AnomalyPercentiles;
    for (const metric of Object.keys(REASON_BY_METRIC) as AnomalyMetric[]) {
      const value = metricValue(entry.metrics, metric);
      const targetEligible = value != null && (!PER_RAID_METRICS.has(metric) || entry.row.changes.pmcRaids > 0);
      const population = input.populationPercentiles?.[entry.row.localDate]?.[metric] ?? daily
          .filter((candidate) => !PER_RAID_METRICS.has(metric) || candidate.row.changes.pmcRaids > 0)
          .map((candidate) => metricValue(candidate.metrics, metric))
          .filter((candidate): candidate is number => candidate != null && Number.isFinite(candidate));
      percentiles[metric] = targetEligible ? (percentileRank(value, population) ?? 0) : 0;
    }
    return { ...entry, anomaly: intervalAnomaly(percentiles) };
  });

  const latest = scored.slice(-14);
  const rawProgressionRisk = progressionRisk(latest.map((entry) => entry.anomaly.score));
  const coveredRaids = latest.reduce((sum, entry) => sum + entry.row.changes.pmcRaids, 0);
  const longestInterval = latest.reduce((maximum, entry) => Math.max(maximum, entry.row.elapsedDays), 1);
  const combined = combineCheaterRisk({
    staticScore: input.trustedStaticScore,
    intervalAnomalies: latest.map((entry) => entry.anomaly),
    intervalCount: latest.length,
    newPmcRaids: coveredRaids,
    elapsedDays: longestInterval,
  });
  const reasons = [...new Set(combined.reasons.map((reason) => REASON_BY_METRIC[reason.metric]))];

  return {
    risk: {
      combined: combined.score,
      static: Math.min(100, Math.max(0, input.trustedStaticScore)),
      progression: rawProgressionRisk == null ? null : rawProgressionRisk * 100,
      confidence: { value: combined.confidence.value, tier: combined.confidence.label },
      staticContribution: combined.staticContribution,
      progressionContribution: combined.progressionContribution,
      staticReasons: [...(input.staticReasons ?? [])],
      reasons,
      markers: scored
        .filter((entry) => entry.anomaly.score > 0)
        .map((entry) => ({
          endedAt: entry.row.endedAt,
          date: entry.row.localDate,
          score: entry.anomaly.score * 100,
          reasons: uniqueReasons(entry.anomaly),
        })),
    },
    longTerm: buildLongTerm(player),
  };
}
