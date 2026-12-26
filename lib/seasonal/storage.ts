/* eslint-disable @typescript-eslint/ban-ts-comment */
import { retrySqliteStore } from "../sqlite-busy-retry.ts";
import { seasonalPerkIds } from "./perk-ids.ts";
import type {
  CaptureSnapshotResult,
  PlayerProfileRecord,
  ProfileIdentity,
  ProgressionIntervalRecord,
  ProgressionSnapshotRecord,
  ScanTaskKind,
  ScanTaskPriority,
  ScanTaskRecord,
  SeasonalCounters,
  SeasonalAchievementUnlock,
  SeasonalCommonSkill,
  SeasonalProfile,
  SeasonalStore,
  SeasonCycle,
} from "@/types/seasonal";
import type { WeaponMasteryProgress } from "@/types/tarkov";
// @ts-ignore Node's strip-types test runner requires the explicit extension.
import { reissueEditedTriggers, sqliteTrigger } from "../sqlite-trigger-ddl.ts";
import { seasonalPrestige } from "./prestige.ts";
import { initializeRiskPopulationRevision } from "../risk-population-revision.ts";
import { decodeStorageJson } from "../storage-json.ts";

// This module intentionally uses the small synchronous node:sqlite surface that
// the existing progression store already relies on. Keeping schema ownership in
// one place lets legacy rows be upgraded before either store reads them.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
type SqliteDatabase = any;

const COUNTER_COLUMNS = [
  "experience",
  "pmc_raids",
  "scav_raids",
  "pmc_survived",
  "pmc_deaths",
  "pmc_kills",
  "killed_pmc",
] as const;

const PROFILE_PORTRAIT_COLUMNS = [
  "total_raids",
  "survived",
  "deaths",
  "total_kills",
  "longest_win_streak",
  "level",
] as const;

// SQLite rewrites a trigger's `ON <table>` clause when that table is renamed,
// and DROP TABLE drops the triggers attached to it. The nullable-portrait
// rebuild in ensureNullablePortraitColumns renames and drops
// progression_snapshots, so it has to re-issue these two definitions or
// progression_personal_revisions stops being written and every personal
// progression cache key freezes.
const PROGRESSION_SNAPSHOT_REVISION_TRIGGERS = `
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
`;

const PROGRESSION_NORMALIZATION_SCHEMA = `
CREATE TABLE IF NOT EXISTS progression_normalizations (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  revision INTEGER NOT NULL,
  version INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id, aid)
);`;

export const SEASONAL_SCHEMA = `
CREATE TABLE IF NOT EXISTS excluded_players (
  aid INTEGER PRIMARY KEY,
  reason TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS season_cycles (
  mode TEXT NOT NULL CHECK (mode = 'seasonal'),
  cycle_id TEXT NOT NULL,
  starts_at INTEGER NOT NULL,
  ends_at INTEGER,
  enabled INTEGER NOT NULL DEFAULT 0,
  upstream_contract TEXT CHECK (upstream_contract IN ('game_mode', 'profile_section', 'direct_profile')),
  PRIMARY KEY (mode, cycle_id)
);
CREATE TABLE IF NOT EXISTS seasonal_player_index (
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  nickname TEXT NOT NULL,
  nickname_lower TEXT NOT NULL,
  synced_at INTEGER NOT NULL,
  PRIMARY KEY (cycle_id, aid)
);
CREATE INDEX IF NOT EXISTS idx_seasonal_player_index_name
  ON seasonal_player_index(cycle_id, nickname_lower, aid);
CREATE TABLE IF NOT EXISTS player_profiles (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  nickname TEXT NOT NULL,
  profile_updated_at INTEGER NOT NULL,
  last_access_at INTEGER NOT NULL,
  lifetime_pvp_hours REAL,
  experience INTEGER NOT NULL,
  pmc_raids INTEGER NOT NULL,
  scav_raids INTEGER NOT NULL,
  pmc_survived INTEGER NOT NULL,
  pmc_deaths INTEGER NOT NULL,
  pmc_kills INTEGER NOT NULL,
  killed_pmc INTEGER NOT NULL,
  pmc_killed_pmc INTEGER,
  pvp_stats_version INTEGER NOT NULL DEFAULT 0,
  pvp_stats_parser_version INTEGER NOT NULL DEFAULT 0,
  leaderboard_activity_at INTEGER,
  total_raids INTEGER,
  survived INTEGER,
  deaths INTEGER,
  total_kills INTEGER,
  longest_win_streak INTEGER,
  level INTEGER,
  first_seen_at INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  linked_pvp_achievements TEXT NOT NULL DEFAULT '[]',
  linked_pvp_achievement_count INTEGER,
  linked_pvp_profile_updated_at INTEGER,
  snapshot_count INTEGER NOT NULL DEFAULT 0,
  progression_eligible INTEGER NOT NULL DEFAULT 0,
  confirmed_banned INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (mode, cycle_id, aid)
);
CREATE INDEX IF NOT EXISTS idx_player_profiles_cycle_access
  ON player_profiles(mode, cycle_id, last_access_at);
CREATE INDEX IF NOT EXISTS idx_player_profiles_progression_hours
  ON player_profiles(mode, cycle_id, confirmed_banned, lifetime_pvp_hours, aid);
CREATE INDEX IF NOT EXISTS idx_player_profiles_average_freshness
  ON player_profiles(mode, cycle_id, confirmed_banned, profile_updated_at);
CREATE INDEX IF NOT EXISTS idx_player_profiles_comparison
  ON player_profiles(mode, cycle_id, confirmed_banned, lifetime_pvp_hours, pmc_raids, aid);
CREATE TABLE IF NOT EXISTS upstream_ban_confirmations (
  aid INTEGER NOT NULL,
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  source TEXT NOT NULL,
  confirmed_at INTEGER NOT NULL,
  PRIMARY KEY (aid, mode, cycle_id, source)
);
CREATE INDEX IF NOT EXISTS idx_upstream_ban_confirmations_aid
  ON upstream_ban_confirmations(aid);
INSERT OR IGNORE INTO upstream_ban_confirmations
  (aid, mode, cycle_id, source, confirmed_at)
SELECT p.aid, p.mode, p.cycle_id, 'legacy_unknown',
  MAX(p.profile_updated_at, p.last_seen_at)
FROM player_profiles p
WHERE p.confirmed_banned = 1
  AND NOT EXISTS (
    SELECT 1 FROM excluded_players e
    WHERE e.aid = p.aid AND e.reason = 'admin_manual'
  );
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
CREATE TABLE IF NOT EXISTS progression_materializations (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL DEFAULT 0,
  materialized_at INTEGER NOT NULL DEFAULT 0,
  score_version INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (mode, cycle_id)
);
CREATE TABLE IF NOT EXISTS progression_population_generations (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  generated_at INTEGER NOT NULL,
  payload TEXT NOT NULL,
  PRIMARY KEY (mode, cycle_id, generation)
);
${PROGRESSION_NORMALIZATION_SCHEMA}
CREATE TABLE IF NOT EXISTS progression_population_current (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  generated_at INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id)
);
CREATE TABLE IF NOT EXISTS progression_population_chunks (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  chunk_index INTEGER NOT NULL,
  payload TEXT NOT NULL,
  PRIMARY KEY (mode, cycle_id, generation, chunk_index)
);
CREATE TABLE IF NOT EXISTS progression_personal_revisions (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (mode, cycle_id, aid)
);
${PROGRESSION_SNAPSHOT_REVISION_TRIGGERS}
CREATE TRIGGER IF NOT EXISTS progression_profile_revision_update
AFTER UPDATE ON player_profiles
WHEN OLD.profile_updated_at IS NOT NEW.profile_updated_at
  OR OLD.lifetime_pvp_hours IS NOT NEW.lifetime_pvp_hours
  OR OLD.experience IS NOT NEW.experience OR OLD.pmc_raids IS NOT NEW.pmc_raids
  OR OLD.scav_raids IS NOT NEW.scav_raids OR OLD.pmc_survived IS NOT NEW.pmc_survived
  OR OLD.pmc_deaths IS NOT NEW.pmc_deaths OR OLD.pmc_kills IS NOT NEW.pmc_kills
  OR OLD.killed_pmc IS NOT NEW.killed_pmc OR OLD.confirmed_banned IS NOT NEW.confirmed_banned
BEGIN
  INSERT INTO progression_personal_revisions (mode, cycle_id, aid, revision)
  VALUES (NEW.mode, NEW.cycle_id, NEW.aid, 1)
  ON CONFLICT(mode, cycle_id, aid) DO UPDATE SET revision = revision + 1;
END;
CREATE TABLE IF NOT EXISTS scan_cohorts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  name TEXT NOT NULL,
  target_size INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(mode, cycle_id, name)
);
CREATE TABLE IF NOT EXISTS scan_candidates (
  mode TEXT NOT NULL CHECK (mode = 'seasonal'),
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  nickname TEXT,
  lifetime_pvp_hours REAL,
  lifetime_source TEXT,
  discovered_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id, aid)
);
CREATE TABLE IF NOT EXISTS scan_discovery_state (
  mode TEXT NOT NULL CHECK (mode = 'seasonal'),
  cycle_id TEXT NOT NULL,
  cursor_key INTEGER NOT NULL DEFAULT -1,
  cursor_aid INTEGER NOT NULL DEFAULT 0,
  exhausted INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id)
);
CREATE TABLE IF NOT EXISTS scan_daily_requeues (
  mode TEXT NOT NULL CHECK (mode = 'seasonal'),
  cycle_id TEXT NOT NULL,
  local_date TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id, local_date)
);
CREATE TABLE IF NOT EXISTS scan_members (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  cohort_id INTEGER,
  lifetime_band INTEGER,
  joined_at INTEGER NOT NULL,
  active INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (mode, cycle_id, aid)
);
CREATE TABLE IF NOT EXISTS scan_tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  aid INTEGER NOT NULL,
  kind TEXT NOT NULL,
  priority INTEGER NOT NULL,
  state TEXT NOT NULL,
  previous_profile_updated_at INTEGER,
  lease_owner TEXT,
  leased_until INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0,
  available_at INTEGER NOT NULL,
  consecutive_errors INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE(mode, cycle_id, aid, kind)
);
CREATE INDEX IF NOT EXISTS idx_scan_tasks_claim
  ON scan_tasks(state, priority, available_at, leased_until);
CREATE TABLE IF NOT EXISTS scan_runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  owner TEXT NOT NULL,
  state TEXT NOT NULL,
  consecutive_errors INTEGER NOT NULL DEFAULT 0,
  started_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  finished_at INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_scan_runs_active_owner
  ON scan_runs(mode, cycle_id, owner) WHERE state = 'running';
CREATE TABLE IF NOT EXISTS helper_sessions (
  helper_id TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  polling_until INTEGER NOT NULL
);
`;

// `CREATE TRIGGER IF NOT EXISTS` keeps an existing body even when its definition has
// moved on, so an edit to any of these four would silently no-op on every database
// deployed before it. The names are carried alongside the DDL so the reinstall never
// has to parse them back out of it.
const SEASONAL_JOURNAL_TRIGGERS = [
  sqliteTrigger("leaderboard_seasonal_profile_insert", `AFTER INSERT ON player_profiles WHEN NEW.mode = 'seasonal' BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (NEW.cycle_id, NEW.aid, 1, NEW.last_seen_at)
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;`),
  sqliteTrigger("leaderboard_seasonal_profile_update", `AFTER UPDATE ON player_profiles WHEN NEW.mode = 'seasonal' AND (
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
END;`),
  sqliteTrigger("leaderboard_seasonal_profile_delete", `AFTER DELETE ON player_profiles WHEN OLD.mode = 'seasonal' BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (OLD.cycle_id, OLD.aid, 1, CAST(unixepoch('subsec') * 1000 AS INTEGER))
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;`),
  // prestige lives on progression_snapshots, not player_profiles, so the portrait
  // backfill that replays an existing progression point never touches a column the
  // player_profiles triggers watch. The journal cursor lives in the table, so the
  // write is a plain revision bump. `IS NOT` rather than `!=` because prestige is
  // nullable and a NULL <-> value move is a real change.
  sqliteTrigger("leaderboard_seasonal_snapshot_prestige_update", `AFTER UPDATE ON progression_snapshots
WHEN NEW.mode = 'seasonal' AND OLD.prestige IS NOT NEW.prestige BEGIN
  INSERT INTO leaderboard_seasonal_profile_changes(cycle_id, aid, revision, changed_at)
  VALUES (NEW.cycle_id, NEW.aid, 1, NEW.captured_at)
  ON CONFLICT(cycle_id, aid) DO UPDATE SET
    change_id = excluded.change_id,
    revision = leaderboard_seasonal_profile_changes.revision + 1,
    changed_at = excluded.changed_at;
END;`),
];

const SEASONAL_LEADERBOARD_CHANGE_SCHEMA = `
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
${SEASONAL_JOURNAL_TRIGGERS.map((trigger) => trigger.ddl).join("\n")}
`;

function columns(db: SqliteDatabase, table: string): Set<string> {
  return new Set((db.prepare(`PRAGMA table_info(${table})`).all() as { name: string }[]).map((r) => r.name));
}

const CURRENT_SCHEMA_OBJECTS = [
  "excluded_players", "season_cycles", "seasonal_player_index", "idx_seasonal_player_index_name", "player_profiles", "idx_player_profiles_cycle_access",
  "idx_player_profiles_progression_hours", "idx_player_profiles_average_freshness",
  "idx_player_profiles_comparison",
  "upstream_ban_confirmations", "idx_upstream_ban_confirmations_aid", "progression_snapshots",
  "idx_progression_snapshots_identity_time", "idx_progression_snapshots_cycle_date",
  "idx_progression_snapshots_cycle_raids_latest", "progression_intervals",
  "idx_progression_intervals_cycle_date", "idx_progression_intervals_cycle_valid_end",
  "daily_aggregates", "progression_materializations", "progression_population_generations",
  "progression_population_current", "progression_population_chunks", "progression_personal_revisions",
  "progression_snapshot_revision_insert", "progression_snapshot_revision_update",
  "progression_profile_revision_update", "scan_cohorts", "scan_candidates", "scan_discovery_state",
  "leaderboard_seasonal_profile_changes", "idx_leaderboard_seasonal_changes_cycle_change",
  "leaderboard_seasonal_profile_insert", "leaderboard_seasonal_profile_update",
  "leaderboard_seasonal_profile_delete", "leaderboard_seasonal_snapshot_prestige_update",
  "scan_daily_requeues", "scan_members", "scan_tasks", "idx_scan_tasks_claim", "scan_runs",
  "idx_scan_runs_active_owner", "helper_sessions",
] as const;

function currentSeasonalSchema(db: SqliteDatabase): boolean {
  const objects = new Set((db.prepare("SELECT name FROM sqlite_master").all() as { name: string }[])
    .map((row) => row.name));
  if (!CURRENT_SCHEMA_OBJECTS.every((name) => objects.has(name))) return false;

  const snapshots = db.prepare("PRAGMA table_info(progression_snapshots)").all() as { name: string; notnull: number }[];
  const snapshotColumns = new Map(snapshots.map((column) => [column.name, Number(column.notnull)]));
  const nullablePortrait = [
  "prestige", "level", "hours", "total_raids", "survived", "deaths", "total_kills",
    "run_through", "longest_win_streak", "achv_count", "achievements", "common_skills", "weapon_mastery",
  ];
  if (!snapshotColumns.has("mode") || nullablePortrait.some((name) => snapshotColumns.get(name) !== 0)) return false;

  const profileColumns = columns(db, "player_profiles");
  if (!["progression_eligible", "linked_pvp_achievements", "linked_pvp_profile_updated_at",
    "linked_pvp_achievement_count", "pmc_killed_pmc", "pvp_stats_version", "pvp_stats_parser_version",
    "leaderboard_activity_at",
    ...PROFILE_PORTRAIT_COLUMNS].every((name) => profileColumns.has(name))) return false;
  if (!columns(db, "progression_intervals").has("score_sample_n")) return false;

  const cycle = db.prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'season_cycles'")
    .get() as { sql?: string } | undefined;
  return Boolean(cycle?.sql?.includes("direct_profile"));
}

/** Upgrade the original aid-only snapshot table without losing its history. */
export function initializeSeasonalLeaderboardChangeJournal(db: SqliteDatabase): { created: boolean } {
  const existed = Boolean(db.prepare(`SELECT 1 FROM sqlite_master
    WHERE type = 'table' AND name = 'leaderboard_seasonal_profile_changes'`).get());
  // The body-edit hazard: the DDL below cannot update an existing trigger in place,
  // so an edited body needs an explicit drop first.
  reissueEditedTriggers(db, SEASONAL_JOURNAL_TRIGGERS);
  db.exec(SEASONAL_LEADERBOARD_CHANGE_SCHEMA);
  return { created: !existed };
}

// Optional covering index for the Rust cohort reader. The collector builds it
// outside the request path. Keep the smaller comparison index for other modes
// and window probes, and allow existing databases to serve reads without DDL.
export function ensureSeasonalCohortIndex(db: SqliteDatabase): void {
  db.exec(`CREATE INDEX IF NOT EXISTS idx_player_profiles_seasonal_metrics
  ON player_profiles(mode, cycle_id, confirmed_banned, lifetime_pvp_hours, pmc_raids, aid,
    profile_updated_at, deaths, total_kills, pmc_deaths, killed_pmc, total_raids,
    pvp_stats_version, pmc_killed_pmc, pmc_survived, longest_win_streak, level)
  WHERE mode='seasonal' AND confirmed_banned=0 AND lifetime_pvp_hours>0 AND pmc_raids>0;`);
}

export function initializeSeasonalSchema(db: SqliteDatabase): { created: boolean } {
  // Opening a foreground store sets a short wait. Reusing the schema must not
  // turn that wait back into a 30-second synchronous pause of the HTTP process.
  if (!Number(db.prepare("PRAGMA busy_timeout").get()?.timeout)) db.exec("PRAGMA busy_timeout = 30000");
  if (currentSeasonalSchema(db)) {
    // Add only the small normalization journal to an otherwise current
    // database; do not replay the expensive historical portrait backfill.
    if (!db.prepare("SELECT 1 FROM sqlite_master WHERE name = 'progression_normalizations'").get()) {
      db.exec(PROGRESSION_NORMALIZATION_SCHEMA);
    }
    // A current database already has every object in SEASONAL_LEADERBOARD_CHANGE_SCHEMA
    // — all of them are in CURRENT_SCHEMA_OBJECTS — so exec'ing that schema here would
    // be a no-op. The four journal triggers still need the body-drift check though:
    // `CREATE TRIGGER IF NOT EXISTS` cannot have updated them, and this branch is the
    // one a deployed database takes, so without it a body edit shipped after the deploy
    // was unreachable on every open. Reads only; the "no migration writes" guarantee
    // that keeps an unchanged cycle usable under a concurrent writer still holds.
    reissueEditedTriggers(db, SEASONAL_JOURNAL_TRIGGERS);
    initializeRiskPopulationRevision(db, "seasonal");
    return { created: false };
  }
  const snapshotColumns = columns(db, "progression_snapshots");
  if (snapshotColumns.size > 0 && !snapshotColumns.has("mode")) {
    db.exec("BEGIN IMMEDIATE");
    try {
      db.exec("ALTER TABLE progression_snapshots RENAME TO progression_snapshots_legacy");
      db.exec(SEASONAL_SCHEMA);
      db.exec(`
        INSERT INTO progression_snapshots (
          id, mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at,
          local_date, series_id, nickname, side, prestige, level, experience, hours,
          total_raids, pmc_raids, scav_raids, survived, pmc_survived, deaths, pmc_deaths,
          pmc_kills, total_kills, killed_pmc, run_through, longest_win_streak, achv_count,
          achievements, common_skills, weapon_mastery, stats_json
        )
        SELECT id, 'regular', 'persistent', aid, upstream_updated_at, upstream_updated_at,
          captured_at, strftime('%Y-%m-%d', upstream_updated_at / 1000, 'unixepoch', '+3 hours'), series_id,
          nickname, side, prestige, level, experience, hours, total_raids, pmc_raids,
          scav_raids, survived, COALESCE(json_extract(stats_json, '$.pmcSurvived'), survived),
          deaths, pmc_deaths, COALESCE(json_extract(stats_json, '$.pmcKills'), total_kills), total_kills,
          killed_pmc, run_through, longest_win_streak, achv_count, achievements, NULL, NULL, stats_json
        FROM progression_snapshots_legacy;
        DROP TABLE progression_snapshots_legacy;
      `);
      db.exec("COMMIT");
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
  } else {
    db.exec(SEASONAL_SCHEMA);
  }
  ensureSeasonalContractConstraint(db);
  ensureNullablePortraitColumns(db);
  if (!columns(db, "progression_snapshots").has("common_skills")) {
    db.exec("ALTER TABLE progression_snapshots ADD COLUMN common_skills TEXT");
  }
  if (!columns(db, "progression_snapshots").has("weapon_mastery")) {
    db.exec("ALTER TABLE progression_snapshots ADD COLUMN weapon_mastery TEXT");
  }
  if (!columns(db, "player_profiles").has("progression_eligible")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN progression_eligible INTEGER NOT NULL DEFAULT 0");
  }
  if (!columns(db, "player_profiles").has("linked_pvp_achievements")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN linked_pvp_achievements TEXT NOT NULL DEFAULT '[]'");
  }
  if (!columns(db, "player_profiles").has("linked_pvp_profile_updated_at")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN linked_pvp_profile_updated_at INTEGER");
  }
  if (!columns(db, "player_profiles").has("linked_pvp_achievement_count")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN linked_pvp_achievement_count INTEGER");
    db.exec(`UPDATE player_profiles SET linked_pvp_achievement_count = CASE
      WHEN linked_pvp_profile_updated_at IS NOT NULL AND json_valid(linked_pvp_achievements)
        THEN json_array_length(linked_pvp_achievements) ELSE NULL END`);
  }
  if (!columns(db, "player_profiles").has("pmc_killed_pmc")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN pmc_killed_pmc INTEGER");
  }
  if (!columns(db, "player_profiles").has("pvp_stats_version")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN pvp_stats_version INTEGER NOT NULL DEFAULT 0");
  }
  if (!columns(db, "player_profiles").has("pvp_stats_parser_version")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN pvp_stats_parser_version INTEGER NOT NULL DEFAULT 0");
  }
  if (!columns(db, "player_profiles").has("leaderboard_activity_at")) {
    db.exec("ALTER TABLE player_profiles ADD COLUMN leaderboard_activity_at INTEGER");
  }
  for (const column of PROFILE_PORTRAIT_COLUMNS) {
    if (!columns(db, "player_profiles").has(column)) {
      db.exec(`ALTER TABLE player_profiles ADD COLUMN ${column} INTEGER`);
    }
  }
  db.exec(`CREATE INDEX IF NOT EXISTS idx_player_profiles_comparison
    ON player_profiles(mode, cycle_id, confirmed_banned, lifetime_pvp_hours, pmc_raids, aid)`);
  db.exec(`UPDATE player_profiles SET
    total_raids = COALESCE(total_raids, (SELECT total_raids FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    survived = COALESCE(survived, (SELECT survived FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    deaths = COALESCE(deaths, (SELECT deaths FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    total_kills = COALESCE(total_kills, (SELECT total_kills FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    longest_win_streak = COALESCE(longest_win_streak, (SELECT longest_win_streak FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    level = COALESCE(level, (SELECT level FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1))
    WHERE mode = 'seasonal' AND EXISTS (SELECT 1 FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid)`);
  if (!columns(db, "progression_intervals").has("score_sample_n")) {
    db.exec("ALTER TABLE progression_intervals ADD COLUMN score_sample_n INTEGER");
  }
  initializeRiskPopulationRevision(db, "seasonal");
  return initializeSeasonalLeaderboardChangeJournal(db);
}

/**
 * Older Seasonal deployments created the portrait columns as NOT NULL with
 * zero defaults. Rebuild that table once so a missing upstream counter can be
 * represented as NULL; progression ids and interval references are retained.
 */
function ensureNullablePortraitColumns(db: SqliteDatabase): void {
  const info = db.prepare("PRAGMA table_info(progression_snapshots)").all() as {
    name: string;
    notnull: number;
  }[];
  const portrait = new Set([
    "prestige", "level", "hours", "total_raids", "survived", "deaths", "total_kills",
    "run_through", "longest_win_streak", "achv_count", "achievements", "common_skills", "weapon_mastery",
  ]);
  if (!info.length || !info.some((column) => portrait.has(column.name) && Number(column.notnull) === 1)) return;

  const columnsToCopy = [
    "id", "mode", "cycle_id", "aid", "profile_updated_at", "upstream_updated_at", "captured_at",
    "local_date", "series_id", "nickname", "side", "prestige", "level", "experience", "hours",
    "total_raids", "pmc_raids", "scav_raids", "survived", "pmc_survived", "deaths", "pmc_deaths",
    "pmc_kills", "total_kills", "killed_pmc", "run_through", "longest_win_streak", "achv_count",
    "achievements", "stats_json",
  ];
  const legacyHasCommonSkills = info.some((column) => column.name === "common_skills");
  const legacyHasWeaponMastery = info.some((column) => column.name === "weapon_mastery");
  db.exec("BEGIN IMMEDIATE");
  try {
    db.exec(`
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
      INSERT INTO progression_snapshots (${columnsToCopy.slice(0, -1).join(", ")}, common_skills, weapon_mastery, stats_json)
        SELECT ${columnsToCopy.slice(0, -1).join(", ")}, ${legacyHasCommonSkills ? "common_skills" : "NULL"},
          ${legacyHasWeaponMastery ? "weapon_mastery" : "NULL"}, stats_json
        FROM progression_snapshots_legacy;
      DROP TABLE progression_snapshots_legacy;
      ${PROGRESSION_SNAPSHOT_REVISION_TRIGGERS}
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
    `);
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

/** Upgrade installations created before the direct raw-profile contract existed. */
function ensureSeasonalContractConstraint(db: SqliteDatabase): void {
  const row = db.prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'season_cycles'").get() as
    | { sql?: string }
    | undefined;
  if (!row?.sql || row.sql.includes("direct_profile")) return;
  db.exec("BEGIN IMMEDIATE");
  try {
    db.exec("ALTER TABLE season_cycles RENAME TO season_cycles_legacy");
    db.exec(`CREATE TABLE season_cycles (
      mode TEXT NOT NULL CHECK (mode = 'seasonal'),
      cycle_id TEXT NOT NULL,
      starts_at INTEGER NOT NULL,
      ends_at INTEGER,
      enabled INTEGER NOT NULL DEFAULT 0,
      upstream_contract TEXT CHECK (upstream_contract IN ('game_mode', 'profile_section', 'direct_profile')),
      PRIMARY KEY (mode, cycle_id)
    )`);
    db.exec(`INSERT INTO season_cycles (mode, cycle_id, starts_at, ends_at, enabled, upstream_contract)
      SELECT mode, cycle_id, starts_at, ends_at, enabled, upstream_contract FROM season_cycles_legacy`);
    db.exec("DROP TABLE season_cycles_legacy");
    db.exec("COMMIT");
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

export function upsertSqliteSeasonCycle(db: SqliteDatabase, cycle: import("@/types/seasonal").SeasonCycle): void {
  const current = db.prepare(`SELECT starts_at, ends_at, enabled, upstream_contract
    FROM season_cycles WHERE mode = 'seasonal' AND cycle_id = ?`).get(cycle.cycleId) as
    | { starts_at: number; ends_at: number | null; enabled: number; upstream_contract: string | null }
    | undefined;
  if (current && Number(current.starts_at) === cycle.startsAt &&
      (current.ends_at == null ? null : Number(current.ends_at)) === cycle.endsAt &&
      Number(current.enabled) === (cycle.enabled ? 1 : 0) &&
      current.upstream_contract === cycle.upstreamContract) return;
  db.prepare(`INSERT INTO season_cycles (mode, cycle_id, starts_at, ends_at, enabled, upstream_contract)
    VALUES ('seasonal', ?, ?, ?, ?, ?)
    ON CONFLICT(mode, cycle_id) DO UPDATE SET starts_at = excluded.starts_at,
      ends_at = excluded.ends_at, enabled = excluded.enabled, upstream_contract = excluded.upstream_contract`)
    .run(cycle.cycleId, cycle.startsAt, cycle.endsAt, cycle.enabled ? 1 : 0, cycle.upstreamContract);
}

/** Calendar date in the product's fixed Europe/Moscow reporting timezone. */
export function moscowDate(timestamp: number): string {
  const parts = new Intl.DateTimeFormat("en-CA", {
    timeZone: "Europe/Moscow",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  }).formatToParts(new Date(timestamp));
  const value = Object.fromEntries(parts.map((part) => [part.type, part.value]));
  return `${value.year}-${value.month}-${value.day}`;
}

function observedNickname(name: unknown): string | null {
  if (typeof name !== "string") return null;
  const trimmed = name.trim();
  if (!trimmed || trimmed === "Unknown" || Buffer.byteLength(name, "utf8") > 128 ||
      Array.from(name).some(char => {
        const code = char.codePointAt(0)!;
        return code <= 31 || (code >= 127 && code <= 159);
      })) return null;
  return name;
}

export function counterArgs(c: SeasonalCounters): number[] {
  return [c.experience, c.pmcRaids, c.scavRaids, c.pmcSurvived, c.pmcDeaths, c.pmcKills, c.killedPmc];
}

function leaderboardProfileArgs(profile: SeasonalProfile): Array<number | null> {
  return [profile.counters.pmcKilledPmc ?? null, profile.pvpStatsVersion ?? 0,
    profile.pvpStatsParserVersion ?? 0, profile.leaderboardActivityAt ?? null];
}

function seasonalLeaderboardSnapshotValue(profile: SeasonalProfile): string {
  return JSON.stringify({
    pmcKilledPmc: profile.counters.pmcKilledPmc ?? null,
    pvpStatsKnown: profile.counters.pmcKilledPmc != null,
    pvpStatsVersion: profile.pvpStatsVersion ?? 0,
    pvpStatsParserVersion: profile.pvpStatsParserVersion ?? 0,
    leaderboardActivityAt: profile.leaderboardActivityAt ?? null,
    selectedSeasonalPerkIds: profile.selectedSeasonalPerkIds,
  });
}

export function profilePortraitArgs(profile: SeasonalProfile): Array<number | null> {
  const stats = profile.seasonalStats;
  return [
    stats?.totalRaids ?? null,
    stats?.survivedRaids ?? null,
    stats?.deaths ?? null,
    stats?.totalKills ?? null,
    stats?.longestWinStreak ?? null,
    stats?.level ?? null,
  ];
}

function snapshotMetadata(row: Record<string, unknown>) {
  let stored: Record<string, unknown> = {};
  try {
    const parsed = decodeStorageJson(String(row.stats_json ?? "{}"));
    if (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)) stored = parsed as Record<string, unknown>;
  } catch {
    stored = {};
  }
  return stored;
}

export function rowCounters(row: Record<string, unknown>): SeasonalCounters {
  const exact = row.pmc_killed_pmc ?? snapshotMetadata(row).pmcKilledPmc;
  return {
    experience: Number(row.experience),
    pmcRaids: Number(row.pmc_raids),
    scavRaids: Number(row.scav_raids),
    pmcSurvived: Number(row.pmc_survived),
    pmcDeaths: Number(row.pmc_deaths),
    pmcKills: Number(row.pmc_kills),
    killedPmc: Number(row.killed_pmc),
    pmcKilledPmc: exact == null ? null : Number(exact),
  };
}

/**
 * Reads both the legacy `string[]` snapshot format and the current
 * `{id, unlockedAt}[]` format. A malformed/non-array payload is unknown, not
 * an empty achievement list, so callers can exclude it from a denominator.
 */
export function parseSeasonalAchievementUnlocks(
  value: unknown,
): SeasonalAchievementUnlock[] | null {
  if (value == null) return null;
  let parsed: unknown = value;
  if (typeof value === "string") {
    if (value.trim() === "") return null;
    try {
      parsed = JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (!Array.isArray(parsed)) return null;

  const result = new Map<string, SeasonalAchievementUnlock>();
  for (const item of parsed) {
    let id: string;
    let unlockedAt: number | null = null;
    if (typeof item === "string") {
      id = item.trim();
    } else if (typeof item === "object" && item !== null && !Array.isArray(item)) {
      const row = item as { id?: unknown; unlockedAt?: unknown };
      id = typeof row.id === "string" ? row.id.trim() : "";
      if (row.unlockedAt !== null && row.unlockedAt !== undefined) {
        const timestamp = Number(row.unlockedAt);
        if (!Number.isFinite(timestamp) || timestamp <= 0) return null;
        unlockedAt = Math.trunc(timestamp);
      }
    } else {
      return null;
    }
    if (!id) return null;
    const previous = result.get(id);
    if (!previous || (previous.unlockedAt === null && unlockedAt !== null)) {
      result.set(id, { id, unlockedAt });
    }
  }
  return [...result.values()].sort((left, right) => left.id.localeCompare(right.id));
}

export function serializeSeasonalAchievementUnlocks(
  achievements: SeasonalAchievementUnlock[] | null,
): string | null {
  return achievements === null ? null : JSON.stringify(achievements);
}

/** Reads the latest Common-skills JSON while treating old NULL rows as valid. */
export function parseSeasonalCommonSkills(
  value: unknown,
): SeasonalCommonSkill[] | null {
  if (value == null) return null;
  let parsed: unknown = value;
  if (typeof value === "string") {
    if (value.trim() === "") return null;
    try {
      parsed = JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (!Array.isArray(parsed)) return null;
  const result: SeasonalCommonSkill[] = [];
  for (const item of parsed) {
    if (typeof item !== "object" || item === null || Array.isArray(item)) return null;
    result.push({ ...(item as SeasonalCommonSkill) });
  }
  return result;
}

export function serializeSeasonalCommonSkills(
  skills: SeasonalCommonSkill[] | null,
): string | null {
  return skills === null ? null : JSON.stringify(skills);
}

/** Reads normalized weapon mastery rows while treating old NULL rows as unknown. */
export function parseSeasonalWeaponMastery(
  value: unknown,
): WeaponMasteryProgress[] | null {
  if (value == null) return null;
  let parsed: unknown = value;
  if (typeof value === "string") {
    if (value.trim() === "") return null;
    try {
      parsed = JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (!Array.isArray(parsed)) return null;
  return parsed.flatMap((item): WeaponMasteryProgress[] => {
    if (typeof item !== "object" || item === null || Array.isArray(item)) return [];
    const row = item as { id?: unknown; progress?: unknown };
    const id = typeof row.id === "string" ? row.id.trim() : "";
    const progress = Number(row.progress);
    return id && Number.isFinite(progress) && progress >= 0 ? [{ id, progress }] : [];
  });
}

export function serializeSeasonalWeaponMastery(
  rows: WeaponMasteryProgress[] | null,
): string | null {
  return rows === null ? null : JSON.stringify(rows);
}

/** Converts an ingested profile into the snapshot payload without erasing legacy data. */
export function seasonalAchievementSnapshotValue(profile: SeasonalProfile): {
  value: string | null;
  count: number | null;
} {
  if (profile.seasonalAchievements !== undefined) {
    return {
      value: serializeSeasonalAchievementUnlocks(profile.seasonalAchievements),
      count: profile.seasonalAchievements?.length ?? null,
    };
  }
  if (profile.staticSignals !== undefined) {
    // Legacy callers only provide ids. Preserve that representation while the
    // dual-reader above makes it safe to consume alongside new captures.
    return {
      value: JSON.stringify(profile.staticSignals.achievementIds),
      count: profile.staticSignals.achievementIds.length,
    };
  }
  return { value: null, count: null };
}

/** Converts profile Common skills to a nullable snapshot JSON value. */
export function seasonalCommonSkillsSnapshotValue(profile: SeasonalProfile): string | null | undefined {
  if (profile.commonSkills !== undefined) return serializeSeasonalCommonSkills(profile.commonSkills);
  return undefined;
}

/** Converts profile Mastering rows to a nullable snapshot JSON value. */
export function seasonalWeaponMasterySnapshotValue(profile: SeasonalProfile): string | null | undefined {
  if (profile.weaponMastery !== undefined) return serializeSeasonalWeaponMastery(profile.weaponMastery);
  return undefined;
}

export function toSnapshot(row: Record<string, unknown> | undefined): ProgressionSnapshotRecord | null {
  if (!row) return null;
  return {
    id: Number(row.id), mode: String(row.mode) as ProfileIdentity["mode"], cycleId: String(row.cycle_id),
    aid: Number(row.aid), profileUpdatedAt: Number(row.profile_updated_at), capturedAt: Number(row.captured_at),
    localDate: String(row.local_date), seriesId: Number(row.series_id), counters: rowCounters(row),
    achievements: parseSeasonalAchievementUnlocks(row.achievements),
    commonSkills: parseSeasonalCommonSkills(row.common_skills),
    weaponMastery: parseSeasonalWeaponMastery(row.weapon_mastery),
  };
}

function nullableNumber(value: unknown): number | null {
  if (value == null) return null;
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

function quotient(numerator: number | null, denominator: number | null): number | null {
  if (numerator == null || denominator == null) return null;
  return denominator > 0 ? numerator / denominator : numerator;
}

function percentage(numerator: number | null, denominator: number | null): number | null {
  if (numerator == null || denominator == null || denominator <= 0) return null;
  return numerator / denominator * 100;
}

export function toProfile(
  row: Record<string, unknown>,
  snapshot?: Record<string, unknown>,
): PlayerProfileRecord {
  let achievementIds: string[] = [];
  try {
    const parsed = JSON.parse(String(row.linked_pvp_achievements ?? "[]"));
    if (Array.isArray(parsed)) achievementIds = parsed.filter((value): value is string => typeof value === "string");
  } catch {
    achievementIds = [];
  }
  const snapshotSide = snapshot && Number(snapshot.profile_updated_at) === Number(row.profile_updated_at) &&
    typeof snapshot.side === "string" && snapshot.side.trim() !== ""
    ? snapshot.side.trim()
    : undefined;
  const profile: PlayerProfileRecord = {
    mode: String(row.mode) as ProfileIdentity["mode"], cycleId: String(row.cycle_id), aid: Number(row.aid),
    nickname: String(row.nickname), profileUpdatedAt: Number(row.profile_updated_at),
    lastAccessAt: Number(row.last_access_at), lifetimePvpHours: row.lifetime_pvp_hours == null ? null : Number(row.lifetime_pvp_hours),
    leaderboardActivityAt: row.leaderboard_activity_at == null ? null : Number(row.leaderboard_activity_at),
    pvpStatsVersion: Number(row.pvp_stats_version) || 0,
    pvpStatsParserVersion: Number(row.pvp_stats_parser_version) || 0,
    counters: rowCounters(row), firstSeenAt: Number(row.first_seen_at), lastSeenAt: Number(row.last_seen_at),
    ...(snapshotSide ? { side: snapshotSide } : {}),
    pvpEnrichment: {
      lifetimeHours: row.lifetime_pvp_hours == null ? null : Number(row.lifetime_pvp_hours),
      achievementIds,
      achievementCount: row.linked_pvp_achievement_count == null
        ? (row.linked_pvp_profile_updated_at == null ? null : achievementIds.length)
        : Number(row.linked_pvp_achievement_count),
      profileUpdatedAt: row.linked_pvp_profile_updated_at == null ? null : Number(row.linked_pvp_profile_updated_at),
    },
    snapshotCount: Number(row.snapshot_count), confirmedBanned: Number(row.confirmed_banned) === 1,
  };

  // The durable portrait fields live in the latest progression snapshot. Only
  // hydrate a snapshot that belongs to the same profile version; otherwise the
  // counters above are still a safe, current fallback without stale portrait
  // data from an older capture.
  if (snapshot && Number(snapshot.profile_updated_at) === profile.profileUpdatedAt) {
    const perks = seasonalPerkIds(snapshotMetadata(snapshot).selectedSeasonalPerkIds);
    if (perks) profile.selectedSeasonalPerkIds = perks;
    const achievements = parseSeasonalAchievementUnlocks(snapshot.achievements);
    const commonSkills = parseSeasonalCommonSkills(snapshot.common_skills);
    const weaponMastery = parseSeasonalWeaponMastery(snapshot.weapon_mastery);
    const totalRaids = nullableNumber(snapshot.total_raids);
    const survivedRaids = nullableNumber(snapshot.survived);
    const totalKills = nullableNumber(snapshot.total_kills);
    const deaths = nullableNumber(snapshot.deaths);
    const prestige = seasonalPrestige(nullableNumber(snapshot.prestige), achievements?.map((achievement) => achievement.id) ?? []);
    // Older snapshots stored omitted Runner counters as NULL. Infer zero only
    // when the recorded total outcomes already account for every raid.
    const runThrough = nullableNumber(snapshot.run_through) ?? (
      totalRaids !== null && survivedRaids !== null && deaths !== null && survivedRaids + deaths === totalRaids ? 0 : null
    );
    profile.seasonalStats = {
      totalRaids,
      survivedRaids,
      totalKills,
      deaths,
      runThrough,
      survivalRate: percentage(survivedRaids, totalRaids),
      kdRatio: quotient(totalKills, deaths),
      pmcKdRatio: profile.pvpStatsVersion === 1
        ? quotient(profile.counters.pmcKilledPmc ?? null, profile.counters.pmcDeaths) : null,
      killsPerRaid: quotient(totalKills, totalRaids),
      pmcSurvivalRate: percentage(profile.counters.pmcSurvived, profile.counters.pmcRaids),
      level: nullableNumber(snapshot.level),
      prestige,
      longestWinStreak: nullableNumber(snapshot.longest_win_streak),
      achievementsCount: nullableNumber(snapshot.achv_count) ?? (achievements === null ? null : achievements.length),
    };
    profile.seasonalAchievements = achievements;
    profile.commonSkills = commonSkills;
    profile.weaponMastery = weaponMastery;
    profile.staticSignals = {
      prestige: prestige ?? 0,
      longestWinStreak: nullableNumber(snapshot.longest_win_streak) ?? 0,
      achievementIds: achievements?.map((achievement) => achievement.id) ?? [],
    };
  }

  return profile;
}

export function toScanTask(row: Record<string, unknown>): ScanTaskRecord {
  return {
    id: Number(row.id),
    mode: String(row.mode) as ProfileIdentity["mode"],
    cycleId: String(row.cycle_id),
    aid: Number(row.aid),
    kind: String(row.kind) as ScanTaskRecord["kind"],
    priority: Number(row.priority) as ScanTaskRecord["priority"],
    state: String(row.state) as ScanTaskRecord["state"],
    previousProfileUpdatedAt: row.previous_profile_updated_at == null ? null : Number(row.previous_profile_updated_at),
    leaseOwner: row.lease_owner == null ? null : String(row.lease_owner),
    leasedUntil: row.leased_until == null ? null : Number(row.leased_until),
    attempts: Number(row.attempts),
    availableAt: Number(row.available_at),
  };
}

export function validateProfile(profile: SeasonalProfile): void {
  if (profile.mode !== "seasonal") throw new Error("seasonal store only accepts seasonal profiles");
  if (!profile.cycleId) throw new Error("cycleId is required");
  if (!Number.isSafeInteger(profile.aid) || profile.aid <= 0) throw new Error("invalid aid");
  if (!Number.isFinite(profile.profileUpdatedAt) || profile.profileUpdatedAt <= 0) throw new Error("invalid profileUpdatedAt");
  for (const value of counterArgs(profile.counters)) if (!Number.isFinite(value) || value < 0) throw new Error("invalid counter");
}

export function validateTaskIdentity(identity: ProfileIdentity): void {
  if (identity.mode !== "seasonal") throw new Error("seasonal queue only accepts seasonal tasks");
  if (!identity.cycleId.trim()) throw new Error("task cycleId is required");
  if (!Number.isSafeInteger(identity.aid) || identity.aid <= 0) throw new Error("invalid task aid");
}

export function validateTaskKind(kind: ScanTaskKind): void {
  if (!(["profile", "linked_pvp", "ban_check"] as const).includes(kind)) {
    throw new Error("invalid task kind");
  }
}

export function validateTaskPriority(priority: ScanTaskPriority): void {
  if (![1, 2, 3, 4].includes(priority)) throw new Error("invalid task priority");
}

export function createSqliteSeasonalStore(db: SqliteDatabase): SeasonalStore {
  db.exec("PRAGMA busy_timeout = 250");
  initializeSeasonalSchema(db);
  const identityWhere = "mode = ? AND cycle_id = ? AND aid = ?";
  return retrySqliteStore<SeasonalStore>({
    async listPlayerCycles(aid, before) {
      return db.prepare(`SELECT c.cycle_id, c.starts_at, c.ends_at FROM season_cycles c
        WHERE c.mode = 'seasonal' AND c.enabled = 1 AND c.starts_at < ?
          AND (? IS NULL OR EXISTS (SELECT 1 FROM player_profiles p
            WHERE p.mode = c.mode AND p.cycle_id = c.cycle_id AND p.aid = ?))
        ORDER BY c.starts_at DESC, c.cycle_id DESC`).all(before, aid, aid)
        .map((row: { cycle_id: string; starts_at: number; ends_at: number | null }) => ({
          cycleId: row.cycle_id, startsAt: row.starts_at, endsAt: row.ends_at,
        }));
    },
    async getCycle(cycleId) {
      const row = db.prepare(`SELECT c.*, (
        SELECT MIN(next.starts_at) FROM season_cycles next
        WHERE next.mode = c.mode AND next.enabled = 1 AND next.starts_at > c.starts_at
      ) AS next_start FROM season_cycles c WHERE c.mode = 'seasonal' AND c.cycle_id = ?`)
        .get(cycleId) as Record<string, unknown> | undefined;
      return row ? {
        mode: "seasonal", cycleId: String(row.cycle_id), startsAt: Number(row.starts_at),
        endsAt: row.ends_at == null ? null : Number(row.ends_at), enabled: Number(row.enabled) === 1,
        nextStartsAt: row.next_start == null ? null : Number(row.next_start),
        upstreamContract: row.upstream_contract == null ? null : String(row.upstream_contract) as SeasonCycle["upstreamContract"],
      } : null;
    },
    async getProfile(identity) {
      const row = db.prepare(`SELECT * FROM player_profiles WHERE ${identityWhere}`).get(identity.mode, identity.cycleId, identity.aid) as Record<string, unknown> | undefined;
      if (!row) return null;
      const snapshot = db.prepare(`SELECT * FROM progression_snapshots WHERE ${identityWhere} ORDER BY profile_updated_at DESC LIMIT 1`).get(identity.mode, identity.cycleId, identity.aid) as Record<string, unknown> | undefined;
      return toProfile(row, snapshot);
    },
    async upsertProfile(profile, observedAt = Date.now()) {
      validateProfile(profile);
      db.exec("SAVEPOINT seasonal_profile_write");
      try {
        db.prepare(`
          INSERT INTO player_profiles (
            mode, cycle_id, aid, nickname, profile_updated_at, last_access_at, lifetime_pvp_hours,
            ${COUNTER_COLUMNS.join(", ")}, ${PROFILE_PORTRAIT_COLUMNS.join(", ")},
            pmc_killed_pmc, pvp_stats_version, pvp_stats_parser_version, leaderboard_activity_at,
            first_seen_at, last_seen_at, confirmed_banned
          ) VALUES (${Array.from({ length: 26 }, () => "?").join(", ")},
            EXISTS(SELECT 1 FROM excluded_players WHERE aid = ?))
          ON CONFLICT(mode, cycle_id, aid) DO UPDATE SET
            nickname = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at
              THEN excluded.nickname ELSE player_profiles.nickname END,
            profile_updated_at = MAX(player_profiles.profile_updated_at, excluded.profile_updated_at),
            last_access_at = MAX(player_profiles.last_access_at, excluded.last_access_at),
            lifetime_pvp_hours = COALESCE(player_profiles.lifetime_pvp_hours, excluded.lifetime_pvp_hours),
            experience = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.experience ELSE player_profiles.experience END,
            pmc_raids = CASE WHEN excluded.profile_updated_at > player_profiles.profile_updated_at OR
              (excluded.profile_updated_at = player_profiles.profile_updated_at AND
                (player_profiles.pvp_stats_version < 1 OR excluded.pvp_stats_version >= player_profiles.pvp_stats_version))
              THEN excluded.pmc_raids ELSE player_profiles.pmc_raids END,
            scav_raids = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.scav_raids ELSE player_profiles.scav_raids END,
            pmc_survived = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.pmc_survived ELSE player_profiles.pmc_survived END,
            pmc_deaths = CASE WHEN excluded.profile_updated_at > player_profiles.profile_updated_at OR
              (excluded.profile_updated_at = player_profiles.profile_updated_at AND
                (player_profiles.pvp_stats_version < 1 OR excluded.pvp_stats_version >= player_profiles.pvp_stats_version))
              THEN excluded.pmc_deaths ELSE player_profiles.pmc_deaths END,
            pmc_kills = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.pmc_kills ELSE player_profiles.pmc_kills END,
            killed_pmc = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.killed_pmc ELSE player_profiles.killed_pmc END,
            pmc_killed_pmc = CASE WHEN excluded.profile_updated_at > player_profiles.profile_updated_at OR
              (excluded.profile_updated_at = player_profiles.profile_updated_at AND
                (player_profiles.pvp_stats_version < 1 OR excluded.pvp_stats_version >= player_profiles.pvp_stats_version))
              THEN excluded.pmc_killed_pmc ELSE player_profiles.pmc_killed_pmc END,
            pvp_stats_version = CASE WHEN excluded.profile_updated_at > player_profiles.profile_updated_at OR
              (excluded.profile_updated_at = player_profiles.profile_updated_at AND
                (player_profiles.pvp_stats_version < 1 OR excluded.pvp_stats_version >= player_profiles.pvp_stats_version))
              THEN excluded.pvp_stats_version ELSE player_profiles.pvp_stats_version END,
            pvp_stats_parser_version = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at
              THEN MAX(player_profiles.pvp_stats_parser_version, excluded.pvp_stats_parser_version)
              ELSE player_profiles.pvp_stats_parser_version END,
            leaderboard_activity_at = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at
              THEN COALESCE(excluded.leaderboard_activity_at, player_profiles.leaderboard_activity_at)
              ELSE player_profiles.leaderboard_activity_at END,
            total_raids = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.total_raids ELSE player_profiles.total_raids END,
            survived = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.survived ELSE player_profiles.survived END,
            deaths = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.deaths ELSE player_profiles.deaths END,
            total_kills = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.total_kills ELSE player_profiles.total_kills END,
            longest_win_streak = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.longest_win_streak ELSE player_profiles.longest_win_streak END,
            level = CASE WHEN excluded.profile_updated_at >= player_profiles.profile_updated_at THEN excluded.level ELSE player_profiles.level END,
            last_seen_at = MAX(player_profiles.last_seen_at, excluded.last_seen_at),
            confirmed_banned = CASE
              WHEN EXISTS(SELECT 1 FROM excluded_players WHERE aid = excluded.aid) THEN 1
              ELSE player_profiles.confirmed_banned END
        `).run(profile.mode, profile.cycleId, profile.aid, profile.nickname, profile.profileUpdatedAt,
          profile.lastAccessAt, profile.lifetimePvpHours, ...counterArgs(profile.counters), ...profilePortraitArgs(profile),
          ...leaderboardProfileArgs(profile), observedAt, observedAt,
          profile.aid);
        const saved = toProfile(db.prepare(`SELECT * FROM player_profiles WHERE ${identityWhere}`).get(profile.mode, profile.cycleId, profile.aid));
        if (saved.mode === "seasonal") {
          // A single captured profile must not displace the complete reserve.
          if (!db.prepare("SELECT 1 FROM seasonal_player_index WHERE cycle_id = ? LIMIT 1").get(saved.cycleId) &&
            db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'seasonal_player_index_previous'").get()) {
            db.prepare(`INSERT INTO seasonal_player_index (cycle_id, aid, nickname, nickname_lower, synced_at)
              SELECT cycle_id, aid, nickname, nickname_lower, synced_at
              FROM seasonal_player_index_previous WHERE cycle_id = ?`).run(saved.cycleId);
          }
          db.prepare(`INSERT INTO seasonal_player_index (cycle_id, aid, nickname, nickname_lower, synced_at)
            SELECT ?, ?, ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM excluded_players WHERE aid = ?)
            ON CONFLICT(cycle_id, aid) DO UPDATE SET nickname = excluded.nickname,
              nickname_lower = excluded.nickname_lower, synced_at = excluded.synced_at`)
            .run(saved.cycleId, saved.aid, saved.nickname, saved.nickname.trim().toLowerCase(), observedAt, saved.aid);
        }
        db.exec("RELEASE seasonal_profile_write");
        return saved;
      } catch (error) {
        db.exec("ROLLBACK TO seasonal_profile_write");
        db.exec("RELEASE seasonal_profile_write");
        throw error;
      }
    },
    async captureSnapshot(profile, capturedAt = Date.now()) {
      validateProfile(profile);
      const identity = [profile.mode, profile.cycleId, profile.aid];
      // Keep personal history even when the account is excluded from population statistics.
      db.exec("BEGIN IMMEDIATE");
      try {
        const previousRow = db.prepare(`SELECT * FROM progression_snapshots WHERE ${identityWhere} ORDER BY profile_updated_at DESC LIMIT 1`).get(...identity);
        const previous = toSnapshot(previousRow);
        const commonSkillsSnapshot = seasonalCommonSkillsSnapshotValue(profile);
        const weaponMasterySnapshot = seasonalWeaponMasterySnapshotValue(profile);
        const nickname = observedNickname(profile.nickname);
        if (previous && profile.profileUpdatedAt <= previous.profileUpdatedAt) {
          if (profile.profileUpdatedAt === previous.profileUpdatedAt && nickname !== null) {
            db.prepare(`UPDATE progression_snapshots SET nickname = ?
              WHERE ${identityWhere} AND profile_updated_at = ? AND nickname IS NULL`).run(nickname, ...identity, profile.profileUpdatedAt);
          }
          // A replayed JSON payload is also the idempotent portrait backfill
          // path: refresh only Seasonal-derived fields on the existing row and
          // never create a second progression point.
          if (profile.profileUpdatedAt === previous.profileUpdatedAt && (
            profile.seasonalStats !== undefined ||
            profile.selectedSeasonalPerkIds !== undefined ||
            profile.seasonalAchievements !== undefined ||
            commonSkillsSnapshot !== undefined ||
            weaponMasterySnapshot !== undefined ||
            profile.pvpStatsParserVersion !== undefined ||
            profile.side !== undefined
          )) {
            const stats = profile.seasonalStats;
            const achievementSnapshot = seasonalAchievementSnapshotValue(profile);
            // Keep this compact Seasonal metadata as plain JSON, like the native writer.
            // Decode old compressed rows before merging; never patch a compressed envelope's projection.
            const saved = snapshotMetadata(previousRow!);
            const incoming = JSON.parse(seasonalLeaderboardSnapshotValue(profile)) as Record<string, unknown>;
            const savedIds = seasonalPerkIds(saved.selectedSeasonalPerkIds);
            const incomingIds = seasonalPerkIds(incoming.selectedSeasonalPerkIds);
            const acceptsStats = Number(incoming.pvpStatsVersion ?? 0) >= Number(saved.pvpStatsVersion ?? 0);
            const merged = acceptsStats ? incoming : saved;
            const ids = acceptsStats ? incomingIds ?? savedIds : savedIds ?? incomingIds;
            if (ids !== undefined) merged.selectedSeasonalPerkIds = ids;
            const leaderboardSnapshot = JSON.stringify(merged);
            const portraitAssignments = stats === undefined ? "" : `
              total_raids = ?, survived = ?, deaths = ?, total_kills = ?, run_through = ?,
              level = ?, prestige = ?, longest_win_streak = ?,`;
            db.prepare(`UPDATE progression_snapshots SET
              side = COALESCE(?, side),${portraitAssignments}
              achv_count = COALESCE(?, achv_count), achievements = COALESCE(?, achievements),
              common_skills = COALESCE(?, common_skills), weapon_mastery = COALESCE(?, weapon_mastery),
              stats_json = ?
              WHERE ${identityWhere} AND profile_updated_at = ?`).run(
              profile.side ?? null,
              ...(stats === undefined ? [] : [
                stats.totalRaids, stats.survivedRaids, stats.deaths, stats.totalKills,
                stats.runThrough, stats.level, stats.prestige, stats.longestWinStreak,
              ]),
              achievementSnapshot.count, achievementSnapshot.value,
              commonSkillsSnapshot ?? null,
              weaponMasterySnapshot ?? null,
              leaderboardSnapshot,
              ...identity, profile.profileUpdatedAt,
            );
          }
          db.exec("COMMIT");
          return { inserted: false, status: profile.profileUpdatedAt === previous.profileUpdatedAt ? "duplicate" : "stale", snapshot: null, interval: null };
        }
        const changes = previous ? Object.fromEntries(Object.keys(profile.counters).map((key) => {
          const current = Number(profile.counters[key as keyof SeasonalCounters] ?? 0);
          const before = Number(previous.counters[key as keyof SeasonalCounters] ?? 0);
          return [key, current - before];
        })) as unknown as SeasonalCounters : null;
        const negative = changes ? Object.values(changes).some((value) => value < 0) : false;
        const intervalStatus: ProgressionIntervalRecord["status"] = !changes || !negative
          ? "valid"
          : changes.experience < 0 && changes.pmcRaids < 0
            ? "reset"
            : "schema_anomaly";
        const seriesId = previous ? previous.seriesId + (negative ? 1 : 0) : 1;
        const staticSignals = profile.staticSignals ?? {
          prestige: 0,
          longestWinStreak: 0,
          achievementIds: [],
        };
        const hasStaticSignals = profile.staticSignals !== undefined;
        const seasonalStats = profile.seasonalStats;
        const achievementSnapshot = seasonalAchievementSnapshotValue(profile);
        const inserted = db.prepare(`INSERT INTO progression_snapshots (
          mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date, series_id,
          side, experience, total_raids, pmc_raids, scav_raids, survived, pmc_survived, deaths, pmc_deaths,
          pmc_kills, total_kills, killed_pmc, run_through, level, prestige, longest_win_streak, achv_count, achievements,
          common_skills, weapon_mastery
          , stats_json, nickname
        ) VALUES (${Array.from({ length: 30 }, () => "?").join(", ")})`).run(...identity, profile.profileUpdatedAt,
          profile.profileUpdatedAt, capturedAt, moscowDate(profile.profileUpdatedAt), seriesId,
          profile.side ?? null,
          profile.counters.experience, seasonalStats?.totalRaids ?? null, profile.counters.pmcRaids,
          profile.counters.scavRaids, seasonalStats?.survivedRaids ?? null, profile.counters.pmcSurvived,
          seasonalStats?.deaths ?? null, profile.counters.pmcDeaths, profile.counters.pmcKills,
          seasonalStats?.totalKills ?? null, profile.counters.killedPmc, seasonalStats?.runThrough ?? null,
          seasonalStats?.level ?? null,
          seasonalStats !== undefined
            ? seasonalStats.prestige
            : hasStaticSignals ? staticSignals.prestige : null,
          seasonalStats !== undefined
            ? seasonalStats.longestWinStreak
            : hasStaticSignals ? staticSignals.longestWinStreak : null,
          achievementSnapshot.count,
          achievementSnapshot.value,
          commonSkillsSnapshot ?? null,
          weaponMasterySnapshot ?? null,
          seasonalLeaderboardSnapshotValue(profile), nickname);
        const snapshot = toSnapshot(db.prepare("SELECT * FROM progression_snapshots WHERE id = ?").get(Number(inserted.lastInsertRowid)))!;
        let interval: ProgressionIntervalRecord | null = null;
        if (previous && changes) {
          const elapsedDays = (profile.profileUpdatedAt - previous.profileUpdatedAt) / 86_400_000;
          const intervalInsert = db.prepare(`INSERT INTO progression_intervals (
            mode, cycle_id, aid, from_snapshot_id, to_snapshot_id, ended_at, local_date, elapsed_days,
            status, experience, pmc_raids, scav_raids, pmc_survived, pmc_deaths, pmc_kills, killed_pmc,
            confidence, score_version
          ) VALUES (${Array.from({ length: 18 }, () => "?").join(", ")})`).run(...identity, previous.id, snapshot.id,
            profile.profileUpdatedAt, moscowDate(profile.profileUpdatedAt), elapsedDays, intervalStatus,
            ...counterArgs(changes), intervalStatus === "valid" ? Math.min(1, 1 / elapsedDays) : 0, 1);
          interval = {
            ...identityObject(profile), id: Number(intervalInsert.lastInsertRowid), fromSnapshotId: previous.id,
            toSnapshotId: snapshot.id, endedAt: profile.profileUpdatedAt, localDate: moscowDate(profile.profileUpdatedAt),
            elapsedDays, status: intervalStatus, changes, tempoScore: null, formScore: null,
            scoreSampleN: null,
            confidence: intervalStatus === "valid" ? Math.min(1, 1 / elapsedDays) : 0, scoreVersion: 1,
          };
        }
        db.prepare(`UPDATE player_profiles SET snapshot_count = snapshot_count + 1 WHERE ${identityWhere}`).run(...identity);
        db.exec("COMMIT");
        return {
          inserted: true,
          status: previous
            ? intervalStatus === "reset" ? "reset" : intervalStatus === "schema_anomaly" ? "schema_anomaly" : "progression"
            : "baseline",
          snapshot,
          interval,
        } as CaptureSnapshotResult;
      } catch (error) {
        db.exec("ROLLBACK");
        throw error;
      }
    },
    async latestSnapshot(identity) {
      return toSnapshot(db.prepare(`SELECT * FROM progression_snapshots WHERE ${identityWhere} ORDER BY profile_updated_at DESC LIMIT 1`).get(identity.mode, identity.cycleId, identity.aid));
    },
    async snapshotHistory(identity) {
      return (db.prepare(`SELECT * FROM progression_snapshots WHERE ${identityWhere} ORDER BY profile_updated_at`).all(identity.mode, identity.cycleId, identity.aid) as Record<string, unknown>[])
        .map((row) => toSnapshot(row)!);
    },
    async enqueueTask({ kind, priority, previousProfileUpdatedAt = null, availableAt, now = Date.now(), ...identity }) {
      validateTaskIdentity(identity);
      validateTaskKind(kind);
      validateTaskPriority(priority);
      const readyAt = availableAt ?? now;
      if (!Number.isFinite(readyAt)) throw new Error("invalid task availableAt");
      if (previousProfileUpdatedAt != null && !Number.isFinite(previousProfileUpdatedAt)) {
        throw new Error("invalid previousProfileUpdatedAt");
      }
      db.prepare(`
        INSERT INTO scan_tasks (
          mode, cycle_id, aid, kind, priority, state, previous_profile_updated_at,
          available_at, created_at, updated_at
        ) VALUES (?, ?, ?, ?, ?, 'queued', ?, ?, ?, ?)
        ON CONFLICT(mode, cycle_id, aid, kind) DO UPDATE SET
          priority = MIN(scan_tasks.priority, excluded.priority),
          previous_profile_updated_at = COALESCE(excluded.previous_profile_updated_at, scan_tasks.previous_profile_updated_at),
          available_at = MIN(scan_tasks.available_at, excluded.available_at),
          state = CASE WHEN scan_tasks.state IN ('queued', 'leased') THEN scan_tasks.state ELSE 'queued' END,
          lease_owner = CASE WHEN scan_tasks.state = 'leased' THEN scan_tasks.lease_owner ELSE NULL END,
          leased_until = CASE WHEN scan_tasks.state = 'leased' THEN scan_tasks.leased_until ELSE NULL END,
          consecutive_errors = CASE WHEN scan_tasks.state IN ('queued', 'leased') THEN scan_tasks.consecutive_errors ELSE 0 END,
          updated_at = excluded.updated_at
      `).run(identity.mode, identity.cycleId, identity.aid, kind, priority,
        previousProfileUpdatedAt, readyAt, now, now);
      return toScanTask(db.prepare(`
        SELECT * FROM scan_tasks WHERE mode = ? AND cycle_id = ? AND aid = ? AND kind = ?
      `).get(identity.mode, identity.cycleId, identity.aid, kind));
    },
    async claimTasks({ mode, cycleId, actor, owner, limit, now = Date.now() }) {
      validateTaskIdentity({ mode, cycleId, aid: 1 });
      if (actor !== "helper" && actor !== "operator") throw new Error("invalid task actor");
      if (!owner.trim()) throw new Error("task lease owner is required");
      if (!Number.isInteger(limit) || limit < 1 || limit > 100) throw new Error("invalid task claim limit");
      const leasedUntil = now + 5 * 60_000;
      db.exec("BEGIN IMMEDIATE");
      try {
        const rows = db.prepare(`
          SELECT * FROM scan_tasks
          WHERE mode = ? AND cycle_id = ?
            AND available_at <= ?
            AND kind ${actor === "operator" ? "IN ('profile', 'linked_pvp', 'ban_check')" : "IN ('profile', 'linked_pvp')"}
            AND (state = 'queued' OR (state = 'leased' AND leased_until <= ?))
          ORDER BY priority ASC, available_at ASC, created_at ASC, id ASC
          LIMIT ?
        `).all(mode, cycleId, now, now, limit) as Record<string, unknown>[];
        const update = db.prepare(`
          UPDATE scan_tasks
          SET state = 'leased', lease_owner = ?, leased_until = ?, attempts = attempts + 1, updated_at = ?
          WHERE id = ?
            AND (state = 'queued' OR (state = 'leased' AND leased_until <= ?))
        `);
        const claimed: ScanTaskRecord[] = [];
        for (const row of rows) {
          const result = update.run(owner, leasedUntil, now, Number(row.id), now);
          if (Number(result.changes) === 1) {
            claimed.push(toScanTask(db.prepare("SELECT * FROM scan_tasks WHERE id = ?").get(Number(row.id))));
          }
        }
        db.exec("COMMIT");
        return claimed;
      } catch (error) {
        db.exec("ROLLBACK");
        throw error;
      }
    },
  });
}

export function identityObject(profile: SeasonalProfile): ProfileIdentity {
  return { mode: profile.mode, cycleId: profile.cycleId, aid: profile.aid };
}

let database: SqliteDatabase | null = null;

export async function getSeasonalStore(): Promise<SeasonalStore | null> {
  const { loadSeasonalCycleConfig } = await import("./config.ts");
  const configuredCycle = loadSeasonalCycleConfig();
  if (database) {
    if (configuredCycle) upsertSqliteSeasonCycle(database, configuredCycle);
    return createSqliteSeasonalStore(database);
  }
  try {
    const sqlite = (await import("node:sqlite" as string)) as { DatabaseSync: new (path: string) => SqliteDatabase };
    // A cold concurrent caller may have completed initialization during the import.
    if (database) {
      if (configuredCycle) upsertSqliteSeasonCycle(database, configuredCycle);
      return createSqliteSeasonalStore(database);
    }
    // Initialize before caching: a failed schema init must not leave a
    // half-initialized handle behind, or every later call would skip it and
    // fail on a missing table.
    const opened = new sqlite.DatabaseSync(process.env.PROGRESSION_SQLITE_PATH || process.env.PROGRESSION_DB_PATH || "/data/progression.db");
    try {
      const store = createSqliteSeasonalStore(opened);
      if (configuredCycle) upsertSqliteSeasonCycle(opened, configuredCycle);
      database = opened;
      return store;
    } catch (error) {
      try { opened.close(); } catch { /* already closed */ }
      throw error;
    }
  } catch (error) {
    console.warn("seasonal store: sqlite unavailable: " + (error as Error).message);
    return null;
  }
}
