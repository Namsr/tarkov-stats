CREATE TABLE IF NOT EXISTS risk_population_revisions(scope TEXT PRIMARY KEY, revision INTEGER NOT NULL);
INSERT OR IGNORE INTO risk_population_revisions VALUES ('seasonal', 0);
CREATE TRIGGER IF NOT EXISTS risk_seasonal_player_profiles_insert
AFTER INSERT ON player_profiles
WHEN NEW.mode = 'seasonal'
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_player_profiles_update
AFTER UPDATE ON player_profiles
WHEN (OLD.mode = 'seasonal' OR NEW.mode = 'seasonal') AND (OLD.mode IS NOT NEW.mode OR OLD.cycle_id IS NOT NEW.cycle_id OR OLD.aid IS NOT NEW.aid OR OLD.lifetime_pvp_hours IS NOT NEW.lifetime_pvp_hours OR OLD.confirmed_banned IS NOT NEW.confirmed_banned)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_player_profiles_delete
AFTER DELETE ON player_profiles
WHEN OLD.mode = 'seasonal'
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_progression_snapshots_insert
AFTER INSERT ON progression_snapshots
WHEN NEW.mode = 'seasonal'
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_progression_snapshots_update
AFTER UPDATE ON progression_snapshots
WHEN (OLD.mode = 'seasonal' OR NEW.mode = 'seasonal') AND (OLD.id IS NOT NEW.id OR OLD.mode IS NOT NEW.mode OR OLD.cycle_id IS NOT NEW.cycle_id OR OLD.aid IS NOT NEW.aid OR OLD.profile_updated_at IS NOT NEW.profile_updated_at OR OLD.pmc_raids IS NOT NEW.pmc_raids OR OLD.achievements IS NOT NEW.achievements)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_progression_snapshots_delete
AFTER DELETE ON progression_snapshots
WHEN OLD.mode = 'seasonal'
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_season_cycles_insert
AFTER INSERT ON season_cycles

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_season_cycles_update
AFTER UPDATE ON season_cycles
WHEN (OLD.mode IS NOT NEW.mode OR OLD.cycle_id IS NOT NEW.cycle_id OR OLD.starts_at IS NOT NEW.starts_at)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_season_cycles_delete
AFTER DELETE ON season_cycles

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_excluded_players_insert
AFTER INSERT ON excluded_players

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_excluded_players_update
AFTER UPDATE ON excluded_players
WHEN (OLD.aid IS NOT NEW.aid)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
CREATE TRIGGER IF NOT EXISTS risk_seasonal_excluded_players_delete
AFTER DELETE ON excluded_players

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
END;
UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'seasonal';
