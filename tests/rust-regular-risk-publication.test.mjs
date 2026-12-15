import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, symlink, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { buildRegularRiskBaseline, scoreRegularCheater } from "../lib/regular-risk-score.ts";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const aid = 910;
const wide = { raids: 500, deaths: 100, survived: 300, kills: 900, killedPmc: 510, streak: 15, prestige: 0 };
const normal = { ...wide, deaths: 50, survived: 438, kills: 1800, killedPmc: 1100, streak: 32, prestige: 3 };
const award = "6514143d59647d2cb3213c93";
const stats = { pmcRaids: 500, hoursPlayed: 150, profileUpdatedAt: 1710000000000,
  pvpStatsParserVersion: 2, regularRiskInputs: normal };
const at = 1780000000000;

test("Regular risk publication uses trusted saved profile and real matched SQLite data with previous-version fencing", async t => {
  const dir = await mkdtemp(join(tmpdir(), "regular-risk-sql-"));
  const file = (name) => join(dir, name + ".db");
  const players = new DatabaseSync(file("players"));
  const progress = new DatabaseSync(file("progress"));
  const admin = new DatabaseSync(file("analytics"));
  try {
    players.exec(`CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,pmc_raids INTEGER,
      risk_raids INTEGER,risk_deaths INTEGER,risk_survived INTEGER,risk_kills INTEGER,risk_killed_pmc INTEGER,
      risk_streak INTEGER,risk_prestige INTEGER);
      CREATE INDEX idx_players_risk_identity ON players(aid);
      CREATE INDEX idx_players_risk_window ON players(hours,pmc_raids,aid);
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE regular_risk_reference_state(id INTEGER PRIMARY KEY,total INTEGER);
      INSERT INTO regular_risk_reference_state VALUES(1,111);
      CREATE TABLE regular_risk_achievement_owners(aid INTEGER,ach_id TEXT,hours REAL,PRIMARY KEY(aid,ach_id));
      CREATE INDEX idx_regular_risk_achievement_hours ON regular_risk_achievement_owners(ach_id,hours,aid);`);
    progress.exec(`CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,aid INTEGER,mode TEXT,cycle_id TEXT,
      profile_updated_at INTEGER,upstream_updated_at INTEGER,captured_at INTEGER,series_id INTEGER,stats_json TEXT,achievements TEXT);
      CREATE INDEX idx_progression_snapshots_identity_time ON progression_snapshots(mode,cycle_id,aid,profile_updated_at DESC);`);
    admin.exec(`CREATE TABLE risk_evaluations(aid INTEGER,mode TEXT,cycle_id TEXT,score INTEGER,tier TEXT,factors_json TEXT,
      score_version INTEGER,profile_updated_at INTEGER,evaluated_at INTEGER,sample_n INTEGER,confidence REAL,
      freshness_at INTEGER,availability TEXT,profile_parser_version INTEGER,PRIMARY KEY(aid,mode,cycle_id));
      CREATE TABLE admin_reviews(aid INTEGER PRIMARY KEY, note TEXT); INSERT INTO admin_reviews VALUES(910,'review preserved');
      CREATE TABLE admin_audit_log(id INTEGER PRIMARY KEY); INSERT INTO admin_audit_log VALUES(3);`);
    const add = players.prepare("INSERT INTO players VALUES(?,?,?,?,?,?,?,?,?,?)");
    const make = players.prepare("INSERT INTO regular_risk_achievement_owners VALUES(?,?,?)");
    const peers = [];
    const hoursSample = [];
    for (let id = 1; id <= 101; id++) {
      const hours = 131 + (id * 17) % 38;
      const ownerHours = 500 + id;
      const raw = { ...wide, kills: 900 + id * 3, killedPmc: 450 + id * 2, survived: 200 + id, deaths: 100 + id % 30 };
      add.run(id, hours, raw.raids, raw.raids, raw.deaths, raw.survived,
        raw.kills, raw.killedPmc, raw.streak, raw.prestige);
      make.run(id, award, ownerHours);
      if (id > 1) {
        peers.push({ aid: id, hours, raw });
        hoursSample.push(ownerHours);
      }
    }
    players.exec("INSERT INTO excluded_players VALUES(1)");
    add.run(aid, 150, 500, 500, 50, 438, 1800, 1100, 32, 3);
    make.run(aid, award, 150);
    make.run(404, award, 1); // orphan cannot count toward early hours
    const capture = progress.prepare("INSERT INTO progression_snapshots(aid,mode,cycle_id,profile_updated_at,upstream_updated_at,captured_at,series_id,stats_json,achievements) VALUES(?,'regular','persistent',?,?,?,1,?,?)");
    capture.run(aid, stats.profileUpdatedAt, stats.profileUpdatedAt, stats.profileUpdatedAt, JSON.stringify(stats), JSON.stringify([award, award]));
    const bin = join(dir, "bin");
    await mkdir(bin);
    if (process.platform !== "win32") await symlink("/usr/bin/nice", join(bin, "nice"));
    const env = {
      ...process.env, PATH: process.platform === "win32" ? "" : bin,
      NODE_ENV: "test", SQLITE_PATH: file("players"), PROGRESSION_SQLITE_PATH: file("progress"),
      ADMIN_ANALYTICS_SQLITE_PATH: file("analytics"), RUST_COHORT_BIN: rustCohortBinary(),
    };
    const call = (args, extra = {}) => promisify(execFile)(rustBackendBinary(),
      ["refresh-regular-risk", ...args.map(String)], { env: { ...env, ...extra }, encoding: "utf8", timeout: 10000 })
      .then(({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1)));
    const query = admin.prepare("SELECT * FROM risk_evaluations WHERE aid=? AND mode='regular'");
    const expected = scoreRegularCheater(stats, buildRegularRiskBaseline(peers,
      { hours: 150, pmcRaids: 500 }, aid), {
      ownedIds: [award],
      stats: [{ id: award, owners: 100, hoursOwners: 100,
        samplePct: 100 / 110 * 100,
        meanHours: hoursSample.reduce((sum, n) => sum + n, 0) / hoursSample.length,
        earlyHours: hoursSample[Math.ceil(hoursSample.length * 0.2) - 1] }],
    });
    const check = (actual) => {
      assert.equal(actual.score, expected.score);
      assert.equal(actual.availability, expected.availability);
      assert.equal(actual.tier, expected.tier);
      assert.equal(actual.sampleN, expected.sampleN);
      assert.deepEqual(actual.factors.map(f => [f.key, f.group, f.cohortN, f.reason]),
        expected.factors.map(f => [f.key, f.group, f.cohortN, f.reason]));
      actual.factors.forEach((f, index) => {
        assert.ok(Math.abs(f.points - expected.factors[index].points) < 1e-10);
        assert.ok(Math.abs(f.evidencePoints - expected.factors[index].evidencePoints) < 1e-10);
      });
    };
    const version = players.prepare("PRAGMA data_version").get().data_version;
    const dry = await call([aid, at]);
    assert.equal(dry.published, false);
    check(dry.risk);
    assert.equal(query.get(aid), undefined);
    const saved = await call([aid, at, "--publish"]);
    assert.equal(saved.published, true);
    check(saved.risk);
    const row = query.get(aid);
    assert.deepEqual(JSON.parse(row.factors_json), saved.risk.factors);
    assert.equal(row.profile_updated_at, stats.profileUpdatedAt);
    assert.equal(row.profile_parser_version, 2);
    assert.equal(row.score_version, 4);
    assert.equal(row.evaluated_at, at);
    assert.equal((await call([aid, at - 1, "--publish"])).state, "retained");
    assert.deepEqual(query.get(aid), row);
    admin.prepare("UPDATE risk_evaluations SET profile_updated_at=?,score_version=5 WHERE aid=?").run(stats.profileUpdatedAt + 1, aid);
    const newer = query.get(aid);
    assert.equal((await call([aid, at + 1, "--publish"])).published, false);
    assert.deepEqual(query.get(aid), newer);
    assert.equal((await call([2, at, "--publish"])).state, "missing");
    assert.equal(players.prepare("PRAGMA data_version").get().data_version, version);
    assert.equal(admin.prepare("SELECT note FROM admin_reviews WHERE aid=?").get(aid).note, "review preserved");
    assert.equal(admin.prepare("SELECT COUNT(*) AS n FROM admin_audit_log").get().n, 1);
    await assert.rejects(call([aid, at, "--publish"], { ADMIN_ANALYTICS_SQLITE_PATH: file("missing") }), /publication unavailable/);
    await assert.rejects(call([aid, at, "--publish"], { SQLITE_PATH: file("missing") }), /reference unavailable/);
    assert.ok(!(await readdir(dir)).includes("missing.db"));
  } finally {
    admin.close();
    progress.close();
    players.close();
    removeClosedFixture(t, dir);
  }
});
