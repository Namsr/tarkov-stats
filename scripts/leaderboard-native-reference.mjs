import { spawn } from "node:child_process";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { verifyNativeLeaderboardBinary } from "./leaderboard-native.mjs";

const rowBytes = 4 * 8;
const outputBytes = 3 * 8;

function* referenceBatches(rows, activityCutoffMs) {
  let batch = Buffer.allocUnsafe(1024 * rowBytes);
  let offset = 0;
  for (const row of rows) {
    offset = batch.writeDoubleLE(Number(row.activityAt != null && row.activityAt >= activityCutoffMs), offset);
    for (const value of [row.matches, row.kills, row.deaths]) offset = batch.writeDoubleLE(value ?? NaN, offset);
    if (offset === batch.length) {
      yield batch;
      batch = Buffer.allocUnsafe(batch.length);
      offset = 0;
    }
  }
  if (offset > 0) yield batch.subarray(0, offset);
}

export async function nativeLeaderboardReference(rows, activityCutoffMs) {
  const child = spawn(verifyNativeLeaderboardBinary(), ["--reference-formula"], {
    stdio: ["pipe", "pipe", "ignore"], windowsHide: true, signal: AbortSignal.timeout(120_000),
  });
  const result = Buffer.alloc(outputBytes);
  let bytes = 0;
  child.stdout.on("data", (chunk) => {
    if (bytes + chunk.length <= outputBytes) chunk.copy(result, bytes);
    bytes += chunk.length;
    if (bytes > outputBytes) child.kill();
  });
  const complete = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", (code) => {
      if (code !== 0 || bytes !== outputBytes) reject(new Error("Rust leaderboard reference response invalid"));
      else resolve();
    });
  });
  try {
    await Promise.all([pipeline(Readable.from(referenceBatches(rows, activityCutoffMs)), child.stdin), complete]);
  } catch (error) {
    child.kill();
    throw new Error("Rust leaderboard reference calculation failed", { cause: error });
  }
  const [referenceTotalKills, referenceKillsPerMatch, referenceDeathsPerMatch] =
    [0, 8, 16].map((offset) => result.readDoubleLE(offset));
  const values = [referenceTotalKills, referenceKillsPerMatch, referenceDeathsPerMatch];
  if (values.every(Number.isNaN)) return null;
  if (!values.every((value) => value > 0 && Number.isFinite(value))) throw new Error("Invalid Rust leaderboard reference");
  return { killsWeight: 0.4, kdWeight: 0.3, killsPerMatchWeight: 0.3, smoothing: 20,
    referenceTotalKills, referenceKillsPerMatch, referenceDeathsPerMatch };
}
