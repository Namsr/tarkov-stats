import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { createCohortFixture } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("native PvE risk computes the legacy score on the same saved profile and publishes only PvE", async (t) => {
  const fixture = await createCohortFixture("rust-pve-risk-publication-");
  t.after(() => {
    fixture.db.close();
    try { rmSync(fixture.directory, { recursive: true, force: true }); } catch { /* Windows TS handles */ }
  });
  const { getStore } = await import("../lib/db.ts");
  const { createSqliteModerationStore, getRiskEvaluation } = await import("../lib/admin/moderation-db.ts");
  const { scoreCheater } = await import("../lib/cheater-score.ts");
  const schema = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH);
  try { createSqliteModerationStore(schema, { attachExternal: false }); }
  finally { schema.close(); }
  const pve = await getStore("pve");
  const aid = 9292;
  const revision = 1710000000000;
  const at = Date.now();
  const stats = { nickname: "PvE subject", hoursPlayed: 150, pmcRaids: 500, pmcSurvivalRate: 83,
    pmcKdRatio: 7.5, pmcKillsPerRaid: 12, longestWinStreak: 28, prestige: 4, profileUpdatedAt: revision,
    pvpStatsKnown: true };
  const id = "test-award";
  const publication = JSON.stringify([{ ach_id: id, owners: 20, meanHours: 700, stdHours: 200, earlyHours: 400 }]);
  fixture.db.prepare(`INSERT INTO achievement_baseline_publications(mode,generation,generated_at,total,achievements_json)
    VALUES ('pve',1,1,120,?)`).run(publication);
  fixture.seed([{ aid, hours: 150, pmc_raids: 500, profile_updated_at: revision, stats_json: JSON.stringify(stats) }], at, "pve");
  fixture.db.prepare("UPDATE mode_players SET achievements=? WHERE aid=? AND mode='pve'").run(JSON.stringify([id]), aid);
  fixture.seed(Array.from({ length: 60 }, (_, i) => ({
    aid: 100 + i, hours: i < 30 ? 150 : 600, pmc_raids: i < 30 ? 500 : 1700,
    pmc_survival_rate: i % 2 ? 0 : 35 + (i % 7), pmc_kd_ratio: 2 + i / 90,
    longest_win_streak: 7 + (i % 8),
  })), at, "pve");
  const killRate = fixture.db.prepare("UPDATE mode_players SET pmc_kills_per_raid=? WHERE aid=? AND mode='pve'");
  for (let i = 0; i < 60; i++) killRate.run(i % 3 ? 5 + i / 100 : 0, 100 + i);
  fixture.db.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(100,'fixture',1)");
  fixture.seed([{ aid: 101, hours: 160, pmc_raids: 500 }, { aid: 9191, hours: 150, pmc_raids: 500 }], at, "regular");

  const exec = (args, env = {}) => promisify(execFile)(rustBackendBinary(),
    ["refresh-pve-risk", ...args.map(String)], { encoding: "utf8", timeout: 8000, env: { ...process.env, PATH: "", ...env } })
    .then(({ stdout }) => JSON.parse(stdout));
  const check = (actual, expected) => {
    assert.equal(actual.score, expected.score);
    assert.equal(actual.tier, expected.tier);
    assert.equal(actual.sampleN, expected.sampleN);
    assert.equal(actual.basedOnSample, expected.basedOnSample);
    assert.deepEqual(actual.factors.map(f => f.key), expected.factors.map(f => f.key));
    actual.factors.forEach((f, index) => {
      const expectedFactor = expected.factors[index];
      assert.ok(Math.abs(f.points - expectedFactor.points) < 1e-10);
      assert.equal(f.value, expectedFactor.value);
      assert.equal(f.available, expectedFactor.available);
      if (f.z === null || expectedFactor.z === null) assert.equal(f.z, expectedFactor.z);
      else assert.ok(Math.abs(f.z - expectedFactor.z) < 1e-10);
    });
  };
  const center = { hours: 150, pmcRaids: 500 };
  const baseline = await pve.riskBaseline2d(center.hours, center.pmcRaids, aid, "all");
  assert.equal(baseline.n, 59, "tombstones remove the last usable nearby window, so the population is used");
  const estimated = scoreCheater(stats, baseline, {
    ownedIds: [id], stats: [{ id, owners: 20, earlyHours: 400, meanHours: 700, samplePct: 20 / 120 * 100 }],
  });
  const dry = await exec([aid, at]);
  assert.equal(dry.published, false);
  assert.equal(dry.state, "evaluated");
  check(dry.risk, estimated);
  assert.equal(await getRiskEvaluation({ aid, mode: "pve", cycleId: "persistent" }), null);

  // Let the production TS service release its cached SQLite connections before
  // the native process updates the same rollback-journal database.
  const output = join(fixture.directory, "oracle.json");
  await promisify(execFile)(process.execPath, [
    "--experimental-strip-types", "tests/fixtures/pve-risk-oracle.mjs",
    JSON.stringify({ aid, mode: "pve", stats, achievementIds: [id], evaluatedAt: at }), output,
  ]);
  const oracle = JSON.parse(readFileSync(output, "utf8"));
  check(dry.risk, oracle);
  const saved = await exec([aid, at + 1, "--publish"]);
  assert.equal(saved.published, true);
  assert.equal((await exec([aid, at, "--publish"])).state, "retained");
  const published = await getRiskEvaluation({ aid, mode: "pve", cycleId: "persistent" });
  assert.equal(published.evaluatedAt, at + 1);
  assert.equal(published.scoreVersion, 2);
  assert.equal(published.profileUpdatedAt, revision);
  assert.equal(published.score, oracle.score);
  assert.equal((await getRiskEvaluation({ aid, mode: "regular", cycleId: "persistent" })).score, 11);
  assert.equal((await exec([9191, at, "--publish"])).state, "missing");
  const missing = join(fixture.directory, "not-created.db");
  await assert.rejects(exec([aid, at + 2, "--publish"], { ADMIN_ANALYTICS_SQLITE_PATH: missing }), /unavailable/);
  assert.equal(existsSync(missing), false);

  const admin = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH);
  try {
    admin.exec("CREATE TRIGGER reject_pve_update BEFORE UPDATE ON risk_evaluations WHEN OLD.mode='pve' BEGIN SELECT RAISE(FAIL,'test rollback'); END");
    await assert.rejects(exec([aid, at + 2, "--publish"]), /unavailable/);
    assert.equal((await getRiskEvaluation({ aid, mode: "pve", cycleId: "persistent" })).evaluatedAt, at + 1);
  } finally { admin.close(); }
});
