import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, writeFile, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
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

function render(input, args = [], env = {}) {
  const process = promisify(execFile)(rustBackendBinary(), ["render-persistent-profile", ...args], {
    timeout: 8000, encoding: "utf8", env: { PATH: "", NODE_ENV: "test", ...env },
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

test("persistent enrichment reads mode-specific publications with shared references, without writes or Node", async t => {
  const directory = await mkdtemp(join(tmpdir(), "persistent-enrichment-"));
  const file = join(directory, "players.db");
  const environment = { SQLITE_PATH: file, ACHIEVEMENTS_CACHE_DIR: directory };
  try {
    const input = {
      aid: 12345, cycleId: "persistent",
      stats: { ...stored, weaponMastery: [...stored.weaponMastery, { id: "rm", progress: 10 }, { id: "rp", progress: 27 }] },
      achievementIds: ["zed", "alpha", "local-only", "absent"],
    };
    const regular = { ...input, mode: "regular" };
    const pve = { ...input, mode: "pve" };
    const local = ["--enrich-local"];
    const db = new DatabaseSync(file);
    try {
      db.exec("CREATE TABLE achievement_baseline_publications(mode TEXT PRIMARY KEY,generation INTEGER,generated_at INTEGER,total INTEGER,achievements_json TEXT)");
      const insert = db.prepare("INSERT INTO achievement_baseline_publications VALUES(?,1,1,?,?)");
      const award = (id, owners) => ({ ach_id: id, owners, meanHours: 20, stdHours: 4, earlyHours: 5 });
      insert.run("regular", 40, JSON.stringify([award("zed", 0), award("alpha", 8)]));
      insert.run("pve", 29, JSON.stringify([award("zed", 22)]));
      const revision = db.prepare("PRAGMA data_version").get().data_version;
      const ownerCache = {
        version: 2, mode: "regular", savedAt: 1710000333000,
        entries: [
          { id: "zed", name: "Original", nameEn: "Display EN", nameRu: "Описание", rarity: "rare", side: "pmc",
            descriptionEn: "Desc", descriptionRu: "Опис", playersCompletedPercent: 9, adjustedPlayersCompletedPercent: 0,
            imageUrl: "https://assets.tarkov.dev/zed.webp" },
          { id: "alpha", name: "Also original", nameEn: "Alpha EN", nameRu: null, rarity: "common", side: "pmc",
            playersCompletedPercent: 23, adjustedPlayersCompletedPercent: 23, imageUrl: "https://invalid.example/alpha.webp" },
        ],
      };
      await writeFile(join(directory, "achievements-regular.json"), JSON.stringify(ownerCache));
      await writeFile(join(directory, "weapon-mastery.json"), JSON.stringify({
        version: 1, savedAt: 1710000200,
        entries: [
          { id: "ak", weapons: ["AK"], level2: 15, level3: 25 },
          { id: "RP", weapons: ["RP"], level2: 6, level3: 27 },
        ],
      }));
      const rendered = await render(regular, local, environment);
      const cooperative = await render(pve, local, environment);
      const rows = rendered.viewModel.achievements.items;
      const pveRows = cooperative.viewModel.achievements.items;
      assert.deepEqual(rows.map(row => [row.id, row.name, row.owners, row.eligibleN, row.percentage]), [
        ["zed", "Display EN", 0, 40, 0],
        ["alpha", "Alpha EN", 8, 40, 20],
        ["local-only", "local-only", null, 40, null],
        ["absent", "absent", null, 40, null],
      ]);
      assert.deepEqual(pveRows.map(row => [row.id, row.name, row.owners, row.eligibleN, row.percentage]), [
        ["zed", "Display EN", 22, 29, null],
        ["alpha", "Alpha EN", null, 29, null],
        ["local-only", "local-only", null, 29, null],
        ["absent", "absent", null, 29, null],
      ]);
      assert.equal(rows[0].officialPercentage, 0);
      assert.equal(rows[0].imageUrl, "https://assets.tarkov.dev/zed.webp");
      assert.equal(rows[1].imageUrl, null);
      assert.deepEqual(rendered.viewModel.skills.achievements, rows);
      assert.equal(Object.hasOwn(rendered.viewModel, "seasonalAchievements"), false);
      assert.deepEqual(rendered.viewModel.mastering.items, [
        { id: "AK", progress: 0, weapon: "ak", level: 1 },
        { id: "RP", progress: 6.5, weapon: "RP", level: 2 },
        { id: "rp", progress: 27, weapon: "RP", level: 3 },
      ]);
      assert.equal(db.prepare("PRAGMA data_version").get().data_version, revision);
      await writeFile(join(directory, "achievements-regular.json"), "{");
      const missing = await render(regular, local, { ...environment, SQLITE_PATH: join(directory, "missing.db") });
      assert.deepEqual(missing.viewModel.achievements.items.map(row => [row.id, row.name, row.eligibleN, row.rarity]), [
        ["zed", "zed", null, "common"], ["alpha", "alpha", null, "common"],
        ["local-only", "local-only", null, "common"], ["absent", "absent", null, "common"],
      ]);
      assert.ok(!(await readdir(directory)).includes("missing.db"));
    } finally { db.close(); }
  } finally { removeClosedFixture(t, directory); }
});
