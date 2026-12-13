import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { LEADERBOARD_NATIVE_SCORE_VERSION } from "../lib/leaderboard/config.ts";
import { materializeCandidate } from "../lib/leaderboard/materialize.ts";

const binary = fileURLToPath(new URL(
  "../rust/cohort-worker/target/release/tarkov-leaderboard" + (process.platform === "win32" ? ".exe" : ""),
  import.meta.url,
));
const sorts = ["primary", "score", "kd", "killsPerMatch", "kills", "hours"];
const fields = ["killsWeight", "kdWeight", "killsPerMatchWeight", "smoothing",
  "referenceTotalKills", "referenceKillsPerMatch", "referenceDeathsPerMatch"];
export const MAX_NATIVE_ROWS = 200_000;

function nativeBackendEnv(mode) {
  switch (mode) {
    case "regular": return "LEADERBOARD_REGULAR_BACKEND";
    case "pve": return "LEADERBOARD_PVE_BACKEND";
    case "pvp-season": return "LEADERBOARD_SEASONAL_BACKEND";
    case "arena": return "LEADERBOARD_ARENA_BACKEND";
    default: return null;
  }
}

const arenaPrimaryKinds = { performance: 0, arp: 1, killsPerMatch: 2 };
function supportsPrimary(config) {
  return config.mode === "arena"
    ? Object.hasOwn(arenaPrimaryKinds, config.primaryMetric)
    : config.primaryMetric === "performance";
}

export function usesNativeLeaderboard(config) {
  const selector = nativeBackendEnv(config.mode);
  return selector != null && supportsPrimary(config) && process.env[selector] === "rust";
}

let verifiedBinary;
export function verifyNativeLeaderboardBinary() {
  const executable = process.env.LEADERBOARD_RUST_BIN || binary;
  if (verifiedBinary !== executable) {
    const result = spawnSync(executable, ["--score-version"], { encoding: "utf8", timeout: 3000, maxBuffer: 1024 });
    if (result.error || result.status !== 0 || result.stdout.trim() !== String(LEADERBOARD_NATIVE_SCORE_VERSION)) {
      throw new Error("Rust leaderboard batch failed: unsupported scorer version", { cause: result.error });
    }
    verifiedBinary = executable;
  }
  return executable;
}

/** Keeps the source snapshot and SQLite publication in the caller. */
export function nativeCandidates(rows, context, assignRanks) {
  const { config, formula } = context;
  if (nativeBackendEnv(config.mode) == null || !supportsPrimary(config) || rows.length > MAX_NATIVE_ROWS) {
    throw new Error("Unsupported Rust leaderboard batch");
  }
  if (rows.length === 0) return [];
  const arena = config.mode === "arena";
  const header = [arena ? 2 : 1, config.minimumSample, Number(assignRanks), ...fields.map((key) => formula?.[key])];
  if (arena) header.push(arenaPrimaryKinds[config.primaryMetric], Number(config.arpSourceConfirmed));
  const input = Buffer.allocUnsafe((header.length + rows.length * (arena ? 8 : 6)) * 8);
  let offset = 0;
  const write = (value) => { offset = input.writeDoubleLE(value ?? NaN, offset); };
  header.forEach(write);
  for (const row of rows) {
    write(row.aid);
    write(Number(row.activityAt != null && row.activityAt >= config.activityCutoffMs));
    write(row.matches); write(row.kills); write(row.deaths); write(row.hours);
    if (arena) { write(row.currentArp); write(row.bestArp); }
  }
  const stride = 8 + 4 * sorts.length;
  const result = spawnSync(verifyNativeLeaderboardBinary(), [], {
    input, maxBuffer: rows.length * stride + 64 * 1024, timeout: 120_000,
  });
  if (result.error || result.status !== 0 || result.stdout?.length !== rows.length * stride) {
    throw new Error("Rust leaderboard batch failed", { cause: result.error });
  }
  return {
    *[Symbol.iterator]() {
      for (let i = 0; i < rows.length; i++) {
        const at = i * stride;
        const score = result.stdout.readDoubleLE(at);
        if (!Number.isNaN(score) && (!Number.isFinite(score) || score < 0)) {
          throw new Error("Invalid score from Rust leaderboard batch");
        }
        const candidate = materializeCandidate(rows[i], context, Number.isNaN(score) ? null : score);
        if (assignRanks) {
          let count = 0;
          for (let j = 0; j < sorts.length; j++) {
            const ordinal = result.stdout.readUInt32LE(at + 8 + j * 4);
            const order = candidate.orders.find((entry) => entry.sort === sorts[j]);
            if (Boolean(order) !== (ordinal > 0) || ordinal > rows.length) {
              throw new Error("Rust leaderboard rank does not match candidate eligibility");
            }
            if (order) { order.ordinal = ordinal; count++; }
          }
          if (count !== candidate.orders.length) throw new Error("Unexpected native leaderboard sort");
        }
        yield candidate;
      }
    },
  };
}
