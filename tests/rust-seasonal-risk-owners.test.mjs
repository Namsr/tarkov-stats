import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { prepareSeasonalRiskAchievements } from "../lib/seasonal/risk-achievement-population.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const day = 86_400_000;

test("native Seasonal owner sample is exact across legacy JSON, owner exclusion, cycle and P1/P5 threshold", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "seasonal-risk-owners-"));
  t.after(() => removeClosedFixture(t, dir));
  const file = join(dir, "progression.db");
  const db = new DatabaseSync(file);
  const startsAt = 1730000000000;
  try {
    db.exec(`CREATE TABLE season_cycles(mode TEXT,cycle_id TEXT,starts_at INTEGER);
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER);
      CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,
        profile_updated_at INTEGER,pmc_raids INTEGER,achievements TEXT);
      CREATE INDEX idx_progression_snapshots_identity_time ON progression_snapshots(mode,cycle_id,aid,profile_updated_at DESC);
      INSERT INTO excluded_players VALUES (504);`);
    const cycle = db.prepare("INSERT INTO season_cycles VALUES('seasonal',?,?)");
    cycle.run("owner-season", startsAt);
    cycle.run("other-season", startsAt - 100 * day);
    const player = db.prepare("INSERT INTO player_profiles VALUES('seasonal',?,?,?,?)");
    const snap = db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,pmc_raids,achievements) VALUES('seasonal',?,?,?,?,?)");
    const source = [];
    for (let aid = 1; aid <= 508; aid++) {
      const hour = aid === 500 ? null : aid === 499 ? -2 : aid === 502 ? 0 : aid * 4.1 + (aid % 4) * 0.1;
      player.run("owner-season", aid, hour, aid === 505 ? 1 : 0);
      snap.run("owner-season", aid, startsAt - day, 1, JSON.stringify(["old-only"]));
      const data = aid <= 501 ? ["common", { id: "common", unlockedAt: aid % 7 === 0 ? null : startsAt + (aid % 53) * day }] : [];
      if (aid % 7 === 1) data.push({ id: "clock", unlockedAt: startsAt + (1 + aid % 10) * day });
      if (aid % 7 === 2) data.push({ id: "clock", unlockedAt: startsAt - day });
      if (aid % 11 === 1) data.push("unknown-date");
      if ([500, 501, 502].includes(aid)) data.push("hours-probe");
      if (aid === 503) data.push({ id: "malformed", unlockedAt: -1 });
      if (aid === 508) data.push("same-version-tie");
      const encoded = aid === 506 ? "[" : JSON.stringify(data);
      snap.run("owner-season", aid, startsAt, aid === 507 ? 0 : 1, encoded);
      if (aid === 508) snap.run("owner-season", aid, startsAt, 1, JSON.stringify(["newer-tie"]));
      if (![504, 505, 506, 507].includes(aid)) source.push({
        aid, hours: hour, starts_at: startsAt,
        achievements: aid === 508 ? ["newer-tie"] : encoded,
      });
    }
    player.run("other-season", 1, 200, 0);
    snap.run("other-season", 1, startsAt, 20, JSON.stringify(["other-only"]));
    const expected = prepareSeasonalRiskAchievements(source, startsAt);
    const call = (cycleName, aid) => promisify(execFile)(rustBackendBinary(),
      ["seasonal-risk-owners", cycleName, ...(aid === undefined ? [] : [String(aid)])],
      { timeout: 8000, encoding: "utf8", env: { PATH: "", PROGRESSION_SQLITE_PATH: file } })
      .then(({ stdout }) => JSON.parse(stdout));
    const fingerprint = db.prepare("PRAGMA data_version").get().data_version;
    for (const exclude of [undefined, 1, 87, 499, 500, 501, 502, 503, 505, 507, 508, 9999]) {
      const js = expected(exclude);
      const native = await call("owner-season", exclude);
      assert.deepEqual({ ...native, achievements: undefined }, { ...js, achievements: undefined });
      assert.deepEqual(native.achievements.map(r => r.ach_id), js.achievements.map(r => r.ach_id));
      for (const [i, row] of native.achievements.entries()) for (const [key, number] of Object.entries(js.achievements[i])) {
        if (typeof number === "number") assert.ok(Math.abs(row[key] - number) < 1e-8, `${key}: ${row[key]} / ${number}`);
        else assert.equal(row[key], number, key);
      }
    }
    // Independent numeric expectations, not only parity with the TS adapter.
    const allHours = (await call("owner-season")).achievements.find(row => row.ach_id === "hours-probe");
    const measured = source.find(row => row.aid === 501).hours;
    assert.equal(allHours.owners, 3);
    assert.equal(allHours.meanHours, measured / 2);
    assert.equal(allHours.earlyHours, 0);
    const missingExcluded = (await call("owner-season", 500)).achievements.find(row => row.ach_id === "hours-probe");
    assert.equal(missingExcluded.meanHours, measured / 2);
    const zeroExcluded = (await call("owner-season", 502)).achievements.find(row => row.ach_id === "hours-probe");
    assert.equal(zeroExcluded.meanHours, measured);
    const next = await call("other-season");
    assert.equal(next.eligibleN, 1);
    assert.deepEqual(next.achievements.map(r => r.ach_id), ["other-only"]);
    assert.equal(await call("not-found"), null);
    await assert.rejects(call("../failed"), /seasonal-risk-owners CYCLE/);
    assert.equal(db.prepare("PRAGMA data_version").get().data_version, fingerprint);
  } finally {
    db.close();
  }
});
