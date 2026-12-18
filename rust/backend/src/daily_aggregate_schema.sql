CREATE TABLE IF NOT EXISTS daily_aggregates (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  local_date TEXT NOT NULL,
  kind TEXT NOT NULL,
  dimension TEXT NOT NULL,
  bucket_min REAL NOT NULL,
  bucket_max REAL,
  mean REAL NOT NULL,
  p25 REAL,
  p75 REAL,
  n INTEGER NOT NULL,
  confidence REAL NOT NULL,
  freshness_at INTEGER NOT NULL,
  score_version INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id, local_date, kind, dimension, bucket_min)
);
