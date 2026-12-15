CREATE TABLE IF NOT EXISTS leaderboard_current (
  scope TEXT PRIMARY KEY, generation INTEGER NOT NULL, generated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS leaderboard_generations (
  scope TEXT NOT NULL, generation INTEGER NOT NULL, generated_at INTEGER NOT NULL,
  formula_version INTEGER NOT NULL, params_json TEXT NOT NULL, ranked_count INTEGER NOT NULL,
  group_count INTEGER NOT NULL, meta_json TEXT NOT NULL,
  PRIMARY KEY (scope, generation)
);
CREATE TABLE IF NOT EXISTS leaderboard_members (
  scope TEXT NOT NULL, generation INTEGER NOT NULL, aid INTEGER NOT NULL, nickname TEXT NOT NULL,
  source_updated_at INTEGER NOT NULL, source_revision INTEGER NOT NULL DEFAULT 0,
  parser_version INTEGER NOT NULL, metric_version INTEGER NOT NULL,
  source_fingerprint TEXT NOT NULL, status TEXT NOT NULL, score REAL, primary_rank INTEGER,
  stats_json TEXT NOT NULL, PRIMARY KEY (scope, generation, aid)
);
CREATE INDEX IF NOT EXISTS idx_leaderboard_members_status
  ON leaderboard_members(scope, generation, status, aid);
CREATE TABLE IF NOT EXISTS leaderboard_order (
  scope TEXT NOT NULL, generation INTEGER NOT NULL, sort TEXT NOT NULL, aid INTEGER NOT NULL,
  ordinal INTEGER, k1 REAL NOT NULL, k2 REAL NOT NULL, k3 REAL NOT NULL,
  k4 REAL NOT NULL, k5 REAL NOT NULL, stable_key INTEGER NOT NULL,
  PRIMARY KEY (scope, generation, sort, aid)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_leaderboard_order_ordinal
  ON leaderboard_order(scope, generation, sort, ordinal);
CREATE INDEX IF NOT EXISTS idx_leaderboard_order_comparator
  ON leaderboard_order(scope, generation, sort, k1 DESC, k2 DESC, k3 DESC, k4 DESC, k5 DESC, stable_key DESC);
CREATE TABLE IF NOT EXISTS leaderboard_state (
  scope TEXT PRIMARY KEY, last_started_at INTEGER, last_completed_at INTEGER,
  last_duration_ms INTEGER, last_error TEXT
);
CREATE TABLE IF NOT EXISTS leaderboard_source_cursor (
  mode TEXT PRIMARY KEY, change_id INTEGER NOT NULL
);
