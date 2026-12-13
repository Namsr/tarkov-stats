import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { promisify } from "node:util";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/cache") {
      return { shortCircuit: true, url: pathToFileURL(resolve("tests/fixtures/next-cache-shim.mjs")).href };
    }
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    try { return nextResolve(specifier, context); } catch (error) {
      if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return nextResolve(`${specifier}.ts`, context);
      throw error;
    }
  },
});

const { buildPersistentProfileViewModel } = await import("../lib/player-profile-view.ts");
const { buildPersistentComparisonStats } = await import("../lib/profile-comparison.ts");

function render(input) {
  const process = promisify(execFile)(rustBackendBinary(), ["render-persistent-profile"], {
    timeout: 8000, encoding: "utf8", env: { PATH: "", NODE_ENV: "test" },
  });
  process.child.stdin.on("error", () => {});
  process.child.stdin.end(typeof input === "string" ? input : JSON.stringify(input));
  return process.then(({ stdout }) => JSON.parse(stdout));
}

const common = [
  { Id: "Raw", Progress: 0, PointsEarnedDuringSession: null, pointsEarnedDuringSession: 2, LastAccess: "1710000000" },
  { id: "lower", progress: 5.5, lastAccess: 1710000000111 },
  { Id: "forbidden-fallback", Progress: "3", progress: 50, LastAccess: 0, lastAccess: 1710 },
  { Id: "", id: "invalid" },
  null,
];
const stored = {
  nickname: "Намср", hoursPlayed: 0, totalRaids: 40, survivedRaids: 0,
  pmcRaids: 35, scavRaids: 5, pmcSurvivalRate: 42, survivalRate: 20,
  kdRatio: 10, pmcKdRatio: 0, totalKills: 99, killsPerRaid: 2.475, pmcKilledPmc: 0,
  deaths: 0, runThrough: 0, level: 32, experience: 30000, prestige: 1,
  achievementsCount: 2, longestWinStreak: 7,
  profileUpdatedAt: 1710000000, lastPlayedAt: 1710000000111, pvpStatsVersion: 1,
  achievementUnlocks: { zed: 1710000000, alpha: 1710000000111 },
  commonSkills: common, weaponMastery: [{ id: "AK", progress: 0 }, { id: "RP", progress: 6.5 }],
};
const raw = {
  achievements: { zed: 1710000000, alpha: "1710000000111", 3: 0, 1: 1710000033, "01": null },
  skills: { Common: [{ Id: "Fresh", Progress: 0, LastAccess: "0" }] },
  privateUnrelatedMarker: "must not appear in the model",
};

test("persistent PvP/PvE projection matches both TypeScript DTOs in a Node-free process", async () => {
  for (const mode of ["regular", "pve"]) {
    for (const variant of [
      {},
      { pvpStatsKnown: true, pmcKilledPmc: 48, pmcKdRatio: 2.5 },
      { pvpStatsKnown: false, pmcKdRatio: 9, pmcKilledPmc: 5 },
      { pvpStatsKnown: true, pvpStatsVersion: 0 },
      { pvpStatsKnown: true, pmcRaids: 0, regularRiskInputs: { survived: null } },
      { pvpStatsKnown: true, pmcKdRatio: "0", regularRiskInputs: { survived: 0 }, pmcKilledPmc: -1 },
    ]) {
      for (const profile of [null, raw, { ...raw, achievements: {}, skills: [] }]) {
        const input = {
          aid: 12345, mode, cycleId: "persistent",
          stats: { ...stored, ...variant }, profile, capturedAt: 1710000020,
          achievementIds: ["zed", "missing-timestamp", "alpha"],
          risk: { score: 0, tier: "low", available: true, mode: "invalid", cycleId: "old", factors: [] },
        };
        const expected = {
          comparisonStats: buildPersistentComparisonStats(input.stats),
          viewModel: buildPersistentProfileViewModel(input, input.risk),
        };
        const actual = await render(input);
        // JSON object properties whose TS value is undefined are omitted at the HTTP/CLI boundary.
        assert.deepEqual(actual, JSON.parse(JSON.stringify(expected)), JSON.stringify({ mode, variant, profile }));
        assert.ok(!JSON.stringify(actual).includes("privateUnrelatedMarker"));
      }
    }
  }
});

test("persistent portrait CLI rejects invalid input and supports null profile and risk", async () => {
  for (const input of [
    "{", { aid: 0, mode: "regular", cycleId: "persistent", stats: stored },
    { aid: 1, mode: "arena", cycleId: "persistent", stats: stored },
    { aid: 1, mode: "regular", cycleId: "../old", stats: stored },
    { aid: 1, mode: "pve", cycleId: "persistent", stats: {} },
  ]) {
    await assert.rejects(render(input), /invalid persistent profile portrait input/);
  }
  const input = { aid: 1, mode: "pve", cycleId: "persistent", stats: { nickname: "Legacy" } };
  const expected = {
    comparisonStats: buildPersistentComparisonStats(input.stats),
    viewModel: buildPersistentProfileViewModel(input),
  };
  assert.deepEqual(await render(input), JSON.parse(JSON.stringify(expected)));
});
