import assert from "node:assert/strict";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";

export const searchModes = ["regular", "pve", "arena", "seasonal"];
export const searchCycle = "benchmark-cycle";
export const matchingAid = 900_001;
export const searchSettings = {
  SEASONAL_ENABLED: "true",
  SEASONAL_CYCLE_ID: searchCycle,
  SEASONAL_STARTS_AT: "2020-01-01",
  SEASONAL_ENDS_AT: "",
  SEASONAL_COLLECTION_SOURCE: "operator",
  SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
  SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
  TRUSTED_IP_HEADER: "x-real-ip",
  OBSERVABILITY_SAMPLE_RATE: "0",
};

export async function createSearchFixture(directory, epochMs, rowsPerMode) {
  const paths = {
    SQLITE_PATH: join(directory, "players.db"),
    PROGRESSION_SQLITE_PATH: join(directory, "progression.db"),
    ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "analytics.db"),
  };
  Object.assign(process.env, paths, searchSettings);

  const { getPlayerIndexStore } = await import("../lib/db.ts");
  const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
  assert.ok(await getPlayerIndexStore("regular"), "fixture SQLite schema is required");

  const players = new DatabaseSync(paths.SQLITE_PATH);
  const progression = new DatabaseSync(paths.PROGRESSION_SQLITE_PATH);
  try {
    initializeSeasonalSchema(progression);
    const regular = players.prepare("INSERT INTO player_index(aid,nickname,nickname_lower,synced_at) VALUES(?,?,?,?)");
    const pve = players.prepare("INSERT INTO pve_player_index(mode,aid,nickname,nickname_lower,synced_at) VALUES('pve',?,?,?,?)");
    const arena = players.prepare("INSERT INTO arena_player_index(mode,aid,nickname,nickname_lower,synced_at) VALUES('arena',?,?,?,?)");
    const seasonal = progression.prepare("INSERT INTO seasonal_player_index(cycle_id,aid,nickname,nickname_lower,synced_at) VALUES(?,?,?,?,?)");
    const statements = [regular, pve, arena, seasonal];

    function insert(modeIndex, aid, name) {
      const row = [aid, name, name.toLowerCase(), epochMs];
      if (modeIndex === 3) row.unshift(searchCycle);
      statements[modeIndex].run(...row);
    }

    players.exec("BEGIN");
    progression.exec("BEGIN");
    for (const [modeIndex, mode] of searchModes.entries()) {
      for (let i = 1; i <= rowsPerMode; i++) {
        const aid = (modeIndex + 1) * 100_000 + i;
        const suffix = String(i).padStart(6, "0");
        const prefix = i % 4 === 0 ? "raid" : mode[0] + "user";
        insert(modeIndex, aid, prefix + suffix);
      }
      insert(modeIndex, matchingAid, "NeedleExact");
      if (modeIndex === 0) insert(modeIndex, matchingAid + 1, "NeedleAlias");
      else insert(modeIndex, matchingAid + 1, `Alt-${mode}`);
    }
    players.exec("COMMIT");
    progression.exec("COMMIT");
  } finally {
    progression.close();
    players.close();
  }
  return paths;
}
