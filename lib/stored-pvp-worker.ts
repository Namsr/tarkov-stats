import { resolve } from "node:path";
import { ComputeWorker } from "./compute-worker.ts";
import type { ProgressionSnapshot } from "@/lib/progression-db";

type SnapshotJob = { kind: "stored_pvp_snapshot"; args: [number] };
const worker = new ComputeWorker<[SnapshotJob], ProgressionSnapshot | null>({
  name: "Stored PvP profile",
  entry: "scripts/compute-cohort-worker.mjs",
  executableForArgs: () => process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
    `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`),
  totalTimeoutMs: 180,
  maxPending: 8,
});

export async function readNativeStoredPvpSnapshot(aid: number) {
  if (process.env.STORED_PVP_PROFILE_BACKEND !== "rust") return null;
  try {
    return await worker.compute({ kind: "stored_pvp_snapshot", args: [aid] });
  } catch {
    // All compatibility, refresh and write behavior still belongs to Next.
    return null;
  }
}
