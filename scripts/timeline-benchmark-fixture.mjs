import assert from "node:assert/strict";
import { encodeStorageJson } from "../lib/storage-json.ts";
import { initializeSeasonalSchema } from "../lib/seasonal/storage.ts";
import { materializeSqlitePopulationSnapshot } from "../lib/seasonal/progression-db.ts";

export function seedTimelineFixture(db) {
  initializeSeasonalSchema(db);
  const profile = db.prepare(`INSERT INTO player_profiles
    (mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,lifetime_pvp_hours,experience,
     pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at)
    VALUES (?,?,?, ?,?,?,100, ?,30,3,15,15,60,15,1,?)`);
  const snapshot = db.prepare(`INSERT INTO progression_snapshots
    (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,nickname,
     experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,longest_win_streak,prestige)
    VALUES (?,?,?,?,?,?,?, ?,?,?,?,?,?,?,?,2,0)`);
  const interval = db.prepare(`INSERT INTO progression_intervals
    (mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,
     experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,confidence)
    VALUES (?,?,?,?,?,?,?,1,'valid',?,10,1,5,5,20,5,1)`);
  const updateStats = db.prepare("UPDATE progression_snapshots SET stats_json=?, level=? WHERE id=?");
  const updateSeries = db.prepare("UPDATE progression_snapshots SET series_id=2 WHERE id=?");
  const compressedStats = (pmcKilledPmc) => {
    const raw = encodeStorageJson(JSON.stringify({ pmcKilledPmc, pvpStatsKnown: true, padding: "a".repeat(2000) }));
    const envelope = JSON.parse(raw);
    assert.equal(envelope.__tarkovstats_storage?.codec, "gzip-base64");
    return envelope;
  };
  const DAY = 86_400_000;
  for (const [mode, cycleId] of [["regular", "persistent"], ["pve", "persistent"], ["seasonal", "s1"]]) {
    db.exec("BEGIN");
    for (let aid = 1; aid <= 102; aid++) {
      profile.run(mode, cycleId, aid, `p${aid}`, 3 * DAY, 3 * DAY, 3 * (1000 + aid), 3 * DAY);
      let previous;
      for (let version = 1; version <= 3; version++) {
        const date = `2026-08-1${version}`;
        const id = Number(snapshot.run(mode, cycleId, aid, version * DAY, version * DAY, version * DAY,
          date, `p${aid}`, version * (1000 + aid), version * 10, version, version * 5, version * 5,
          version * 20, version * 5).lastInsertRowid);
        if (aid === 1) {
          const exact = [2, 23, 45][version - 1];
          const stats = version === 1 ? { pmcKilledPmc: exact, pvpStatsKnown: true } : compressedStats(exact);
          updateStats.run(JSON.stringify(stats), version === 3 ? 42 : 12 + version, id);
        }
        if (aid === 2 && version === 3) {
          const bad = compressedStats(200);
          bad.__tarkovstats_storage.sha256 = "0".repeat(64);
          updateStats.run(JSON.stringify(bad), 30, id);
          updateSeries.run(id);
        }
        if (previous != null) interval.run(mode, cycleId, aid, previous, id, version * DAY, date, 1000 + aid);
        previous = id;
      }
    }
    db.exec("UPDATE player_profiles SET confirmed_banned=1 WHERE aid=1");
    db.exec("COMMIT");
    materializeSqlitePopulationSnapshot(db, mode, cycleId, 100);
  }
  db.exec("INSERT INTO season_cycles VALUES ('seasonal', 's1', 1, NULL, 1, 'direct_profile') ON CONFLICT(mode, cycle_id) DO UPDATE SET starts_at=1");
}
