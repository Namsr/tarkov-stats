/* eslint-disable @typescript-eslint/no-explicit-any -- node:sqlite is loaded dynamically because the project's Node types predate it. */
import { loadSeasonalCycleConfig } from "../seasonal/config.ts";
import type { LeaderboardSort } from "@/types/leaderboard";
import { ARENA_LEADERBOARD_MODES, LEADERBOARD_NATIVE_SCORE_VERSION, leaderboardActivityCutoff, leaderboardScope, type LeaderboardScopeConfig } from "./config.ts";
import { materializeCandidate, type MaterializedCandidate } from "./materialize.ts";
import { nativeLeaderboardScore } from "./native-score.ts";
import { leaderboardPublicationsEnabled, openLeaderboardDatabase } from "./publication.ts";
import { createLeaderboardReader } from "./service.ts";
import { leaderboardSourceRows } from "./source.ts";
import { LEADERBOARD_METRIC_VERSION } from "./ranking.ts";

const sourceDatabases = new Map<string, any>();

async function openSourceDatabase(config: LeaderboardScopeConfig): Promise<any> {
  const path = config.mode === "pvp-season"
    ? process.env.PROGRESSION_SQLITE_PATH || process.env.PROGRESSION_DB_PATH || "/data/progression.db"
    : process.env.SQLITE_PATH || "/data/players.db";
  const cached = sourceDatabases.get(path);
  if (cached) return cached;
  const sqlite = await import("node:sqlite" as string);
  const existing = sourceDatabases.get(path);
  if (existing) return existing;
  // Attach before caching, so a failed ATTACH closes the handle it opened instead
  // of leaking one per call: the cache stays empty, so every later call reopens.
  const opened = new sqlite.DatabaseSync(path, { readOnly: true });
  try {
    if (config.mode === "pvp-season") opened.prepare("ATTACH DATABASE ? AS players_db")
      .run(process.env.SQLITE_PATH || "/data/players.db");
  } catch (error) {
    try { opened.close(); } catch { /* already closed */ }
    throw error;
  }
  sourceDatabases.set(path, opened);
  return opened;
}

// Resolve archived reads separately so materialization still only sees the active scope.
export async function archivedLeaderboardScope(params: URLSearchParams): Promise<LeaderboardScopeConfig | null> {
  const id = params.get("cycle");
  if (params.get("mode") !== "pvp-season" || !id || !/^[a-z0-9][a-z0-9._-]{0,63}$/i.test(id)) return null;
  const active = leaderboardScope("pvp-season", null);
  if (!active || active.cycleId === id) return null;
  const current = loadSeasonalCycleConfig();
  if (!current?.enabled || current.startsAt > Date.now() || id === "persistent") return null;
  try {
    const db = await openSourceDatabase(active);
    const row = db.prepare(`SELECT starts_at FROM season_cycles WHERE mode='seasonal' AND cycle_id=?
      AND enabled=1 AND starts_at < ? AND (ends_at IS NULL OR ends_at > starts_at)`).get(id, current.startsAt);
    if (!row) return null;
    return {
      ...active, scope: "seasonal:" + id, cycleId: id,
      activityCutoffMs: Math.max(leaderboardActivityCutoff(), row.starts_at),
    };
  } catch {
    // Older stores may lack the catalog. Keep the requested cycle unrecognized.
    return null;
  }
}

async function attachExclusions(db: any, includeSeasonal: boolean): Promise<void> {
  const attached = db.prepare("PRAGMA database_list").all().some((row: any) => row.name === "players_db");
  if (!attached) db.prepare("ATTACH DATABASE ? AS players_db").run(process.env.SQLITE_PATH || "/data/players.db");
  const progressionAttached = db.prepare("PRAGMA database_list").all().some((row: any) => row.name === "progression_db");
  if (includeSeasonal && !progressionAttached) db.prepare("ATTACH DATABASE ? AS progression_db")
    .run(process.env.PROGRESSION_SQLITE_PATH || process.env.PROGRESSION_DB_PATH || "/data/progression.db");
}

export async function leaderboardRuntime(config?: LeaderboardScopeConfig): Promise<{
  reader: ReturnType<typeof createLeaderboardReader>;
} | null> {
  if (!leaderboardPublicationsEnabled()) return null;
  try {
    const publication = await openLeaderboardDatabase();
    await attachExclusions(publication, config?.mode === "pvp-season");
    const reader = createLeaderboardReader(publication);
    return { reader };
  } catch (error) {
    console.warn("leaderboard runtime unavailable: " + (error instanceof Error ? error.message : String(error)));
    return null;
  }
}

export async function prepareLeaderboardCandidate(
  reader: ReturnType<typeof createLeaderboardReader>,
  config: LeaderboardScopeConfig,
  aid: number,
): Promise<{ generation: number; generatedAt: number; candidate: MaterializedCandidate | null } | null> {
  const snap = reader.snapshot(config);
  if (!snap) return null;
  // Never insert a fresh score into an order published with a different formula.
  if (snap.params.metricVersion !== LEADERBOARD_METRIC_VERSION) {
    return { generation: snap.generation, generatedAt: snap.generatedAt, candidate: null };
  }
  const source = await openSourceDatabase(config);
  // Close the SQLite iterator after one row to release the cached connection's read snapshot.
  const [row] = leaderboardSourceRows(source, config, aid);
  const publication = { generation: snap.generation, generatedAt: snap.generatedAt };
  if (!row) return { ...publication, candidate: null };
  const formula = snap.params.formula ?? null;
  if (snap.params.backend === "rust") {
    if (reader.publishedSourceMatches(config, snap, row)) return { ...publication, candidate: null };
    if (snap.params.nativeScoreVersion !== LEADERBOARD_NATIVE_SCORE_VERSION) {
      throw new Error("Rust leaderboard publication needs a scorer-version rebuild");
    }
    const score = await nativeLeaderboardScore(row, config, formula);
    return { ...publication, candidate: materializeCandidate(row, { config, formula }, score) };
  }
  return { ...publication, candidate: materializeCandidate(row, { config, formula }) };
}

export function parseLeaderboardRequest(searchParams: URLSearchParams, archive?: LeaderboardScopeConfig | null): {
  config: LeaderboardScopeConfig;
  sort: LeaderboardSort;
  direction: "asc" | "desc";
  aid: number | null;
  limit: number;
} {
  const mode = searchParams.get("mode") ?? "regular";
  if (mode !== "regular" && mode !== "pve" && mode !== "arena" && mode !== "pvp-season") throw new Error("invalid mode");
  const arenaModeRaw = searchParams.get("arenaMode") ?? (mode === "arena" ? "blastGang" : null);
  const arenaMode = mode === "arena" ? ARENA_LEADERBOARD_MODES.find((entry) => entry === arenaModeRaw) ?? null : null;
  if ((mode === "arena") !== (arenaMode != null)) throw new Error("arenaMode is required only for Arena");
  const arenaPeriod = searchParams.get("arenaPeriod");
  if (arenaPeriod != null && (mode !== "arena" || (arenaPeriod !== "before-pve" && arenaPeriod !== "after-pve"))) {
    throw new Error("invalid arena period");
  }
  const config = (mode === "pvp-season" && archive) || leaderboardScope(mode, arenaMode, arenaPeriod ?? undefined);
  if (!config) throw new Error("unsupported leaderboard scope");
  const cycle = searchParams.get("cycle");
  if (cycle != null && !/^[a-z0-9][a-z0-9._-]{0,63}$/i.test(cycle)) throw new Error("invalid cycle");
  if (mode === "pvp-season" ? cycle != null && cycle !== config.cycleId : cycle != null) {
    throw new Error("cycle does not match the active leaderboard");
  }
  const sort = searchParams.get("sort") ?? "primary";
  if (sort !== "primary" && sort !== "score" && sort !== "kd" && sort !== "killsPerMatch" && sort !== "kills" && sort !== "hours") {
    throw new Error("invalid sort");
  }
  const aidRaw = searchParams.get("aid");
  if (aidRaw != null && !/^[1-9]\d*$/.test(aidRaw)) throw new Error("invalid aid");
  const aid = aidRaw == null ? null : Number(aidRaw);
  if (aid != null && !Number.isSafeInteger(aid)) throw new Error("invalid aid");
  const direction = searchParams.get("dir") ?? "desc";
  if (direction !== "asc" && direction !== "desc") throw new Error("invalid direction");
  const limitRaw = searchParams.get("limit");
  const limit = limitRaw == null ? (aid == null ? 500 : 100) : Number(limitRaw);
  if ((limitRaw != null && !/^[1-9]\d*$/.test(limitRaw)) || !Number.isSafeInteger(limit) || limit > 500) throw new Error("invalid limit");
  return { config, sort, aid, direction, limit };
}

export function resetLeaderboardRuntimeForTests(): void {
  for (const db of sourceDatabases.values()) db.close?.();
  sourceDatabases.clear();
}
