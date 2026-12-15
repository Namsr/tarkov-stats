import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const CLI="materialize-achievement-baselines-due";

test("native baseline pass repairs stale risk references but only publishes due display modes",async (t) => {
  const worker=rustCohortBinary();assert.ok(existsSync(worker),`build the Rust cohort worker: ${worker}`);
  const dir=mkdtempSync(join(tmpdir(),"rust-achievement-cycle-"));
  const file=join(dir,"players.db"),snapshots=join(dir,"progression.db");
  const cycle=(executable=worker,progression=snapshots)=>exec(rustBackendBinary(),[
    CLI,file,progression,executable,
  ],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
  const read=(mode)=>db.prepare("SELECT * FROM achievement_baseline_publications WHERE mode=?").get(mode);
  let source, db;
  try{
    source = new DatabaseSync(snapshots);
    db = new DatabaseSync(file);
    db.exec(`
      CREATE TABLE players(aid INTEGER PRIMARY KEY,profile_updated_at INTEGER,hours REAL,achievements TEXT,
        risk_raids INTEGER,risk_deaths INTEGER,risk_survived INTEGER,risk_kills INTEGER,risk_killed_pmc INTEGER,
        risk_streak INTEGER,risk_prestige INTEGER,risk_parser_version INTEGER);
      CREATE TABLE mode_players(mode TEXT,aid INTEGER,hours REAL,achievements TEXT,PRIMARY KEY(mode,aid));
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      INSERT INTO players(aid,profile_updated_at,hours,achievements) VALUES(1,21,80,'["one"]'),(2,22,95,'["two","one"]');
      INSERT INTO mode_players VALUES('pve',1,32,'["pve_one"]'),('pve',2,45,'["pve_two"]');
    `);
    source.exec("CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,"+
      "upstream_updated_at INTEGER,captured_at INTEGER,stats_json TEXT);");
    source.prepare("INSERT INTO progression_snapshots VALUES(1,'regular','persistent',1,21,23,?)").run(
      JSON.stringify({profileUpdatedAt:21,pmcRaids:28,pmcDeaths:14,pvpStatsVersion:1,pvpStatsKnown:true,pvpStatsParserVersion:2}),
    );
    const first=await cycle();
    assert.deepEqual(first.modes.map(row=>[row.mode,row.status]),[["regular","published"],["pve","published"]]);
    assert.equal(first.regularRiskBackfill.updated,1);
    assert.equal(db.prepare("SELECT risk_raids FROM players WHERE aid=1").get().risk_raids,28);
    const previous=read("regular"),missing=join(dir,"missing-worker");
    assert.ok((await cycle(missing)).modes.every(s=>s.status==="skipped"));
    db.exec("DELETE FROM regular_risk_reference_state");
    const repair=await cycle(missing);
    assert.deepEqual(repair.modes.map(row=>[row.mode,row.status]),[["regular","owners_rebuilt"],["pve","skipped"]]);
    assert.deepEqual(read("regular"),previous);
    db.prepare("UPDATE achievement_baseline_publications SET generated_at=? WHERE mode='pve'").run(Date.now()-7*60*60_000);
    const priorPve=read("pve");
    await assert.rejects(cycle(missing),err=>err.code===1&&JSON.parse(err.stdout).modes[1].status==="failed");
    assert.deepEqual(read("pve"),priorPve);
    assert.equal((await cycle()).modes[1].status,"published");
    db.exec("UPDATE achievement_baseline_publications SET achievements_json='broken' WHERE mode='regular'");
    const repaired=await cycle(worker,join(dir,"not-created.db"));
    assert.deepEqual(repaired.modes.map(row=>[row.mode,row.status]),[["regular","published"],["pve","skipped"]]);
    assert.equal(repaired.regularRiskBackfill.status,"not_available");
    assert.equal(existsSync(join(dir,"not-created.db")),false);
  } finally {
    try { source?.close(); } finally {
      try { db?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
