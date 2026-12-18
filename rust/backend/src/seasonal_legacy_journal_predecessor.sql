
DROP TRIGGER leaderboard_seasonal_profile_update;
CREATE TRIGGER leaderboard_seasonal_profile_update
AFTER UPDATE ON player_profiles WHEN NEW.mode = 'seasonal' AND (
  OLD.nickname IS NOT NEW.nickname OR OLD.profile_updated_at IS NOT NEW.profile_updated_at OR
  OLD.last_access_at IS NOT NEW.last_access_at
) BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (NEW.cycle_id, NEW.aid, 1, NEW.last_seen_at)
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;
