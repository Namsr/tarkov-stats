import type { ArenaModeKey } from "../../types/arena";
import type { LeaderboardMode, LeaderboardSort } from "../../types/leaderboard";

export const LEADERBOARD_SORTS = ["primary", "score", "kd", "killsPerMatch", "kills", "hours"] as const satisfies readonly LeaderboardSort[];

export function leaderboardSorts(mode: LeaderboardMode, arenaMode: ArenaModeKey) {
  const alternate = mode === "arena" && (arenaMode === "blastGang" || arenaMode === "lastHero");
  return LEADERBOARD_SORTS.filter((sort) => (sort !== "score" || alternate) &&
    (sort !== "primary" || mode !== "arena" || arenaMode !== "lastHero"));
}

export function leaderboardPillKey(sort: LeaderboardSort, mode: LeaderboardMode, arenaMode: ArenaModeKey) {
  if (sort === "primary" && mode === "arena" && arenaMode === "blastGang") return "leaderboard.column.bestArp";
  if (sort === "primary" && mode === "arena" && arenaMode === "lastHero") return "leaderboard.pills.perMatch";
  if (sort === "primary" || sort === "score") return "leaderboard.pills.score";
  if (sort === "killsPerMatch") return mode === "arena" ? "leaderboard.pills.perMatch" : "leaderboard.pills.perRaid";
  return sort === "kd" ? "leaderboard.pills.kd" : sort === "kills" ? "leaderboard.pills.kills" : "leaderboard.pills.hours";
}
