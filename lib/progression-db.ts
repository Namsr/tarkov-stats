import type { DatabaseSync } from "node:sqlite";
import type { PlayerSnapshotInput } from "@/lib/ban-db";
import { initializeSeasonalSchema } from "@/lib/seasonal/storage";
import {
  materializePersistentProgression,
  PERSISTENT_CYCLE_ID,
  type PersistentProgressionMode,
} from "@/lib/regular-progression";
import { raidBucket } from "@/lib/seasonal/progression";
import { readNativeStoredPvpSnapshot } from "./stored-pvp-worker.ts";
import { retrySqliteStore } from "./sqlite-busy-retry.ts";
import { decodeStorageJson, encodeStorageJsonForWrite } from "./storage-json.ts";
export { seedPveProgressionBaselines, type PveProgressionSeedResult } from "./pve-progression-seed-core.ts";

export type SnapshotStatus = "baseline" | "progression" | "reset" | "schema_anomaly" | "duplicate" | "stale" | "banned";

export interface ProgressionDelta {
  elapsedMs: number;
  changes: Record<string, number>;
}

export interface CaptureSnapshotResult {
  inserted: boolean;
  status: SnapshotStatus;
  previousUpdatedAt: number | null;
  currentUpdatedAt: number;
  /** Null for the first snapshot, a duplicate/stale payload, or a wipe/reset. */
  delta: ProgressionDelta | null;
  resetFields: string[];
}

export interface ProgressionSnapshot {
  id: number;
  mode: PersistentProgressionMode;
  aid: number;
  upstreamUpdatedAt: number;
  capturedAt: number;
  seriesId: number;
  stats: PlayerSnapshotInput["stats"];
  achievementIds: string[];
}

export interface ProgressionStore {
  recordSnapshot(input: PlayerSnapshotInput): Promise<CaptureSnapshotResult>;
  latest(aid: number): Promise<ProgressionSnapshot | null>;
  history(aid: number): Promise<ProgressionSnapshot[]>;
}

const INSERT_SQL = `
INSERT INTO progression_snapshots (
  mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at, local_date,
  series_id, nickname, side, prestige, level,
  experience, hours, total_raids, pmc_raids, scav_raids, survived, deaths, pmc_deaths,
  total_kills, killed_pmc, run_through, longest_win_streak, achv_count, achievements, stats_json
) VALUES (${Array.from({ length: 27 }, () => "?").join(", ")})`;

const CUMULATIVE_FIELDS = [
  "experience", "hoursPlayed", "totalRaids", "pmcRaids", "scavRaids", "survivedRaids",
  "deaths", "pmcDeaths", "totalKills", "killedPmc", "runThrough", "achievementsCount",
] as const;

function validate(input: PlayerSnapshotInput) {
  if (!Number.isSafeInteger(input.aid) || input.aid <= 0) throw new Error("invalid aid");
  if (!Number.isFinite(input.upstreamUpdatedAt) || input.upstreamUpdatedAt <= 0) {
    throw new Error("upstreamUpdatedAt must be a positive timestamp");
  }
}

function args(
  input: PlayerSnapshotInput,
  mode: PersistentProgressionMode,
  seriesId: number,
): unknown[] {
  const s = input.stats;
  return [
    mode, PERSISTENT_CYCLE_ID, input.aid, input.upstreamUpdatedAt,
    input.upstreamUpdatedAt, input.capturedAt,
    new Date(input.upstreamUpdatedAt).toISOString().slice(0, 10), seriesId, s.nickname ?? null, s.side ?? null,
    s.prestige ?? null, s.level ?? null, s.experience, s.hoursPlayed ?? null, s.totalRaids ?? null, s.pmcRaids,
    s.scavRaids, s.survivedRaids ?? null, s.deaths ?? null, s.pmcDeaths, s.totalKills ?? null, s.killedPmc,
    s.runThrough ?? null, s.longestWinStreak ?? null, s.achievementsCount ?? null,
    JSON.stringify(input.achievementIds), encodeStorageJsonForWrite(s),
  ];
}

interface SnapshotRow {
  id: number;
  mode: string;
  aid: number;
  upstream_updated_at: number;
  captured_at: number;
  series_id: number;
  achievements: string;
  stats_json: string;
  profile_updated_at?: number;
  local_date?: string;
  nickname?: string;
}

function toSnapshot(row: SnapshotRow | undefined): ProgressionSnapshot | null {
  if (!row) return null;
  try {
    const stats = decodeStorageJson(row.stats_json) as unknown;
    const achievementIds = JSON.parse(row.achievements) as unknown;
    if (!stats || typeof stats !== "object" || Array.isArray(stats) ||
      !Array.isArray(achievementIds) || !achievementIds.every((id) => typeof id === "string")) {
      throw new Error("invalid snapshot JSON structure");
    }
    for (const field of [...CUMULATIVE_FIELDS, "pmcSurvived", "pmcKills"]) {
      const value = (stats as Record<string, unknown>)[field];
      if (value != null && (typeof value !== "number" || !Number.isFinite(value) || value < 0)) {
        throw new Error(`invalid snapshot counter ${field}`);
      }
    }
    return {
      id: Number(row.id),
      mode: String(row.mode) as PersistentProgressionMode,
      aid: Number(row.aid),
      upstreamUpdatedAt: Number(row.upstream_updated_at),
      capturedAt: Number(row.captured_at),
      seriesId: Number(row.series_id),
      stats: stats as PlayerSnapshotInput["stats"],
      achievementIds,
    };
  } catch (error) {
    console.warn(`progression store: skipping corrupt snapshot id=${row.id} aid=${row.aid}`, error);
    return null;
  }
}

function latestSnapshot(
  db: DatabaseSync,
  mode: PersistentProgressionMode,
  aid: number,
  { requireIdentityIndex = false } = {},
): ProgressionSnapshot | null {
  // Persistent captures keep profile/upstream versions equal. A page requires
  // the identity index so a partial schema cannot make it sort raw history.
  const indexedBy = requireIdentityIndex ? " INDEXED BY idx_progression_snapshots_identity_time" : "";
  const rows = db.prepare(
    `SELECT * FROM progression_snapshots${indexedBy} WHERE mode = ? AND cycle_id = ? AND aid = ? ORDER BY profile_updated_at DESC`,
  ).iterate(mode, PERSISTENT_CYCLE_ID, aid) as Iterable<SnapshotRow>;
  for (const row of rows) {
    const snapshot = toSnapshot(row);
    if (snapshot) return snapshot;
  }
  return null;
}

function compare(previous: ProgressionSnapshot, input: PlayerSnapshotInput) {
  const changes: Record<string, number> = {};
  const resetFields: string[] = [];
  for (const field of CUMULATIVE_FIELDS) {
    const before = Number(previous.stats[field] ?? 0);
    const after = Number(input.stats[field] ?? 0);
    changes[field] = after - before;
    if (after < before) resetFields.push(field);
  }
  return {
    changes,
    resetFields,
    delta: resetFields.length
      ? null
      : { elapsedMs: input.upstreamUpdatedAt - previous.upstreamUpdatedAt, changes },
  };
}

function progressionDatabasePath(): string {
  return process.env.PROGRESSION_SQLITE_PATH || process.env.PROGRESSION_DB_PATH || "/data/progression.db";
}

/** Only fetch the four visible metrics, without initializing storage on a page request. */
export async function readSeasonalOverview(aid: number, cycleId: string) {
  let db: DatabaseSync | undefined;
  try {
    const { DatabaseSync } = await import("node:sqlite");
    db = new DatabaseSync(progressionDatabasePath(), { readOnly: true, timeout: 0 });
    const row = db.prepare(`SELECT nickname, lifetime_pvp_hours AS hoursPlayed, pmc_raids AS pmcRaids,
      1.0 * killed_pmc / NULLIF(pmc_deaths, 0) AS pmcKdRatio,
      100.0 * pmc_survived / NULLIF(pmc_raids, 0) AS pmcSurvivalRate
      FROM player_profiles WHERE mode = 'seasonal' AND cycle_id = ? AND aid = ?`).get(cycleId, aid);
    return row as unknown as import("./regular-profile-overview").RegularProfileOverview | undefined;
  } catch {
    return undefined;
  } finally {
    db?.close();
  }
}

/** Optional first-render data from an already initialized database. */
export async function readLatestRegularSnapshot(aid: number, mode: PersistentProgressionMode = "regular"): Promise<ProgressionSnapshot | null> {
  if (mode === "regular" && process.env.STORED_PVP_PROFILE_BACKEND === "rust") {
    return readNativeStoredPvpSnapshot(aid).catch(() => null);
  }
  let db: DatabaseSync | undefined;
  try {
    const { DatabaseSync } = await import("node:sqlite");
    db = new DatabaseSync(progressionDatabasePath(), { readOnly: true, timeout: 0 });
    return latestSnapshot(db, mode, aid, { requireIdentityIndex: true });
  } catch {
    return null;
  } finally {
    db?.close();
  }
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
let sqliteDb: any = null;
let warned = false;

// Operator progression uses SQLite when the Node SQLite runtime is available.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
async function getSqliteDb(): Promise<any | null> {
  if (sqliteDb) return sqliteDb;
  try {
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const sqlite = (await import("node:sqlite" as string)) as any;
    const db = new sqlite.DatabaseSync(progressionDatabasePath());
    db.exec("PRAGMA busy_timeout = 250");
    // Initialize before caching, so a failed schema init cannot leave a
    // half-initialized handle behind: the cache stays empty, every later request
    // would reopen one, and each of those would leak a descriptor.
    try {
      initializeSeasonalSchema(db);
    } catch (error) {
      try { db.close(); } catch { /* already closed */ }
      throw error;
    }
    sqliteDb = db;
    return db;
  } catch (error) {
    if (!warned) {
      warned = true;
      console.warn("progression store: sqlite unavailable: " + (error as Error).message);
    }
    return null;
  }
}

export function createSqliteProgressionStore(
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  db: any,
  mode: PersistentProgressionMode = "regular",
): ProgressionStore {
  db.exec("PRAGMA busy_timeout = 250");
  initializeSeasonalSchema(db);
  return retrySqliteStore<ProgressionStore>({
    async recordSnapshot(input) {
      validate(input);
      const previousRow = db.prepare(
        "SELECT * FROM progression_snapshots WHERE mode = ? AND cycle_id = ? AND aid = ? ORDER BY upstream_updated_at DESC LIMIT 1"
      ).get(mode, PERSISTENT_CYCLE_ID, input.aid) as SnapshotRow | undefined;
      const previous = toSnapshot(previousRow);
      const previousUpdatedAt = previousRow ? Number(previousRow.upstream_updated_at) : null;
      if (previousRow && input.upstreamUpdatedAt === previousUpdatedAt) {
        const value = (metric: number | undefined) => typeof metric === "number" && Number.isFinite(metric) ? metric : null;
        const updateSnapshot = (id: number) => db.prepare(`UPDATE progression_snapshots SET
          stats_json = ?, achievements = ?, captured_at = ?, level=COALESCE(?,level),
          prestige=COALESCE(?,prestige), longest_win_streak=COALESCE(?,longest_win_streak)
          WHERE id = ?`).run(encodeStorageJsonForWrite(input.stats), JSON.stringify(input.achievementIds),
          input.capturedAt, value(input.stats.level), value(input.stats.prestige), value(input.stats.longestWinStreak), id);
        if (!previous) {
          // The row still owns its version even when its JSON cannot be read.
          // Repair it in place and rebuild its intervals in one transaction.
          db.exec("SAVEPOINT repair_persistent_snapshot");
          try {
            updateSnapshot(previousRow.id);
            materializePersistentProgression(db, mode, input.aid, { refreshAggregates: false });
            db.exec("RELEASE repair_persistent_snapshot");
          } catch (error) {
            db.exec("ROLLBACK TO repair_persistent_snapshot");
            db.exec("RELEASE repair_persistent_snapshot");
            throw error;
          }
          return {
            inserted: false, status: "duplicate", previousUpdatedAt,
            currentUpdatedAt: input.upstreamUpdatedAt, delta: null, resetFields: [],
          };
        }
        // Older excluded accounts may have snapshots but no personal timeline profile.
        if (!db.prepare("SELECT 1 FROM player_profiles WHERE mode = ? AND cycle_id = ? AND aid = ?")
          .get(mode, PERSISTENT_CYCLE_ID, input.aid)) {
          materializePersistentProgression(db, mode, input.aid, { refreshAggregates: false });
        }
        const previousParser = Number(previous.stats.pvpStatsParserVersion) || 0;
        const incomingParser = Number(input.stats.pvpStatsParserVersion) || 0;
        if (incomingParser > previousParser) {
          updateSnapshot(previous.id);
        }
        return {
          inserted: false, status: "duplicate", previousUpdatedAt: previous.upstreamUpdatedAt,
          currentUpdatedAt: input.upstreamUpdatedAt, delta: null, resetFields: [],
        };
      }
      if (previousUpdatedAt !== null && input.upstreamUpdatedAt < previousUpdatedAt) {
        return {
          inserted: false, status: "stale", previousUpdatedAt,
          currentUpdatedAt: input.upstreamUpdatedAt, delta: null, resetFields: [],
        };
      }

      const comparison = previous ? compare(previous, input) : null;
      const isReset = Boolean(
        comparison?.resetFields.includes("experience") &&
        comparison.resetFields.includes("pmcRaids")
      );
      const isAnomaly = Boolean(comparison?.resetFields.length) && !isReset;
      const seriesId = previous ? previous.seriesId + (isReset ? 1 : 0) : previousRow ? Number(previousRow.series_id) + 1 : 1;
      db.exec("SAVEPOINT record_persistent_snapshot");
      try {
        db.prepare(INSERT_SQL).run(...args(input, mode, seriesId));
        const targetBucket = raidBucket(input.stats.pmcRaids);
        materializePersistentProgression(db, mode, input.aid, { targetBucket, refreshAggregates: false });
        db.exec("RELEASE record_persistent_snapshot");
      } catch (error) {
        db.exec("ROLLBACK TO record_persistent_snapshot");
        db.exec("RELEASE record_persistent_snapshot");
        throw error;
      }
      return {
        inserted: true,
        status: previous ? (isReset ? "reset" : isAnomaly ? "schema_anomaly" : "progression") : previousRow ? "schema_anomaly" : "baseline",
        previousUpdatedAt,
        currentUpdatedAt: input.upstreamUpdatedAt,
        delta: comparison?.delta ?? null,
        resetFields: comparison?.resetFields ?? [],
      };
    },
    async latest(aid) {
      return latestSnapshot(db, mode, aid);
    },
    async history(aid) {
      const rows = db.prepare(
        "SELECT * FROM progression_snapshots WHERE mode = ? AND cycle_id = ? AND aid = ? ORDER BY upstream_updated_at ASC"
      ).all(mode, PERSISTENT_CYCLE_ID, aid) as SnapshotRow[];
      return rows.map((row) => toSnapshot(row)).filter((row): row is ProgressionSnapshot => row != null);
    },
  });
}

export async function getProgressionStore(
  mode: PersistentProgressionMode = "regular",
): Promise<ProgressionStore | null> {
  const db = await getSqliteDb();
  return db ? createSqliteProgressionStore(db, mode) : null;
}

export async function captureSnapshot(
  input: PlayerSnapshotInput,
  mode: PersistentProgressionMode = "regular",
): Promise<CaptureSnapshotResult> {
  const store = await getProgressionStore(mode);
  if (!store) throw new Error("progression store unavailable");
  return store.recordSnapshot(input);
}
