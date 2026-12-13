import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import test from "node:test";
import { promisify } from "node:util";
import { hasValidRiskInputs, scoreCheater, scoreSeasonalCheater, EVENT_ACHIEVEMENT_IDS } from "../lib/cheater-score.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function run(input) {
  const process = promisify(execFile)(rustBackendBinary(), ["score-nonregular-risk"], {
    timeout: 8000, encoding: "utf8", env: { PATH: "", NODE_ENV: "test" },
  });
  process.child.stdin.on("error", () => {});
  process.child.stdin.end(typeof input === "string" ? input : JSON.stringify(input));
  return process.then(({ stdout }) => JSON.parse(stdout));
}
const event = [...EVENT_ACHIEVEMENT_IDS][3];
const baseline = (n, index) => {
  const row = (mean, std) => ({ n: index % 7 === 0 ? 29 : n, mean, std: index % 5 === 0 ? 0 : std });
  return { n, metrics: { pmc_survival_rate: row(35, 3.5), pmc_kd_ratio: row(1.5, 0.3),
    pmc_kills_per_raid: row(2.5, 0.44), longest_win_streak: row(8, 2), prestige: row(2, 0.43) } };
};
const stats = (i) => ({
  hoursPlayed: i % 7 === 0 ? 0 : (i * 333) % 5000 + 1,
  pmcRaids: i % 11 === 0 ? 0 : (i * 367) % 1200 + 1,
  pmcSurvivalRate: (i * 3.07) % 100,
  pmcKdRatio: i % 9 === 0 ? null : i % 8 === 0 ? -1 : (i * 1.37) % 10,
  pmcKillsPerRaid: (i * 1.17) % 17,
  longestWinStreak: (i * 7) % 56,
  prestige: i % 6,
  pvpStatsKnown: i % 13 !== 0,
});
const a = (i, mode) => ({
  ownedIds: ["regular-award", "seasonal-award", event],
  seasonal: mode === "seasonal",
  playerUnlockDays: { "seasonal-award": i % 18 },
  stats: [
    { id: event, owners: 100, samplePct: 0, meanHours: 7000, earlyHours: 1000, eligibleN: 1200, unlockDayP20: 24 },
    { id: "ignored", owners: 100, samplePct: 0, meanHours: 3000, earlyHours: 600, eligibleN: 900, unlockDayP20: 50 },
    { id: "regular-award", owners: 30, samplePct: (i * 3.5) % 31, meanHours: 4500, earlyHours: 940, eligibleN: 120, unlockDayP20: 30 },
    { id: "seasonal-award", owners: i % 4 === 0 ? 9 : 60, samplePct: (i * 1.3) % 38,
      meanHours: 0, earlyHours: 0, eligibleN: i % 3 ? 100 : 22, unlockDayP20: i % 12 ? 15 : null },
  ],
});

function compare(actual, expected) {
  assert.deepEqual({ ...actual, factors: undefined }, { ...expected, factors: undefined });
  assert.equal(actual.factors.length, expected.factors.length);
  for (const [index, picked] of expected.factors.entries()) {
    const returned = actual.factors[index];
    assert.deepEqual(Object.keys(returned).sort(), Object.keys(picked).sort());
    for (const [key, value] of Object.entries(picked)) {
      if (typeof value !== "number") assert.equal(returned[key], value, key);
      else {
        assert.equal(typeof returned[key], "number", key);
        assert.ok(Math.abs(returned[key] - value) < 1e-12, `${key}: ${returned[key]} / ${value}`);
      }
    }
  }
}

test("native PvE/Seasonal risk preserves TypeScript service gates and full evidence", async () => {
  for (const mode of ["pve", "seasonal"]) for (let i = 0; i < 52; i++) {
    const s = stats(i);
    const b = i % 7 === 0 ? null : baseline(i % 6 === 0 ? 0 : i % 9 === 0 ? 23 : 110, i);
    const achievements = i % 3 === 0 ? null : a(i, mode);
    const usable = b !== null && b.n > 0 && Object.values(b.metrics).some(row =>
      row.n > 0 && Number.isFinite(row.mean) && Number.isFinite(row.std));
    const expected = mode === "seasonal" ? scoreSeasonalCheater(s, b, achievements)
      : s.pmcRaids > 0 && hasValidRiskInputs(s) && usable ? scoreCheater(s, b, achievements)
        : scoreCheater({ ...s, pmcRaids: 0 }, null, null);
    const actual = await run({ mode, stats: s, baseline: b, achievements });
    compare(actual, JSON.parse(JSON.stringify(expected)));
  }
});

test("Seasonal clock remains separate from PvE playtime, including event-only and no ownership", async () => {
  const verified = { ...stats(15), hoursPlayed: 150, pmcRaids: 500, pvpStatsKnown: true };
  const b = baseline(55, 19);
  for (const ownedIds of [[], [event], ["regular-award"], ["seasonal-award"]]) {
    const achievements = { ...a(17, "seasonal"), ownedIds, playerUnlockDays: { "seasonal-award": 2 } };
    const mode = "seasonal";
    compare(await run({ mode, stats: verified, baseline: b, achievements }),
      scoreSeasonalCheater(verified, b, achievements));
  }
  await assert.rejects(run("{"), /invalid PvE\/Seasonal risk model input/);
  await assert.rejects(run({ mode: "regular", stats: verified }), /invalid PvE\/Seasonal risk model input/);
});
