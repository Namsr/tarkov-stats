import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import test from "node:test";
import { promisify } from "node:util";
import { buildRegularRiskBaseline, scoreRegularCheater } from "../lib/regular-risk-score.ts";
import { EVENT_ACHIEVEMENT_IDS } from "../lib/cheater-score.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function run(input) {
  const process = promisify(execFile)(rustBackendBinary(), ["score-regular-risk"], {
    timeout: 8000, encoding: "utf8", env: { PATH: "", NODE_ENV: "test" },
  });
  process.child.stdin.on("error", () => {});
  process.child.stdin.end(typeof input === "string" ? input : JSON.stringify(input));
  return process.then(({ stdout }) => JSON.parse(stdout));
}

const center = { hours: 430, pmcRaids: 500 };
const excluded = 18;
const counter = (overrides = {}) => ({ raids: 500, deaths: 100, survived: 300, kills: 900,
  killedPmc: 550, streak: 15, prestige: 0, ...overrides });
const base = [{ aid: excluded, hours: 430, raw: counter({ kills: 99_999, killedPmc: 89_999 }) },
  ...Array.from({ length: 815 }, (_, i) => ({
    aid: 100 + i,
    hours: 270 + ((i + 1) * 157) % 310,
    raw: counter({
      raids: 250 + (i * 188 + 13) % 490,
      deaths: i % 8 ? i * 7 % 187 : null,
      survived: i % 11 ? i * 17 % 480 : null,
      kills: i % 5 ? i * 37 % 1500 : null,
      killedPmc: i % 7 ? i * 13 % 600 : null,
      streak: i % 4 ? i * 29 % 40 : 0,
      prestige: i % 8 ? i % 7 : null,
    }),
  })),
];
const [k1, k2, ultra, early, event] = [
  "664f1f8768508d74604bf556", "6a60f75f1a1222ee000baf0d",
  "6514143d59647d2cb3213c93", "ordinary", [...EVENT_ACHIEVEMENT_IDS][3],
];
const owned = { ownedIds: [k1, k2, ultra, early, event], stats: [
  { id: k1, hoursOwners: 40, meanHours: 700, earlyHours: 585, samplePct: null },
  { id: early, hoursOwners: 30, meanHours: 960, earlyHours: 600, samplePct: 0 },
  { id: k2, hoursOwners: 47, meanHours: 710, earlyHours: 650, samplePct: null },
  { id: ultra, hoursOwners: 29, meanHours: 1000, earlyHours: 500, samplePct: 10 },
  { id: event, hoursOwners: 500, meanHours: 1000, earlyHours: 900, samplePct: 0 },
  { id: "unowned", hoursOwners: 500, meanHours: 900, earlyHours: 700, samplePct: 0 },
] };

function compare(actual, expected, path = "root") {
  if (typeof expected === "number") {
    assert.equal(typeof actual, "number", path);
    if (Number.isInteger(expected)) {
      assert.equal(actual, expected, path);
    } else {
      assert.ok(Math.abs(actual - expected) <= Math.max(1, Math.abs(expected)) * 2e-13,
        `${path}: ${actual} != ${expected}`);
    }
  } else if (expected !== null && typeof expected === "object") {
    assert.ok(actual !== null && typeof actual === "object", path);
    assert.equal(Array.isArray(actual), Array.isArray(expected), path);
    assert.deepEqual(Object.keys(actual).sort(), Object.keys(expected).sort(), path);
    for (const key of Object.keys(expected)) compare(actual[key], expected[key], `${path}.${key}`);
  } else assert.equal(actual, expected, path);
}

test("Regular Rust model matches TypeScript window selection and evidence on 54 varied profiles", async () => {
  for (let i = 0; i < 54; i++) {
    const stats = i % 6 === 0 ? {
      hoursPlayed: i * 58, pmcRaids: 500, pmcDeaths: 0, pmcSurvived: 0, pmcKills: 900,
      pmcKilledPmc: i % 5 ? i * 23 : 0, pvpStatsVersion: i % 5 ? 1 : 0,
      pvpStatsKnown: i % 8 !== 0, longestWinStreak: 0, prestige: 0,
    } : {
      hoursPlayed: i * 61, pmcRaids: 500,
      regularRiskInputs: counter({
        survived: i % 5 ? i * 31 % 367 : null,
        deaths: i % 3 ? 160 : 3000,
        kills: i % 7 ? i * 189 : 2_000_000_000,
        killedPmc: i % 4 ? i * 139 : 0, streak: i % 10 ? i * 2 : 900,
        prestige: i % 3 ? i % 9 : 0,
      }),
    };
    const peers = i % 5 ? base : base.slice(0, i < 25 ? 26 : 405);
    const achievements = i % 2 ? owned : null;
    const baseline = buildRegularRiskBaseline(peers, center, excluded);
    const expected = { baseline, risk: scoreRegularCheater(stats, baseline, achievements) };
    const actual = await run({ stats, peers, center, excludeAid: excluded, achievements });
    compare(actual, JSON.parse(JSON.stringify(expected)), `case${i}`);
  }
});

test("Regular Rust score preserves ties, zero and unrelated or invalid evidence", async () => {
  const stats = { hoursPlayed: 100, pmcRaids: 500, regularRiskInputs: counter() };
  const b = { n: 30, mean: 0, std: 2, p90: 0, p99: 1 };
  for (const baseline of [
    null, { strategy: "unknown", metrics: { pmc_kd_ratio: b } },
    { strategy: "matched", metrics: { pmc_kd_ratio: b, pmc_all_kd_ratio: b, pmc_survival_rate: b, prestige: b } },
    { strategy: "matched", metrics: { pmc_kd_ratio: { ...b, prior: { killedPmc: 2 } }, pmc_all_kd_ratio: { ...b, n: 29 } } },
  ]) {
    const output = await run({ stats, baseline, achievements: owned });
    const expected = { baseline, risk: scoreRegularCheater(stats, baseline, owned) };
    compare(output, JSON.parse(JSON.stringify(expected)));
    assert.ok(!output.risk.factors.some(factor => factor.achievementId === event));
    assert.ok(output.risk.factors.filter(factor => [k1, k2].includes(factor.achievementId)).length < 2);
    assert.ok(Math.abs(output.risk.factors.reduce((sum, factor) => sum + factor.points, 0) - output.risk.score) < 1e-10);
  }
  await assert.rejects(run("{"), /invalid Regular risk model input/);
  await assert.rejects(run({ stats, peers: Array.from({ length: 2001 }, () => null) }), /invalid Regular risk cohort/);
});
