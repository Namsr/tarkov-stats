import { resolve } from "node:path";
import { ComputeWorker } from "./compute-worker.ts";
import type { PersistentPlayerIndexMode, PlayerIndexResult } from "@/lib/db";

type IndexJob = { kind: "nickname_index"; mode: PersistentPlayerIndexMode; args: [string | readonly number[]] };
const worker = new ComputeWorker<[IndexJob], PlayerIndexResult[] | null>({
  name: "Player nickname index",
  entry: "scripts/compute-cohort-worker.mjs",
  executableForArgs: () => process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
    `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`),
  totalTimeoutMs: 200,
  maxPending: 8,
});

export async function readNativeNicknameIndex(mode: PersistentPlayerIndexMode, query: string | readonly number[]) {
  if (process.env.PLAYER_INDEX_BACKEND !== "rust") return null;
  try {
    return await worker.compute({ kind: "nickname_index", mode, args: [query] });
  } catch {
    // Next retains cold schema initialization, legacy and unavailable replies.
    return null;
  }
}
