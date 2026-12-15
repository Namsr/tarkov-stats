import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { materializeAchievementBaseline, readPublishedAchievementBaseline } from "../lib/achievement-baseline-publication.ts";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const cli=(file,worker=rustCohortBinary())=>exec(rustBackendBinary(),[
  "publish-pve-achievement-baseline",file,worker,
],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const sourceSchema="CREATE TABLE mode_players(mode TEXT,aid INTEGER,hours REAL,achievements TEXT,PRIMARY KEY(mode,aid));"+
  "CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);";
function compare(got,wanted){
  assert.equal(got.total,wanted.total);
  assert.equal(got.achievements.length,wanted.achievements.length);
  for(const [index,row] of got.achievements.entries()){
    const older=wanted.achievements[index];
    for(const key of ["ach_id","owners","earlyHours","unlockHours"])assert.equal(row[key],older[key]);
    for(const key of ["meanHours","stdHours"])assert.ok(Math.abs(row[key]-older[key])<=1e-10*Math.max(1,Math.abs(older[key])));
  }
}

test("actual Rust PvE display achievement publication preserves TS eligibility and regular baseline isolation",async (t) => {
  const worker=rustCohortBinary();
  assert.ok(existsSync(worker),`build the native cohort worker first: ${worker}`);
  const dir=mkdtempSync(join(tmpdir(),"rust-pve-achievement-baseline-"));
  const file=join(dir,"profiles.db");
  let db;
  try{
    db = new DatabaseSync(file);
    db.exec(sourceSchema+"INSERT INTO excluded_players VALUES (5),(17);");
    const insert=db.prepare("INSERT INTO mode_players VALUES (?,?,?,?)");
    for(let i=1;i<=615;i++){
      insert.run("pve",i,100+i/7,JSON.stringify(["everyone",i%2?"rare-id":"common-id","everyone"]));
      insert.run("arena",i,5000+i,JSON.stringify(["arena-only"]));
    }
    const original=materializeAchievementBaseline(db,"pve",1200);
    db.exec("INSERT INTO achievement_baseline_publications VALUES('regular',1,1,1,'[]');"+
      "INSERT INTO regular_risk_reference_state VALUES(1,1,66)");
    const output=await cli(file,worker);
    assert.deepEqual({mode:output.mode,achievements:output.achievements,total:output.total},{mode:"pve",achievements:3,total:613});
    const result=readPublishedAchievementBaseline(db,"pve");
    assert.equal(result.generation,output.generation);
    compare(result,original);
    assert.equal(db.prepare("SELECT total FROM regular_risk_reference_state WHERE id=1").get().total,66);
    assert.equal(readPublishedAchievementBaseline(db,"regular").generation,1);
    db.exec("UPDATE mode_players SET achievements='{\"legacy\":\"old-id\"}' WHERE mode='pve' AND aid=535;");
    const tsLegacy=materializeAchievementBaseline(db,"pve",1201);
    const compatible=await cli(file,worker);
    assert.equal(compatible.calculation,"native-sqlite-legacy");
    const served=readPublishedAchievementBaseline(db,"pve");
    compare(served,tsLegacy);
    await assert.rejects(cli(file,join(dir,"missing-worker")),/existing worker and source/);
    assert.deepEqual(readPublishedAchievementBaseline(db,"pve"),served);
    db.exec("UPDATE mode_players SET achievements='not-json' WHERE aid=535 AND mode='pve'");
    await assert.rejects(cli(file,worker),/malformed JSON/);
    assert.deepEqual(readPublishedAchievementBaseline(db,"pve"),served);
  } finally {
    try { db?.close(); } finally {
      removeClosedFixture(t, dir);
    }
  }
});

test("PvE achievement publication failure preserves the previous generation and never uses Node",async (t) => {
  const worker=rustCohortBinary(),dir=mkdtempSync(join(tmpdir(),"rust-pve-achievement-staged-"));
  const file=join(dir,"profiles.db");
  let db;
  try{
    db = new DatabaseSync(file);
    db.exec(sourceSchema+"INSERT INTO mode_players VALUES('pve',1,12,'[\"a\"]');");
    const before=materializeAchievementBaseline(db,"pve",1200);
    db.exec("CREATE TRIGGER reject_pve BEFORE UPDATE ON achievement_baseline_publications BEGIN SELECT RAISE(ABORT,'baseline write interrupted'); END;");
    await assert.rejects(cli(file,worker),/baseline write interrupted/);
    assert.deepEqual(readPublishedAchievementBaseline(db,"pve"),before);
    db.exec("DROP TRIGGER reject_pve;");
    if(process.platform!=="win32"){
      const fake=join(dir,"fake-worker");
      writeFileSync(fake,"#!/bin/sh\nIFS= read -r request || exit 1\nprintf '%s\\n' '{\"id\":1,\"result\":{\"mode\":\"regular\",\"total\":1,\"achievements\":[]}}'\n",{mode:0o700});
      await assert.rejects(cli(file,fake),/another mode/);
      assert.deepEqual(readPublishedAchievementBaseline(db,"pve"),before);
    }
    await cli(file,worker);
    assert.ok(readPublishedAchievementBaseline(db,"pve").generation>before.generation);
  } finally {
    try { db?.close(); } finally {
      removeClosedFixture(t, dir);
    }
  }
});
