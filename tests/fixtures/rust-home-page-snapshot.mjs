import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { seedComparePageFixture } from "./rust-compare-page-snapshot.mjs";
import { seedLeaderboardPageFixture } from "./rust-leaderboard-page-snapshot.mjs";

export async function seedHomePageFixture(t) {
  const snapshot = await seedComparePageFixture(t);
  try {
    const { createShowcaseStore } = await import("../../lib/admin/showcase-db.ts");
    const dir = join(snapshot.directory, "published-ranks");
    mkdirSync(dir);
    const ranks = seedLeaderboardPageFixture(dir);
    const analytics = new DatabaseSync(snapshot.env.ADMIN_ANALYTICS_SQLITE_PATH);
    try {
      const fixture = createShowcaseStore(analytics);
      const group = fixture.createGroup("Example Home group", "regular");
      fixture.addItem(group.id, 2100, "Home fixture player");
      fixture.setActive(group.id);
    } finally { analytics.close(); }
    const players = new DatabaseSync(snapshot.env.SQLITE_PATH);
    try {
      players.exec("CREATE TABLE IF NOT EXISTS player_index_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)");
      players.prepare("INSERT OR REPLACE INTO player_index_meta(key,value) VALUES ('row_count','1425'),('synced_at',?)")
        .run(String(Date.now()));
    } finally { players.close(); }
    const { SQLITE_PATH: _players, PROGRESSION_SQLITE_PATH: _progress, ...rankConfig } = ranks;
    return {
      ...snapshot,
      env: {
        ...snapshot.env, ...rankConfig, HOME_COVERAGE_API_UPSTREAM: "web:3001",
        RUST_HOME_SSR_ENABLED: "true", RUST_COMPARE_SSR_ENABLED: "false",
      },
    };
  } catch (error) {
    await snapshot.close();
    throw error;
  }
}
