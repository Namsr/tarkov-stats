import type { SeasonalProfile, SeasonalStats } from "@/types/seasonal";
import { seasonalKdRatio } from "@/lib/seasonal/ui";

export type SeasonalFavorite = SeasonalStats & {
  nickname: string;
  profileUpdatedAt: number;
  hoursPlayed: number | null;
};

export function seasonalFavorite(profile: SeasonalProfile): SeasonalFavorite {
  const { seasonalStats: stats, counters: c } = profile;
  return {
    nickname: profile.nickname,
    profileUpdatedAt: profile.profileUpdatedAt,
    hoursPlayed: profile.lifetimePvpHours,
    totalRaids: stats?.totalRaids ?? c.pmcRaids + c.scavRaids,
    totalKills: stats ? stats.totalKills : c.scavRaids ? null : c.pmcKills,
    deaths: stats ? stats.deaths : c.scavRaids ? null : c.pmcDeaths,
    survivedRaids: stats?.survivedRaids ?? c.pmcSurvived,
    runThrough: stats?.runThrough ?? null,
    survivalRate: stats?.survivalRate ?? null,
    kdRatio: seasonalKdRatio(stats, c),
    pmcKdRatio: stats?.pmcKdRatio ?? (c.pmcDeaths ? c.killedPmc / c.pmcDeaths : null),
    killsPerRaid: stats?.killsPerRaid ?? (c.pmcRaids ? c.pmcKills / c.pmcRaids : null),
    pmcSurvivalRate: stats?.pmcSurvivalRate ?? (c.pmcRaids ? c.pmcSurvived * 100 / c.pmcRaids : null),
    level: stats?.level ?? null,
    prestige: stats?.prestige ?? profile.staticSignals?.prestige ?? null,
    longestWinStreak: stats?.longestWinStreak ?? profile.staticSignals?.longestWinStreak ?? null,
    achievementsCount: stats?.achievementsCount ?? profile.seasonalAchievements?.length ?? null,
  };
}
