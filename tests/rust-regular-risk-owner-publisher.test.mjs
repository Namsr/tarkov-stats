import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { materializeRegularRiskAchievementOwners } from "../lib/achievement-baseline-publication.ts";
import { initializeRegularRiskOwnerRevisions, readRegularRiskOwnerRevisions } from "../lib/regular-risk-owner-revision.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const cli=(file)=>exec(rustBackendBinary(),["publish-regular-risk-owners",file],{
  env:{PATH:""},encoding:"utf8",timeout:15_000,
}).then(({stdout})=>JSON.parse(stdout));
const source="CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL,achievements TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);";
const info=(db)=>({
  owners:db.prepare("SELECT * FROM regular_risk_achievement_owners ORDER BY aid,ach_id").all(),
  state:db.prepare("SELECT * FROM regular_risk_reference_state").all(),
  revisions:db.prepare("SELECT * FROM regular_risk_owner_revisions ORDER BY ach_id").all(),
  triggers:db.prepare("SELECT name,sql FROM sqlite_schema WHERE name LIKE 'risk_owner_revisions_%' ORDER BY name").all(),
});
test("native Regular owners and revision triggers match TS and keep live invalidation",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-risk-owners-"));
  const file=join(dir,"players.db");
  let native, legacy;
  try{
    native = new DatabaseSync(file);
    legacy = new DatabaseSync(":memory:");
    for(const db of [native,legacy]){
      db.exec(source+"INSERT INTO excluded_players VALUES (5),(17);");
      const add=db.prepare("INSERT INTO players VALUES(?,?,?)");
      for(let i=1;i<=2000;i++){
        const ids=i%49===0?"not json":i%33===0?JSON.stringify({legacy:"object-id"}):
          JSON.stringify(["all","all","",i%2===0?"even":"odd",i%7===0?"rare":"usual"]);
        add.run(i,i%19===0?null:i%17===0?0:100+i/7,ids);
      }
    }
    const first=await cli(file);
    materializeRegularRiskAchievementOwners(legacy,first.generatedAt);
    initializeRegularRiskOwnerRevisions(legacy);
    assert.deepEqual(info(native),info(legacy));
    assert.equal(first.total,1998);
    assert.ok(first.owners>5000);
    const targets=new Set(["all","odd","even","rare"]);
    for(const change of [
      "UPDATE regular_risk_achievement_owners SET hours=210 WHERE aid=2 AND ach_id='even';",
      "INSERT INTO excluded_players VALUES (4);",
      "DELETE FROM players WHERE aid=3;",
      "UPDATE regular_risk_achievement_owners SET ach_id='changed' WHERE aid=7 AND ach_id='odd';",
    ]){
      native.exec(change);legacy.exec(change);
      assert.deepEqual(info(native),info(legacy),change);
      assert.deepEqual(readRegularRiskOwnerRevisions(native,targets).entries,readRegularRiskOwnerRevisions(legacy,targets).entries);
    }
    const oldSchema=native.prepare("PRAGMA schema_version").get().schema_version;
    const previousRevision=readRegularRiskOwnerRevisions(native,targets).entries;
    const second=await cli(file);
    materializeRegularRiskAchievementOwners(legacy,second.generatedAt);
    assert.deepEqual(info(native),info(legacy));
    assert.deepEqual(readRegularRiskOwnerRevisions(native,targets).entries,previousRevision);
    assert.ok(native.prepare("PRAGMA schema_version").get().schema_version>oldSchema);
  } finally {
    try { native?.close(); } finally {
      try { legacy?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});

test("native owner rebuild rolls back old owner rows, revision triggers and totals on SQLite failure",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-risk-owner-rollback-"));
  const file=join(dir,"players.db");
  let db;
  try{
    db = new DatabaseSync(file);
    db.exec(source+"INSERT INTO players VALUES (1,70,'[\"a\"]'),(2,75,'[\"b\"]');");
    await cli(file);
    const before=info(db);
    db.exec("INSERT INTO excluded_players VALUES (99);"+
      "CREATE TRIGGER reject_owner BEFORE INSERT ON regular_risk_achievement_owners BEGIN SELECT RAISE(ABORT,'owner rebuild stopped'); END;"+
      "UPDATE players SET achievements='[\"changed\"]' WHERE aid=1;");
    await assert.rejects(cli(file),/owner rebuild stopped/);
    assert.deepEqual(info(db),before);
    db.exec("DROP TRIGGER reject_owner; DROP TRIGGER risk_owner_revisions_players_delete;"+
      "CREATE TRIGGER risk_owner_revisions_players_delete AFTER DELETE ON players BEGIN SELECT 1; END;");
    await cli(file);
    assert.match(info(db).triggers.find(row=>row.name==="risk_owner_revisions_players_delete").sql,/INSERT INTO regular_risk_owner_revisions/);
    assert.equal(info(db).owners.find(row=>row.aid===1).ach_id,"changed");
    const missing=join(dir,"absent.db");await assert.rejects(cli(missing),/existing players SQLite/);
    assert.equal(existsSync(missing),false);
  } finally {
    try { db?.close(); } finally {
      removeClosedFixture(t, dir);
    }
  }
});
