CREATE TABLE IF NOT EXISTS player_index (
  aid INTEGER PRIMARY KEY,
  nickname TEXT NOT NULL,
  nickname_lower TEXT NOT NULL,
  synced_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_player_index_nickname_lower ON player_index(nickname_lower);
CREATE TABLE IF NOT EXISTS player_index_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- PvE keeps a separate nickname directory. The explicit mode key prevents a
-- future mode-aware reader from accidentally mixing it with the PvP index.
CREATE TABLE IF NOT EXISTS pve_player_index (
  mode TEXT NOT NULL CHECK (mode = 'pve'),
  aid INTEGER NOT NULL,
  nickname TEXT NOT NULL,
  nickname_lower TEXT NOT NULL,
  synced_at INTEGER NOT NULL,
  PRIMARY KEY (mode, aid)
);
CREATE INDEX IF NOT EXISTS idx_pve_player_index_nickname_lower
  ON pve_player_index(mode, nickname_lower, aid);
CREATE TABLE IF NOT EXISTS pve_player_index_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- Arena keeps the same isolated nickname-directory contract as PvE.
CREATE TABLE IF NOT EXISTS arena_player_index (
  mode TEXT NOT NULL CHECK (mode = 'arena'),
  aid INTEGER NOT NULL,
  nickname TEXT NOT NULL,
  nickname_lower TEXT NOT NULL,
  synced_at INTEGER NOT NULL,
  PRIMARY KEY (mode, aid)
);
CREATE INDEX IF NOT EXISTS idx_arena_player_index_nickname_lower
  ON arena_player_index(mode, nickname_lower, aid);
CREATE TABLE IF NOT EXISTS arena_player_index_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS arena_mode_stats (
  aid INTEGER NOT NULL,
  arena_mode TEXT NOT NULL CHECK (arena_mode IN ('overall', 'teamFight', 'lastHero', 'checkpoint', 'blastGang', 'shootOutDuo')),
  hours REAL,
  games_count INTEGER,
  arena_wins INTEGER,
  arena_losses INTEGER,
  kills INTEGER,
  deaths INTEGER,
  assists INTEGER,
  headshots INTEGER,
  damage_dealt REAL,
  round_mvp_count INTEGER,
  match_mvp_count INTEGER,
  current_kill_streak INTEGER,
  max_kill_streak INTEGER,
  current_win_streak INTEGER,
  max_win_streak INTEGER,
  current_loss_streak INTEGER,
  max_loss_streak INTEGER,
  kd_ratio REAL,
  win_rate REAL,
  headshot_rate REAL,
  kills_per_match REAL,
  damage_per_match REAL,
  best_arp REAL,
  upstream_version INTEGER NOT NULL,
  parser_version INTEGER NOT NULL,
  raw_json TEXT NOT NULL,
  fetched_at INTEGER NOT NULL,
  PRIMARY KEY (aid, arena_mode)
);
CREATE INDEX IF NOT EXISTS idx_arena_mode_stats_mode_hours
  ON arena_mode_stats(arena_mode, hours, games_count);
-- Peer scans must not fetch the large raw_json table rows for each player.
-- Includes aid for self/tombstone exclusions and all five comparison metrics.
CREATE INDEX IF NOT EXISTS idx_arena_mode_stats_comparison
  ON arena_mode_stats(arena_mode, parser_version, games_count, hours, aid,
    kd_ratio, win_rate, headshot_rate, kills_per_match, damage_per_match);
CREATE INDEX IF NOT EXISTS idx_arena_mode_stats_aid_version
  ON arena_mode_stats(aid, upstream_version);

CREATE TABLE IF NOT EXISTS arena_mode_stats_history (
  aid INTEGER NOT NULL,
  arena_mode TEXT NOT NULL CHECK (arena_mode IN ('overall', 'teamFight', 'lastHero', 'checkpoint', 'blastGang', 'shootOutDuo')),
  hours REAL,
  games_count INTEGER,
  arena_wins INTEGER,
  arena_losses INTEGER,
  kills INTEGER,
  deaths INTEGER,
  assists INTEGER,
  headshots INTEGER,
  damage_dealt REAL,
  round_mvp_count INTEGER,
  match_mvp_count INTEGER,
  current_kill_streak INTEGER,
  max_kill_streak INTEGER,
  current_win_streak INTEGER,
  max_win_streak INTEGER,
  current_loss_streak INTEGER,
  max_loss_streak INTEGER,
  kd_ratio REAL,
  win_rate REAL,
  headshot_rate REAL,
  kills_per_match REAL,
  damage_per_match REAL,
  best_arp REAL,
  upstream_version INTEGER NOT NULL,
  parser_version INTEGER NOT NULL,
  raw_json TEXT NOT NULL,
  fetched_at INTEGER NOT NULL,
  PRIMARY KEY (aid, arena_mode, upstream_version, parser_version)
);
CREATE INDEX IF NOT EXISTS idx_arena_mode_stats_history_aid_version
  ON arena_mode_stats_history(aid, upstream_version);
CREATE INDEX IF NOT EXISTS idx_arena_mode_stats_history_mode_version
  ON arena_mode_stats_history(arena_mode, upstream_version);

CREATE TABLE IF NOT EXISTS arena_risk_evaluations (
  aid INTEGER PRIMARY KEY,
  upstream_version INTEGER NOT NULL,
  parser_version INTEGER NOT NULL,
  evaluated_at INTEGER NOT NULL,
  risk_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_arena_mode_stats_best_arp
    ON arena_mode_stats(arena_mode, best_arp DESC);
