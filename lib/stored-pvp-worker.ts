import { resolve } from "node:path";
import { ComputeWorker } from "./compute-worker.ts";
import type { ProgressionSnapshot } from "@/lib/progression-db";

type SnapshotJob = { kind: "stored_pvp_snapshot_v2"; args: [number] };
const worker = new ComputeWorker<[SnapshotJob], ProgressionSnapshot | null>({
  name: "Stored PvP profile",
  entry: "scripts/compute-cohort-worker.mjs",
  executableForArgs: () => process.env.RUST_COHORT_BIN || resolve("rust/cohort-worker/target/release",
    `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`),
  totalTimeoutMs: 180,
  maxPending: 8,
  maxNativeReplyBytes: 9 * 1024 * 1024 + 1024,
});

export async function readNativeStoredPvpSnapshot(aid: number) {
  // v1 returned null on corruption and large frames. Only v2 guarantees
  // that null means no row and all other failures reject.
  const snapshot = await worker.compute({ kind: "stored_pvp_snapshot_v2", args: [aid] });
  if (snapshot !== null && (snapshot?.aid !== aid || snapshot.mode !== "regular")) {
    throw new Error("Stored PvP snapshot identity mismatch");
  }
  return snapshot;
}
