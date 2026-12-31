import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { setTimeout as sleep } from "node:timers/promises";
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

// Linux-only synchronization at the real worker boundary. Each invocation
// runs the real worker against the supplied current database, independently
// of prior outputs. The test writer changes the source only after the actual
// estimate returns and before the publisher receives it.
function conflictWorker(dir,label,worker,conflicts) {
  const mock=join(dir,label+"-worker"),counter=join(dir,label+"-count");
  const marker=(n)=>join(dir,label+"-started-"+n),release=(n)=>join(dir,label+"-release-"+n);
  writeFileSync(mock,`#!/bin/sh
IFS= read -r request || exit 1
n=0
if [ -f "${counter}" ]; then IFS= read -r n < "${counter}" || exit 1; fi
n=$((n + 1))
printf '%s\\n' "$n" > "${counter}"
reply=$(printf '%s\\n' "$request" | "${worker}") || exit 1
if [ "$n" -le ${conflicts} ]; then
  : > "${marker("")}$n"
  remaining=500
  while [ ! -f "${release("")}$n" ]; do
    [ "$remaining" -gt 0 ] || exit 1
    remaining=$((remaining - 1))
    /bin/sleep 0.02
  done
fi
printf '%s\\n' "$reply"
`,{mode:0o700});
  return {mock,count:()=>Number(readFileSync(counter,"utf8")),marker,release};
}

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
    source.prepare("INSERT INTO progression_snapshots VALUES(2,'seasonal','untar-control-s2',1,21,23,?)").run(
      JSON.stringify({test:"untouched"}));
    const seasonal=source.prepare("SELECT * FROM progression_snapshots WHERE mode='seasonal'").all();
    const first=await cycle();
    assert.equal(first.modes[0].publication.attempts,1);
    assert.ok(!("attempts" in first.modes[1].publication));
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
    await assert.rejects(cycle(missing),err=>{
      assert.equal(err.code,1);
      assert.deepEqual(JSON.parse(err.stdout).modes[1],
        {mode:"pve",status:"failed",step:"worker",reason:"missing_input"});
      return true;
    });
    assert.deepEqual(read("pve"),priorPve);
    assert.equal((await cycle()).modes[1].status,"published");
    db.exec("UPDATE achievement_baseline_publications SET achievements_json='broken' WHERE mode='regular'");
    const repaired=await cycle(worker,join(dir,"not-created.db"));
    assert.deepEqual(repaired.modes.map(row=>[row.mode,row.status]),[["regular","published"],["pve","skipped"]]);
    assert.equal(repaired.regularRiskBackfill.status,"not_available");
    assert.equal(existsSync(join(dir,"not-created.db")),false);
    await t.test("Regular owner writer failure is distinguished from baseline commit and rolls back both",async()=>{
      db.prepare("UPDATE achievement_baseline_publications SET generated_at=? WHERE mode='regular'").run(Date.now()-7*60*60_000);
      const old=read("regular");
      const oldOwners=db.prepare("SELECT * FROM regular_risk_reference_state").get();
      const indexed=db.prepare("SELECT * FROM regular_risk_achievement_owners ORDER BY aid,ach_id").all();
      db.exec("CREATE TRIGGER reject_owner BEFORE INSERT ON regular_risk_achievement_owners "+
        "BEGIN SELECT RAISE(ABORT,'private fixture owner error'); END");
      try {
        await assert.rejects(cycle(),err=>{
          assert.equal(err.code,1);
          assert.deepEqual(JSON.parse(err.stdout).modes,[
            {mode:"regular",status:"failed",step:"owners",reason:"database_error",attempts:1},
            {mode:"pve",status:"skipped"}]);
          assert.ok(!err.stdout.includes("private fixture owner error"));
          return true;
        });
        assert.deepEqual(read("regular"),old);
        assert.deepEqual(db.prepare("SELECT * FROM regular_risk_reference_state").get(),oldOwners);
        assert.deepEqual(db.prepare("SELECT * FROM regular_risk_achievement_owners ORDER BY aid,ach_id").all(),indexed);
      } finally { db.exec("DROP TRIGGER reject_owner"); }
    });
    const staleRegular=()=>db.prepare("UPDATE achievement_baseline_publications SET generated_at=? WHERE mode='regular'").run(Date.now()-7*60*60_000);
    const owners=()=>db.prepare("SELECT * FROM regular_risk_reference_state").get();
    const indexed=()=>db.prepare("SELECT * FROM regular_risk_achievement_owners ORDER BY aid,ach_id").all();
    async function changeAfterEstimate(fixture,n,achievement) {
      for(let i=0;i<500&&!existsSync(fixture.marker(n));i++)await sleep(10);
      assert.ok(existsSync(fixture.marker(n)),`fresh worker calculation ${n} completed before source change`);
      db.prepare("UPDATE players SET achievements=? WHERE aid=1").run(JSON.stringify([achievement]));
      writeFileSync(fixture.release(n),"");
    }
    await t.test("one Regular source conflict repeats a fresh calculation and publishes both pointers", {skip:process.platform==="win32"},async()=>{
      staleRegular();
      const old=read("regular"), pve=read("pve"), fixture=conflictWorker(dir,"once",worker,1);
      const pending=cycle(fixture.mock);
      pending.catch(()=>{});
      try {
        await changeAfterEstimate(fixture,1,"fresh_once");
        const result=await pending;
        assert.equal(fixture.count(),2);
        assert.equal(result.modes[0].status,"published");
        assert.equal(result.modes[0].publication.attempts,2);
        assert.equal(result.modes[1].status,"skipped");
        const now=read("regular");
        assert.ok(now.generated_at>old.generated_at);
        assert.ok(JSON.parse(now.achievements_json).some(x=>x.ach_id==="fresh_once"&&x.owners===1));
        assert.ok(indexed().some(x=>x.aid===1&&x.ach_id==="fresh_once"));
        assert.equal(owners().generated_at,now.generated_at);
        assert.equal(owners().total,now.total);
        assert.deepEqual(read("pve"),pve);
      } finally {
        writeFileSync(fixture.release(1),"");
        await pending.catch(()=>{});
      }
    });
    await t.test("three Regular source conflicts fail closed with no fourth calculation or publication", {skip:process.platform==="win32"},async()=>{
      staleRegular();
      const old=read("regular"), oldOwners=owners(), oldIndex=indexed(), pve=read("pve");
      const fixture=conflictWorker(dir,"three",worker,3);
      const pending=cycle(fixture.mock);
      const rejected=assert.rejects(pending,err=>{
        assert.equal(err.code,1);
        assert.deepEqual(JSON.parse(err.stdout).modes,[
          {mode:"regular",status:"failed",step:"commit",reason:"source_changed",attempts:3},
          {mode:"pve",status:"skipped"}]);
        return true;
      });
      rejected.catch(()=>{});
      try {
        for(let n=1;n<=3;n++)await changeAfterEstimate(fixture,n,"conflict_"+n);
        await rejected;
        assert.equal(fixture.count(),3);
        assert.deepEqual(read("regular"),old);
        assert.deepEqual(owners(),oldOwners);
        assert.deepEqual(indexed(),oldIndex);
        assert.deepEqual(read("pve"),pve);
      } finally {
        for(let n=1;n<=3;n++)writeFileSync(fixture.release(n),"");
        await pending.catch(()=>{});
      }
    });
    await t.test("competing Regular publication pointer is not a retryable source conflict", {skip:process.platform==="win32"},async()=>{
      staleRegular();
      const pve=read("pve"), oldOwners=owners(), oldIndex=indexed(), fixture=conflictWorker(dir,"pointer",worker,1);
      const pending=cycle(fixture.mock);
      const rejected=assert.rejects(pending,err=>{
        assert.equal(err.code,1);
        assert.deepEqual(JSON.parse(err.stdout).modes,[
          {mode:"regular",status:"failed",step:"commit",reason:"pointer_changed",attempts:1},
          {mode:"pve",status:"skipped"}]);
        return true;
      });
      rejected.catch(()=>{});
      try {
        for(let i=0;i<500&&!existsSync(fixture.marker(1));i++)await sleep(10);
        assert.ok(existsSync(fixture.marker(1)));
        db.exec("UPDATE achievement_baseline_publications SET generation=generation+1 WHERE mode='regular'");
        const competing=read("regular");
        writeFileSync(fixture.release(1),"");
        await rejected;
        assert.equal(fixture.count(),1);
        assert.deepEqual(read("regular"),competing);
        assert.deepEqual(owners(),oldOwners);
        assert.deepEqual(indexed(),oldIndex);
        assert.deepEqual(read("pve"),pve);
      } finally {
        writeFileSync(fixture.release(1),"");
        await pending.catch(()=>{});
      }
    });
    await t.test("the standalone owners writer wins without a second Regular calculation", {skip:process.platform==="win32"},async()=>{
      staleRegular();
      const pve=read("pve"), old=read("regular"), oldOwners=owners();
      const fixture=conflictWorker(dir,"owners-pointer",worker,1),pending=cycle(fixture.mock);
      const rejected=assert.rejects(pending,err=>{
        assert.equal(err.code,1);
        assert.deepEqual(JSON.parse(err.stdout).modes,[
          {mode:"regular",status:"failed",step:"commit",reason:"pointer_changed",attempts:1},
          {mode:"pve",status:"skipped"}]);
        return true;
      });
      rejected.catch(()=>{});
      try {
        for(let i=0;i<500&&!existsSync(fixture.marker(1));i++)await sleep(10);
        assert.ok(existsSync(fixture.marker(1)));
        const winner=JSON.parse((await exec(rustBackendBinary(),["publish-regular-risk-owners",file],
          {env:{PATH:""},encoding:"utf8",timeout:20_000})).stdout);
        const winnerOwners=owners(),winnerIndex=indexed();
        assert.equal(winnerOwners.generated_at,winner.generatedAt);
        assert.notDeepEqual(winnerOwners,oldOwners);
        writeFileSync(fixture.release(1),"");
        await rejected;
        assert.equal(fixture.count(),1);
        assert.deepEqual(read("regular"),old);
        assert.deepEqual(owners(),winnerOwners);
        assert.deepEqual(indexed(),winnerIndex);
        assert.deepEqual(read("pve"),pve);
      } finally {
        writeFileSync(fixture.release(1),"");
        await pending.catch(()=>{});
      }
    });
    await t.test("direct Regular opt-in repeats only fresh conflict calculations", {skip:process.platform==="win32"},async()=>{
      const pve=read("pve"), fixture=conflictWorker(dir,"direct",worker,1);
      const pending=exec(rustBackendBinary(),["publish-regular-achievement-baseline",file,fixture.mock,"--retry-source-changed"],
        {env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
      pending.catch(()=>{});
      try {
        await changeAfterEstimate(fixture,1,"fresh_direct");
        const result=await pending;
        assert.equal(fixture.count(),2);
        assert.equal(result.attempts,2);
        assert.ok(JSON.parse(read("regular").achievements_json).some(x=>x.ach_id==="fresh_direct"));
        assert.ok(indexed().some(x=>x.aid===1&&x.ach_id==="fresh_direct"));
        assert.equal(owners().generated_at,read("regular").generated_at);
        await assert.rejects(exec(rustBackendBinary(),["publish-pve-achievement-baseline",file,worker,"--retry-source-changed"],
          {env:{PATH:""},encoding:"utf8",timeout:20_000}),e=>e.code===2);
        assert.deepEqual(read("pve"),pve);
      } finally {
        writeFileSync(fixture.release(1),"");
        await pending.catch(()=>{});
      }
    });
    assert.deepEqual(source.prepare("SELECT * FROM progression_snapshots WHERE mode='seasonal'").all(),seasonal);
  } finally {
    try { source?.close(); } finally {
      try { db?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
