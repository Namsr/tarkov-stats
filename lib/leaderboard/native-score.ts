import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import type { LeaderboardScopeConfig } from "./config.ts";
import type { LeaderboardSourceRow } from "./materialize.ts";
import type { PerformanceFormula } from "./ranking.ts";

type Score = (...values: number[]) => number;
let cached: { path: string; load: Promise<Score> } | undefined;

function scorer(): Promise<Score> {
  const path = process.env.LEADERBOARD_RUST_WASM_PATH ||
    resolve("rust/leaderboard-wasm/target/wasm32-unknown-unknown/release/tarkov_leaderboard_wasm.wasm");
  if (cached?.path === path) return cached.load;
  const load = readFile(path).then(async (bytes) => {
    const { instance } = await WebAssembly.instantiate(new Uint8Array(bytes));
    const score = instance.exports.leaderboard_score_v1;
    if (typeof score !== "function") throw new Error("Rust leaderboard scorer version mismatch");
    return score as Score;
  }).catch((error) => {
    if (cached?.load === load) cached = undefined;
    throw error;
  });
  cached = { path, load };
  return load;
}

export async function nativeLeaderboardScore(row: LeaderboardSourceRow, config: LeaderboardScopeConfig,
  formula: PerformanceFormula | null): Promise<number | null> {
  if (formula == null || row.activityAt == null || row.activityAt < config.activityCutoffMs) return null;
  const score = (await scorer())(formula.killsWeight, formula.kdWeight, formula.killsPerMatchWeight, formula.smoothing,
    formula.referenceTotalKills, formula.referenceKillsPerMatch, formula.referenceDeathsPerMatch, config.minimumSample,
    row.matches ?? NaN, row.kills ?? NaN, row.deaths ?? NaN, row.hours ?? NaN);
  if (Number.isNaN(score)) return null;
  if (!Number.isFinite(score) || score < 0) throw new Error("Invalid Rust leaderboard score");
  return score;
}
