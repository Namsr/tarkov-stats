import type { ProfileViewMetric } from "@/types/profile-view";
import type { ParsedPlayerStats } from "@/types/tarkov";

export interface RegularProfileOverview {
  nickname: string;
  pmcKdRatio: number | null;
  pmcSurvivalRate: number | null;
  pmcRaids: number | null;
  hoursPlayed: number | null;
}

function finite(value: number): number | null {
  return Number.isFinite(value) ? value : null;
}

export function regularProfileOverview(stats: ParsedPlayerStats, mode: "regular" | "pve" = "regular"): RegularProfileOverview {
  return {
    nickname: typeof stats.nickname === "string" ? stats.nickname : "",
    pmcKdRatio: mode === "pve" ? finite(stats.kdRatio) : stats.pvpStatsKnown === false ? null : finite(stats.pmcKdRatio),
    pmcSurvivalRate: mode === "pve" ? finite(stats.survivalRate) : stats.regularRiskInputs?.survived === null ? null : finite(stats.pmcSurvivalRate),
    pmcRaids: finite(mode === "pve" ? stats.totalRaids : stats.pmcRaids),
    hoursPlayed: finite(stats.hoursPlayed),
  };
}

export type ProfileMode = "regular" | "pve" | "seasonal";

export function overviewLabelsFor(mode: ProfileMode, t: (key: string) => string) {
  return [
    t(mode === "pve" ? "player.kdAll" : "player.pmcKd"),
    t(mode === "pve" ? "player.survivalRate" : "seasonal.pmcSurvival"),
    t(mode === "pve" ? "player.totalRaids" : "player.pmcRaids"),
    t("metric.hours"),
  ];
}

export function profileNumber(value: number | null | undefined, lang: string, digits: number, fallback: string) {
  if (value == null || !Number.isFinite(value)) return fallback;
  return value >= 0 && value < 1000 && Number.isInteger(value)
    ? value : value.toLocaleString(lang, { maximumFractionDigits: digits });
}

export function profileCards(
  mode: ProfileMode,
  values: readonly [number | null, number | null, number | null, number | null],
  t: (key: string) => string,
  lang: string,
): ProfileViewMetric[] {
  return overviewLabelsFor(mode, t).map((label, index) => ({
    label,
    value: profileNumber(values[index], lang, [2, 1, 0, 0][index], t("common.notAvailable")),
    suffix: index === 1 && Number.isFinite(values[index]) ? "%" : undefined,
  }));
}

export function regularProfileCards(
  overview: RegularProfileOverview,
  t: (key: string) => string,
  lang: string,
  mode: ProfileMode = "regular",
): ProfileViewMetric[] {
  return profileCards(mode, [overview.pmcKdRatio, overview.pmcSurvivalRate, overview.pmcRaids, overview.hoursPlayed], t, lang);
}
