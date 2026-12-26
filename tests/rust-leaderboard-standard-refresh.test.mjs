import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { materializeCandidate } from "../lib/leaderboard/materialize.ts";
import { leaderboardSourceRows } from "../lib/leaderboard/source.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const cli=(command,...args)=>exec(rustBackendBinary(),[command,...args],{env:{PATH:""},encoding:"utf8",timeout:20_000})
  .then(({stdout})=>JSON.parse(stdout));
const sourceSchema=`
  CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,
    hours REAL,pvp_stats_known INTEGER,pmc_killed_pmc INTEGER,last_played_at INTEGER,pvp_stats_version INTEGER,
    prestige INTEGER,fetched_at INTEGER);
  CREATE TABLE mode_players AS SELECT 'pve' AS mode,players.*,'{}' AS stats_json FROM players;
  CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);`;
const save=(source,aid,matches,kills,deaths,mode="regular")=>{
  const base=[aid,"P"+aid,11_000+aid,deaths,matches,100+aid,1,kills,12_000,4,0,13_000];
  if(mode==="regular")source.prepare("INSERT INTO players VALUES(?,?,?,?,?,?,?,?,?,?,?,?)").run(...base);
  else source.prepare("INSERT INTO mode_players VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,'{}')").run(mode,...base);
};
function serving(db,scope){
  const current=db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope=?").get(scope);
  const gen=db.prepare("SELECT * FROM leaderboard_generations WHERE scope=? AND generation=?").get(scope,current.generation);
  const params=JSON.parse(gen.params_json);
  const members=db.prepare("SELECT aid,nickname,status,score,source_fingerprint,source_revision,stats_json FROM leaderboard_members"+
    " WHERE scope=? AND generation=? ORDER BY aid").all(scope,current.generation);
  const ranking=db.prepare("SELECT aid,sort,ordinal FROM leaderboard_order WHERE scope=? AND generation=? ORDER BY sort,ordinal")
    .all(scope,current.generation);
  const cursor=db.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode=?").get(scope).change_id;
  return {current,params,members,ranking,cursor,counts:[gen.ranked_count,gen.group_count]};
}
function parity(source,target,mode){
  const {params,members,ranking,counts}=serving(target,mode);
  const candidates=Array.from(leaderboardSourceRows(source,params)).map(row=>materializeCandidate(row,{config:params,formula:params.formula}));
  assert.deepEqual(members.map(row=>[row.aid,row.nickname,row.status,row.source_fingerprint,row.source_revision]),
    candidates.map(({member})=>[member.aid,member.nickname,member.status,member.sourceFingerprint,member.sourceRevision]));
  for(let i=0;i<candidates.length;i++){
    const expected=candidates[i].member;
    const rust=members[i];
    assert.ok(rust.score===expected.score||Math.abs(rust.score-expected.score)<1e-10);
    const stats=JSON.parse(rust.stats_json);
    const {performanceScore,...unchanged}=expected.stats;
    const {performanceScore:actual,...stored}=stats;
    assert.deepEqual(stored,unchanged);
    assert.ok(actual===performanceScore||Math.abs(actual-performanceScore)<1e-10);
  }
  const orders=candidates.flatMap(({orders})=>orders);
  for(const sort of ["primary","score","kd","killsPerMatch","kills","hours"]){
    const sortKey=(a,b)=>{for(let i=0;i<6;i++)if(a.key[i]!==b.key[i])return b.key[i]-a.key[i];return 0;};
    assert.deepEqual(ranking.filter(row=>row.sort===sort).map(row=>[row.aid,row.ordinal]),
      orders.filter(row=>row.sort===sort).sort(sortKey).map((row,i)=>[row.aid,i+1]),sort);
  }
  assert.deepEqual(counts,["ranked","insufficient_sample"].map(status=>candidates.filter(({member})=>member.status===status).length));
}

test("complete native refresh safely chooses full vs incremental and matches TS visible ranks", {timeout:45_000},async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-standard-leaderboard-refresh-"));
  const file=join(dir,"profiles.db"),publication=join(dir,"boards.db");
  const refresh=(mode,min="6")=>cli("refresh-leaderboard-standard",mode,file,publication,"10000",min);
  let source, target;
  try{
    source = new DatabaseSync(file);
    target = new DatabaseSync(publication);
    source.exec(sourceSchema);
    await assert.rejects(refresh("regular"),/install-leaderboard-profile-journal/);
    await cli("install-leaderboard-profile-journal",file);
    for(let i=1;i<=180;i++){
      save(source,i,i*3,2*i+6,10+i%6);
      if(i<=120)save(source,i,20+i*3,4*i+1,6+i%10,"pve");
    }
    const pvpInitial=await refresh("regular"),pveInitial=await refresh("pve");
    assert.equal(pvpInitial.fullReason,"initial");assert.equal(pveInitial.kind,"full");
    assert.equal(serving(target,"regular").params.nativeJournalRevision,1);
    parity(source,target,"regular");parity(source,target,"pve");
    const pveBefore=serving(target,"pve");
    const previous=serving(target,"regular");
    source.exec("UPDATE players SET nickname='Новый ник', pmc_killed_pmc=2000 WHERE aid=2; "+
      "DELETE FROM players WHERE aid=4; UPDATE players SET pmc_raids=18 WHERE aid=76; "+
      "UPDATE mode_players SET pmc_killed_pmc=2000 WHERE mode='pve' AND aid=4;");
    save(source,250,100,75,0);
    target.exec("CREATE TRIGGER simulated_delta_failure BEFORE INSERT ON leaderboard_order BEGIN SELECT RAISE(ABORT,'delta unavailable'); END;");
    await assert.rejects(refresh("regular"),/delta unavailable/);
    assert.deepEqual(serving(target,"regular"),previous);
    target.exec("DROP TRIGGER simulated_delta_failure");
    const delta=await refresh("regular");assert.equal(delta.kind,"incremental");assert.equal(delta.changedMembers,4);
    assert.equal(delta.generation,pvpInitial.generation);
    const now=serving(target,"regular");
    assert.deepEqual(now.params.formula,previous.params.formula);
    assert.ok(now.cursor>previous.cursor);
    assert.deepEqual(serving(target,"pve"),pveBefore);
    parity(source,target,"regular");
    const nextPve=await refresh("pve");
    assert.equal(nextPve.kind,"incremental");assert.equal(nextPve.changedMembers,1);
    parity(source,target,"pve");
    const stable=await refresh("regular");
    assert.equal(stable.changedMembers,0);assert.equal(stable.touchedSorts,0);
    assert.equal(stable.generation,delta.generation);
    assert.equal(stable.generatedAt,serving(target,"regular").current.generated_at);
    assert.ok(stable.generatedAt>delta.generatedAt,"an unchanged incremental refresh can advance the timestamp alone");
    source.exec("INSERT INTO excluded_players VALUES (100);");
    assert.equal((await refresh("regular")).fullReason,"exclusions");parity(source,target,"regular");
    assert.equal((await refresh("regular","50")).fullReason,"config");parity(source,target,"regular");
    source.exec("DROP TRIGGER trg_players_leaderboard_change_update; UPDATE players SET nickname='After gap' WHERE aid=11;");
    await assert.rejects(refresh("regular","50"),/repair stale triggers/);
    assert.equal((await cli("install-leaderboard-profile-journal",file)).journalRevision,2);
    assert.equal((await refresh("regular","50")).fullReason,"journal_revision");parity(source,target,"regular");
  } finally {
    try { target?.close(); } finally {
      try { source?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});

test("native refresh recalibrates an unavailable reference only when a source change creates it",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-refresh-reference-"));
  const file=join(dir,"profiles.db"),publication=join(dir,"boards.db");
  const refresh=()=>cli("refresh-leaderboard-standard","regular",file,publication,"10000","6");
  let source, target;
  try{
    source = new DatabaseSync(file);
    target = new DatabaseSync(publication);
    source.exec(sourceSchema);
    await cli("install-leaderboard-profile-journal",file);
    save(source,1,7,5,4);
    assert.equal((await refresh()).kind,"full");
    assert.equal(serving(target,"regular").params.formula,null);
    assert.equal((await refresh()).kind,"incremental");
    save(source,2,6,6,5);
    assert.equal((await refresh()).changedMembers,1);
    assert.equal(serving(target,"regular").params.formula,null);
    save(source,3,44,55,14);
    assert.equal((await refresh()).fullReason,"reference_available");
    parity(source,target,"regular");
    assert.ok(serving(target,"regular").members.every(row=>row.status==="ranked"));
  } finally {
    try { target?.close(); } finally {
      try { source?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
