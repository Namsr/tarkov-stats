import { resolve } from "node:path";
import { ComputeWorker } from "../compute-worker.ts";

type PublicationJob = {
  kind: "seasonal_achievement_baseline";
  args: [cycleId: string, generation: number, generatedAt: number];
};

const worker = new ComputeWorker<[PublicationJob], string | null>({
  name: "Seasonal achievement publication",
  entry: "scripts/compute-cohort-worker.mjs",
  executableForArgs: () => process.env.RUST_COHORT_BIN
    || resolve("rust/cohort-worker/target/release",
      `tarkov-cohort-worker${process.platform === "win32" ? ".exe" : ""}`),
  totalTimeoutMs: 350,
  maxPending: 4,
});

export async function readSeasonalAchievementBaselineProjection(
  cycleId: string,
  generation: number,
  generatedAt: number,
): Promise<string | null> {
  try {
    return await worker.compute({ kind: "seasonal_achievement_baseline", args: [cycleId, generation, generatedAt] });
  } catch {
    // Let the existing reader handle legacy storage and native availability.
    return null;
  }
}
