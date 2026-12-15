import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { createSqliteHelperStore } from "../../lib/seasonal/helper-storage.ts";

// The same empty-but-initialized database layout as the operator's schema.
export function seedCommunityFixture(directory) {
  let players, progress;
  try {
    players = new DatabaseSync(join(directory, "players.db"));
    progress = new DatabaseSync(join(directory, "progress.db"));
    players.exec("CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT);" +
      "CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL);" +
      "CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);");
    createSqliteHelperStore(progress);
    progress.prepare("INSERT INTO season_cycles VALUES('seasonal','fixture',?,NULL,1,'direct_profile')")
      .run(Date.parse("2026-07-01"));
  } finally {
    try { progress?.close(); } finally { players?.close(); }
  }
}
