import { resolve } from "node:path";
import { ComputeWorker } from "./compute-worker.ts";
import type { PersistentPlayerIndexMode, PlayerIndexResult } from "@/lib/db";

type Query = string | readonly number[];
type IndexJob = { kind: "nickname_index" } &
  ({ mode: PersistentPlayerIndexMode; args: [Query] } | { mode: "seasonal"; args: [string, Query] });
type Mode = PersistentPlayerIndexMode | "seasonal";
type BatchResult = Partial<Record<Mode, PlayerIndexResult[] | null>>;
type BatchJob = { kind: "nickname_index_batch"; args: [Mode[], string | null, Query] };
const worker = new ComputeWorker<[IndexJob | BatchJob], PlayerIndexResult[] | BatchResult | null>({
  name: "Player nickname index",
  entry: "scripts/compute-cohort-worker.mjs",
  executableForArgs: () => process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
    `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`),
  totalTimeoutMs: 200,
  maxPending: 8,
});

async function read(job: IndexJob | BatchJob) {
  try {
    return await worker.compute(job);
  } catch {
    // Next retains cold schema initialization, legacy and unavailable replies.
    return null;
  }
}


export async function readNativeNicknameIndex(mode: PersistentPlayerIndexMode, query: Query) {
  const result = process.env.PLAYER_INDEX_BACKEND === "rust" ? await read({ kind: "nickname_index", mode, args: [query] }) : null;
  return Array.isArray(result) ? result : null;
}

export async function readNativeSeasonalIndex(cycleId: string, query: Query) {
  const result = process.env.SEASONAL_PLAYER_INDEX_BACKEND === "rust"
    ? await read({ kind: "nickname_index", mode: "seasonal", args: [cycleId, query] }) : null;
  return Array.isArray(result) ? result : null;
}


export async function readNativeIndexBatch(modes: readonly Mode[], cycleId: string | null, query: Query): Promise<BatchResult> {
  const enabled = modes.filter(mode => mode === "seasonal"
    ? process.env.SEASONAL_PLAYER_INDEX_BACKEND === "rust" : process.env.PLAYER_INDEX_BACKEND === "rust");
  if (enabled.length === 0) return {};
  const result = await read({ kind: "nickname_index_batch", args: [enabled, cycleId, query] });
  return result && !Array.isArray(result) ? result : {};
}
