-- Canonical Seasonal change journal; parity-tested against the legacy publisher.
CREATE TABLE IF NOT EXISTS leaderboard_seasonal_profile_changes (
  change_id INTEGER PRIMARY KEY AUTOINCREMENT,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  revision INTEGER NOT NULL,
  changed_at INTEGER NOT NULL,
  UNIQUE(cycle_id, aid)
);
CREATE INDEX IF NOT EXISTS idx_leaderboard_seasonal_changes_cycle_change
  ON leaderboard_seasonal_profile_changes(cycle_id, change_id);
-- trigger:
CREATE TRIGGER IF NOT EXISTS leaderboard_seasonal_profile_insert
AFTER INSERT ON player_profiles WHEN NEW.mode = 'seasonal' BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (NEW.cycle_id, NEW.aid, 1, NEW.last_seen_at)
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;
-- trigger:
CREATE TRIGGER IF NOT EXISTS leaderboard_seasonal_profile_update
AFTER UPDATE ON player_profiles WHEN NEW.mode = 'seasonal' AND (
  OLD.nickname IS NOT NEW.nickname OR OLD.profile_updated_at IS NOT NEW.profile_updated_at OR
  OLD.last_access_at IS NOT NEW.last_access_at OR
  OLD.leaderboard_activity_at IS NOT NEW.leaderboard_activity_at OR
  OLD.lifetime_pvp_hours IS NOT NEW.lifetime_pvp_hours OR
  OLD.pmc_raids IS NOT NEW.pmc_raids OR OLD.pmc_deaths IS NOT NEW.pmc_deaths OR
  OLD.pmc_killed_pmc IS NOT NEW.pmc_killed_pmc OR
  OLD.pvp_stats_version IS NOT NEW.pvp_stats_version OR
  OLD.confirmed_banned IS NOT NEW.confirmed_banned
) BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (NEW.cycle_id, NEW.aid, 1, NEW.last_seen_at)
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;
-- trigger:
CREATE TRIGGER IF NOT EXISTS leaderboard_seasonal_profile_delete
AFTER DELETE ON player_profiles WHEN OLD.mode = 'seasonal' BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (OLD.cycle_id, OLD.aid, 1, CAST(unixepoch('subsec') * 1000 AS INTEGER))
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;
-- trigger:
CREATE TRIGGER IF NOT EXISTS leaderboard_seasonal_snapshot_prestige_update
AFTER UPDATE ON progression_snapshots
WHEN NEW.mode = 'seasonal' AND OLD.prestige IS NOT NEW.prestige BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (NEW.cycle_id, NEW.aid, 1, NEW.captured_at)
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;
