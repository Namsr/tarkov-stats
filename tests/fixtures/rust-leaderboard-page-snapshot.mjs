import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const root = resolve(import.meta.dirname, "../..");
registerHooks({
  resolve(specifier, context, next) {
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(root, specifier.slice(2) + ".ts")).href };
    }
    try { return next(specifier, context); }
    catch (error) {
      if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return next(specifier + ".ts", context);
      throw error;
    }
  },
});

const { leaderboardScopeConfigs } = await import("../../lib/leaderboard/config.ts");
const { initializeLeaderboardSchema, publishLeaderboardScope } = await import("../../lib/leaderboard/publication.ts");
const { materializeCandidate } = await import("../../lib/leaderboard/materialize.ts");

export function seedLeaderboardPageFixture(directory) {
  const env = {
    SQLITE_PATH: join(directory, "players.db"),
    PROGRESSION_SQLITE_PATH: join(directory, "progression.db"),
    LEADERBOARD_SQLITE_PATH: join(directory, "leaderboards.db"),
    LEADERBOARD_ENABLED: "true",
    LEADERBOARD_ACTIVITY_CUTOFF_MS: "100",
    LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100",
    LEADERBOARD_ARP_SEASON_ID: "fixture-season",
    LEADERBOARD_ARP_SEASON_CONFIRMED: "true",
    SEASONAL_ENABLED: "false",
  };
  const prior = Object.fromEntries(Object.keys(env).map(key => [key, process.env[key]]));
  Object.assign(process.env, env);
  let players, progression, publication;
  try {
    players = new DatabaseSync(env.SQLITE_PATH);
    progression = new DatabaseSync(env.PROGRESSION_SQLITE_PATH);
    publication = new DatabaseSync(env.LEADERBOARD_SQLITE_PATH);
    players.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    progression.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);" +
      "CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,confirmed_banned INTEGER)");
    initializeLeaderboardSchema(publication);
    const formula = { killsWeight: 0.4, kdWeight: 0.3, killsPerMatchWeight: 0.3,
      smoothing: 20, referenceTotalKills: 500, referenceKillsPerMatch: 1, referenceDeathsPerMatch: 0.5 };
    const configs = leaderboardScopeConfigs();
    for (const config of configs) {
      const row = materializeCandidate({ aid: 512, nickname: "Fixture " + config.mode + (config.arenaPeriod ? " " + config.arenaPeriod : ""),
        sourceUpdatedAt: 1, parserVersion: 0, activityAt: 101, activitySource: "skill", matches: 20,
        kills: 60, deaths: 20, hours: 241, currentArp: 1000, bestArp: 1100, prestige: 2 }, { config, formula });
      const arenaTabs = config.arenaPeriod ? configs.filter(c => c.arenaPeriod === config.arenaPeriod)
        .map(c => ({ mode: c.arenaMode, knownMatchProfiles: 1 })) : null;
      const at = Date.now();
      publishLeaderboardScope(publication, config.scope,
        { formulaVersion: 2, params: { ...config, formula }, meta: { arenaTabs } },
        [row.member], row.orders, at - 100, at - 50);
    }
    return env;
  } finally {
    try {
      try { publication?.close(); }
      finally {
        try { progression?.close(); }
        finally { players?.close(); }
      }
    } finally {
      for (const [key, value] of Object.entries(prior)) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
    }
  }
}
