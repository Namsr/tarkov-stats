CREATE TABLE IF NOT EXISTS progression_intervals (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  from_snapshot_id INTEGER NOT NULL,
  to_snapshot_id INTEGER NOT NULL,
  ended_at INTEGER NOT NULL,
  local_date TEXT NOT NULL,
  elapsed_days REAL NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('valid', 'reset', 'schema_anomaly')),
  experience INTEGER NOT NULL,
  pmc_raids INTEGER NOT NULL,
  scav_raids INTEGER NOT NULL,
  pmc_survived INTEGER NOT NULL,
  pmc_deaths INTEGER NOT NULL,
  pmc_kills INTEGER NOT NULL,
  killed_pmc INTEGER NOT NULL,
  tempo_score REAL,
  form_score REAL,
  score_sample_n INTEGER,
  confidence REAL NOT NULL DEFAULT 0,
  score_version INTEGER NOT NULL DEFAULT 1,
  UNIQUE(mode, cycle_id, aid, from_snapshot_id, to_snapshot_id)
);
CREATE INDEX IF NOT EXISTS idx_progression_intervals_cycle_date
  ON progression_intervals(mode, cycle_id, local_date);
CREATE INDEX IF NOT EXISTS idx_progression_intervals_cycle_valid_end
  ON progression_intervals(mode, cycle_id, status, to_snapshot_id, aid, ended_at DESC, id DESC);
CREATE TABLE IF NOT EXISTS progression_materializations (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL DEFAULT 0,
  materialized_at INTEGER NOT NULL DEFAULT 0,
  score_version INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (mode, cycle_id)
);
