ALTER TABLE season_cycles RENAME TO season_cycles_legacy;
CREATE TABLE season_cycles (
  mode TEXT NOT NULL CHECK (mode = 'seasonal'),
  cycle_id TEXT NOT NULL,
  starts_at INTEGER NOT NULL,
  ends_at INTEGER,
  enabled INTEGER NOT NULL DEFAULT 0,
  upstream_contract TEXT CHECK (upstream_contract IN ('game_mode', 'profile_section', 'direct_profile')),
  PRIMARY KEY (mode, cycle_id)
);
INSERT INTO season_cycles (mode, cycle_id, starts_at, ends_at, enabled, upstream_contract)
  SELECT mode, cycle_id, starts_at, ends_at, enabled, upstream_contract FROM season_cycles_legacy;
DROP TABLE season_cycles_legacy;
DROP INDEX IF EXISTS idx_progression_snapshots_identity_time;
      DROP INDEX IF EXISTS idx_progression_snapshots_cycle_date;
      DROP INDEX IF EXISTS idx_progression_snapshots_cycle_raids_latest;
      ALTER TABLE progression_snapshots RENAME TO progression_snapshots_legacy;
      CREATE TABLE progression_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        mode TEXT NOT NULL DEFAULT 'regular',
        cycle_id TEXT NOT NULL DEFAULT 'persistent',
        aid INTEGER NOT NULL,
        profile_updated_at INTEGER NOT NULL,
        upstream_updated_at INTEGER NOT NULL,
        captured_at INTEGER NOT NULL,
        local_date TEXT NOT NULL,
        series_id INTEGER NOT NULL DEFAULT 1,
        nickname TEXT,
        side TEXT,
        prestige INTEGER,
        level INTEGER,
        experience INTEGER NOT NULL DEFAULT 0,
        hours REAL,
        total_raids INTEGER,
        pmc_raids INTEGER NOT NULL DEFAULT 0,
        scav_raids INTEGER NOT NULL DEFAULT 0,
        survived INTEGER,
        pmc_survived INTEGER NOT NULL DEFAULT 0,
        deaths INTEGER,
        pmc_deaths INTEGER NOT NULL DEFAULT 0,
        pmc_kills INTEGER NOT NULL DEFAULT 0,
        total_kills INTEGER,
        killed_pmc INTEGER NOT NULL DEFAULT 0,
        run_through INTEGER,
        longest_win_streak INTEGER,
        achv_count INTEGER,
        achievements TEXT,
        common_skills TEXT,
        weapon_mastery TEXT,
        stats_json TEXT NOT NULL DEFAULT '{}',
        UNIQUE(mode, cycle_id, aid, profile_updated_at)
      );
      INSERT INTO progression_snapshots (id, mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, series_id, nickname, side, prestige, level, experience, hours, total_raids, pmc_raids, scav_raids, survived, pmc_survived, deaths, pmc_deaths, pmc_kills, total_kills, killed_pmc, run_through, longest_win_streak, achv_count, achievements, common_skills, weapon_mastery, stats_json)
        SELECT id, mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, series_id, nickname, side, prestige, level, experience, hours, total_raids, pmc_raids, scav_raids, survived, pmc_survived, deaths, pmc_deaths, pmc_kills, total_kills, killed_pmc, run_through, longest_win_streak, achv_count, achievements, NULL,
          NULL, stats_json
        FROM progression_snapshots_legacy;
      DROP TABLE progression_snapshots_legacy;
      
CREATE TRIGGER IF NOT EXISTS progression_snapshot_revision_insert
AFTER INSERT ON progression_snapshots BEGIN
  INSERT INTO progression_personal_revisions (mode, cycle_id, aid, revision)
  VALUES (NEW.mode, NEW.cycle_id, NEW.aid, 1)
  ON CONFLICT(mode, cycle_id, aid) DO UPDATE SET revision = revision + 1;
END;
CREATE TRIGGER IF NOT EXISTS progression_snapshot_revision_update
AFTER UPDATE ON progression_snapshots
WHEN OLD.profile_updated_at IS NOT NEW.profile_updated_at OR OLD.series_id IS NOT NEW.series_id
  OR OLD.level IS NOT NEW.level OR OLD.experience IS NOT NEW.experience OR OLD.hours IS NOT NEW.hours
  OR OLD.pmc_raids IS NOT NEW.pmc_raids OR OLD.pmc_survived IS NOT NEW.pmc_survived
  OR OLD.pmc_deaths IS NOT NEW.pmc_deaths OR OLD.pmc_kills IS NOT NEW.pmc_kills
  OR OLD.killed_pmc IS NOT NEW.killed_pmc OR OLD.achievements IS NOT NEW.achievements
  OR OLD.stats_json IS NOT NEW.stats_json
BEGIN
  INSERT INTO progression_personal_revisions (mode, cycle_id, aid, revision)
  VALUES (NEW.mode, NEW.cycle_id, NEW.aid, 1)
  ON CONFLICT(mode, cycle_id, aid) DO UPDATE SET revision = revision + 1;
END;

      CREATE INDEX idx_progression_snapshots_identity_time
        ON progression_snapshots(mode, cycle_id, aid, profile_updated_at);
      CREATE INDEX idx_progression_snapshots_cycle_date
        ON progression_snapshots(mode, cycle_id, local_date);
      CREATE INDEX idx_progression_snapshots_cycle_raids_latest
        ON progression_snapshots(mode, cycle_id, pmc_raids, aid, profile_updated_at DESC, id DESC);
      UPDATE progression_snapshots SET
        prestige = NULLIF(prestige, 0), level = NULLIF(level, 0), hours = NULLIF(hours, 0),
        total_raids = NULLIF(total_raids, 0), survived = NULLIF(survived, 0), deaths = NULLIF(deaths, 0),
        total_kills = NULLIF(total_kills, 0), run_through = NULLIF(run_through, 0),
        longest_win_streak = NULLIF(longest_win_streak, 0), achv_count = NULLIF(achv_count, 0),
        achievements = CASE WHEN achievements IS NULL OR achievements = '' THEN NULL ELSE achievements END
        WHERE mode = 'seasonal';
