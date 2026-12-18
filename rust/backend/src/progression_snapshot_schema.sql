CREATE TABLE IF NOT EXISTS progression_snapshots (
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
CREATE INDEX IF NOT EXISTS idx_progression_snapshots_identity_time
  ON progression_snapshots(mode, cycle_id, aid, profile_updated_at);
CREATE INDEX IF NOT EXISTS idx_progression_snapshots_cycle_date
  ON progression_snapshots(mode, cycle_id, local_date);
CREATE INDEX IF NOT EXISTS idx_progression_snapshots_cycle_raids_latest
  ON progression_snapshots(mode, cycle_id, pmc_raids, aid, profile_updated_at DESC, id DESC);
