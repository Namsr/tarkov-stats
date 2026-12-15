import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { setTimeout as sleep } from "node:timers/promises";
import { promisify } from "node:util";
import { materializeAchievementBaseline, readPublishedAchievementBaseline } from "../lib/achievement-baseline-publication.ts";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const CLI="publish-regular-achievement-baseline";
const source="CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,achievements TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);";
const cli=(file,worker=rustCohortBinary())=>exec(rustBackendBinary(),[
  CLI,file,worker,
],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const saved=(db)=>({
  owners:db.prepare("SELECT * FROM regular_risk_achievement_owners ORDER BY aid,ach_id").all(),
  refs:db.prepare("SELECT * FROM regular_risk_reference_state").all(),
  baseline:readPublishedAchievementBaseline(db,"regular"),
  pve:readPublishedAchievementBaseline(db,"pve"),
});
function check(got,wanted){
  assert.equal(got.total,wanted.total);
  assert.equal(got.achievements.length,wanted.achievements.length);
  for(const [index,row] of got.achievements.entries()){
    const older=wanted.achievements[index];
    for(const key of ["ach_id","owners","earlyHours","unlockHours"])assert.equal(row[key],older[key]);
    for(const key of ["meanHours","stdHours"])assert.ok(Math.abs(row[key]-older[key])<=1e-10*Math.max(1,Math.abs(older[key])));
  }
}

test("Regular display baseline and indexed owners commit in one native transaction",async (t) => {
  const worker=rustCohortBinary();assert.ok(existsSync(worker),`build the Rust cohort worker: ${worker}`);
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-achievement-writer-"));
  const file=join(dir,"profiles.db");
  let db;
  try{
    db = new DatabaseSync(file);
    db.exec(source+"INSERT INTO excluded_players VALUES (5),(17);");
    const insert=db.prepare("INSERT INTO players VALUES(?,?,?)");
    for(let i=1;i<=615;i++)insert.run(i,100+i/7,JSON.stringify(["all","all",i%2===0?"even":"odd"]));
    const legacy=materializeAchievementBaseline(db,"regular",1200);
    db.exec("INSERT INTO achievement_baseline_publications VALUES('pve',1,1,1,'[]');");
    const before=saved(db);
    const result=await cli(file,worker);
    const native=saved(db);
    check(native.baseline,legacy);
    assert.deepEqual(native.owners,before.owners);
    assert.equal(native.refs[0].total,613);
    assert.equal(result.achievements,3);
    assert.equal(native.refs[0].generated_at,result.generatedAt);
    assert.equal(native.baseline.generatedAt,result.generatedAt);
    assert.deepEqual(native.pve,before.pve);
    db.exec("UPDATE players SET achievements='[\"all\",\"new\"]' WHERE aid=3; "+
      "CREATE TRIGGER reject_reference BEFORE UPDATE ON achievement_baseline_publications WHEN NEW.mode='regular' "+
      "BEGIN SELECT RAISE(ABORT,'display publication stopped'); END;");
    await assert.rejects(cli(file,worker),/display publication stopped/);
    assert.deepEqual(saved(db),native);
    db.exec("DROP TRIGGER reject_reference;");
    const fresh=await cli(file,worker);
    assert.equal(fresh.achievements,4);
    assert.ok(saved(db).owners.some(row=>row.aid===3&&row.ach_id==="new"));
    assert.deepEqual(saved(db).pve,before.pve);
    db.exec("UPDATE players SET achievements='{\"legacy\":\"legacy-object-value\"}',hours=NULL WHERE aid=3;");
    const tsLegacy=materializeAchievementBaseline(db,"regular",1201);
    const compatible=await cli(file,worker);
    assert.equal(compatible.calculation,"native-sqlite-legacy");
    check(saved(db).baseline,tsLegacy);
    assert.deepEqual(saved(db).pve,before.pve);

  } finally {
    try { db?.close(); } finally {
      removeClosedFixture(t, dir);
    }
  }
});

test("changes during Regular worker calculation prevent mismatched reference and display snapshots", {skip:process.platform==="win32"},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-producing-race-"));
  t.after(() => removeClosedFixture(t, dir));
  const file=join(dir,"profiles.db");
  let db,pending;
  const marker=join(dir,"started"),release=join(dir,"release"),mock=join(dir,"test-worker");
  try{
    db=new DatabaseSync(file);
    db.exec(source+"INSERT INTO players VALUES(1,100,'[\"one\"]');");
    materializeAchievementBaseline(db,"regular",1200);
    const original=saved(db);
    writeFileSync(mock,`#!/bin/sh
IFS= read -r request || exit 1
: > "${marker}"
remaining=500
while [ ! -f "${release}" ]; do
  [ "$remaining" -gt 0 ] || exit 1
  remaining=$((remaining - 1))
  /bin/sleep 0.02
done
printf '%s\\n' '{"id":1,"result":{"mode":"regular","total":1,"achievements":[{"ach_id":"one","owners":1,"meanHours":100,"stdHours":0,"earlyHours":100,"unlockHours":100}]}}'
`,{mode:0o700});
    pending=cli(file,mock);
    pending.catch(()=>{});
    for(let i=0;i<200&&!existsSync(marker);i++)await sleep(5);
    assert.ok(existsSync(marker),"worker started before source was changed");
    db.exec("UPDATE players SET achievements='[\"changed\"]' WHERE aid=1;");
    writeFileSync(release,"");
    await assert.rejects(pending,/source changed during calculation/);
    assert.deepEqual(saved(db),original);
  }finally{
    try { writeFileSync(release,""); } finally {
      // The assertion above owns the expected rejection. Still wait on failed
      // setup before closing SQLite or unlinking the worker's release marker.
      try { await pending?.catch(() => undefined); } finally { db?.close(); }
    }
  }
});
