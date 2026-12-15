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
const cli=(args,cycle)=>exec(rustBackendBinary(),args,{
  env:{PATH:"",SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:cycle,SEASONAL_STARTS_AT:"10",SEASONAL_UPSTREAM_CONTRACT:"direct_profile"},
  encoding:"utf8",timeout:20_000,
}).then(({stdout})=>JSON.parse(stdout));
const sourceSchema=`
 CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,nickname TEXT,profile_updated_at INTEGER,
    pmc_deaths INTEGER,pmc_raids INTEGER,last_seen_at INTEGER,pmc_killed_pmc INTEGER,pvp_stats_version INTEGER,
    last_access_at INTEGER,leaderboard_activity_at INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER,
    pvp_stats_parser_version INTEGER,PRIMARY KEY(mode,cycle_id,aid));
 CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,
    prestige INTEGER,captured_at INTEGER,profile_updated_at INTEGER);
 CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);`;
function saved(db,scope){
  const current=db.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope=?").get(scope);
  const items=db.prepare("SELECT aid,nickname,status,source_revision,stats_json FROM leaderboard_members WHERE scope=? AND generation=? ORDER BY aid")
    .all(scope,current.generation);
  const ranked=db.prepare("SELECT sort,aid,ordinal FROM leaderboard_order WHERE scope=? AND generation=? ORDER BY sort,ordinal")
    .all(scope,current.generation);
  const row=db.prepare("SELECT params_json,ranked_count,group_count FROM leaderboard_generations WHERE scope=? AND generation=?")
    .get(scope,current.generation);
  const cursor=db.prepare("SELECT change_id FROM leaderboard_source_cursor WHERE mode=?").get(scope).change_id;
  return {current,items,ranked,params:JSON.parse(row.params_json),counts:[row.ranked_count,row.group_count],cursor};
}
function parity(source,target,cycle){
  const {params,items,ranked,counts}=saved(target,"seasonal:"+cycle);
  const data=Array.from(leaderboardSourceRows(source,params)).map(row=>materializeCandidate(row,{config:params,formula:params.formula}));
  assert.deepEqual(items.map(row=>[row.aid,row.nickname,row.status,row.source_revision,JSON.parse(row.stats_json).prestige]),
    data.map(({member})=>[member.aid,member.nickname,member.status,member.sourceRevision,member.stats.prestige]));
  assert.deepEqual(counts,["ranked","insufficient_sample"].map(status=>data.filter(({member})=>member.status===status).length));
  const order=data.flatMap(i=>i.orders);
  for(const sort of ["primary","score","kd","killsPerMatch","kills","hours"]){
    const comparator=(a,b)=>{for(let i=0;i<6;i++)if(a.key[i]!==b.key[i])return b.key[i]-a.key[i];return 0;};
    assert.deepEqual(ranked.filter(row=>row.sort===sort).map(row=>[row.aid,row.ordinal]),
      order.filter(row=>row.sort===sort).sort(comparator).map((row,i)=>[row.aid,i+1]));
  }
}

test("complete Seasonal native refresh uses only the configured cycle and protects the serving publication", {timeout:45_000},async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-seasonal-leaderboard-refresh-"));
  const file=join(dir,"profiles.db"),global=join(dir,"global.db"),publication=join(dir,"boards.db");
  const refresh=(cycle="current",active="current",destination=publication)=>cli([
    "refresh-leaderboard-seasonal",cycle,file,global,destination,"9500","6",
  ],active);
  let source, players, target;
  try{
    source = new DatabaseSync(file);
    players = new DatabaseSync(global);
    target = new DatabaseSync(publication);
    source.exec(sourceSchema+"INSERT INTO excluded_players VALUES (5);");
    players.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);INSERT INTO excluded_players VALUES (9);");
    source.prepare("ATTACH DATABASE ? AS players_db").run(global);
    await assert.rejects(refresh("archive"),/configured active cycle/);
    await assert.rejects(refresh(),/install-leaderboard-seasonal-journal/);
    await cli(["install-leaderboard-seasonal-journal",file],"current");
    for(const cycle of ["current","archive"]){
      for(let aid=1;aid<=105;aid++){
        const variant=cycle==="current"?0:1;
        source.prepare("INSERT INTO player_profiles VALUES ('seasonal',?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
          .run(cycle,aid,cycle+"-"+aid,12300+aid,aid%9+1,aid*5,13000,aid*2+variant,4,12500,
            aid===17?9800:12500,aid*1.5,Number(aid===13&&cycle==="current"),8);
        source.prepare("INSERT INTO progression_snapshots VALUES (null,'seasonal',?,?,?,?,?)")
          .run(cycle,aid,aid%5,13000,12300+aid);
      }
    }
    const a=await refresh("archive","archive");
    assert.equal(a.kind,"full");parity(source,target,"archive");
    const archived=saved(target,"seasonal:archive");
    const initial=await refresh();
    assert.equal(initial.fullReason,"initial");parity(source,target,"current");
    const previous=saved(target,"seasonal:current");
    assert.equal(previous.params.activityCutoffMs,10000);
    assert.ok(previous.items.every(row=>![5,9,13].includes(row.aid)));
    assert.equal(previous.items.find(row=>row.aid===17).status,"inactive");
    assert.equal(previous.params.nativeJournalRevision,1);
    source.exec("UPDATE player_profiles SET pmc_killed_pmc=900 WHERE cycle_id='current' AND aid=2; "+
      "DELETE FROM player_profiles WHERE cycle_id='current' AND aid=3; "+
      "UPDATE progression_snapshots SET prestige=9 WHERE cycle_id='current' AND aid=11; "+
      "UPDATE player_profiles SET nickname='archive only' WHERE cycle_id='archive' AND aid=21;");
    target.exec("CREATE TRIGGER blocked BEFORE INSERT ON leaderboard_order BEGIN SELECT RAISE(ABORT,'seasonal simulated failure'); END;");
    await assert.rejects(refresh(),/seasonal simulated failure/);assert.deepEqual(saved(target,"seasonal:current"),previous);
    target.exec("DROP TRIGGER blocked;");
    const next=await refresh();
    assert.equal(next.kind,"incremental");assert.equal(next.generation,initial.generation);assert.equal(next.changedMembers,3);
    parity(source,target,"current");
    assert.deepEqual(saved(target,"seasonal:archive"),archived);
    assert.ok(saved(target,"seasonal:current").cursor>previous.cursor);
    players.exec("INSERT INTO excluded_players VALUES (14);");
    source.exec("UPDATE player_profiles SET confirmed_banned=1 WHERE cycle_id='current' AND aid=16;");
    assert.equal((await refresh()).fullReason,"exclusions");parity(source,target,"current");
    source.exec("DROP TRIGGER leaderboard_seasonal_profile_update; "+
      "UPDATE player_profiles SET nickname='after gap' WHERE cycle_id='current' AND aid=19;");
    await assert.rejects(refresh(),/repair stale triggers/);
    await cli(["install-leaderboard-seasonal-journal",file],"current");
    assert.equal((await refresh()).fullReason,"journal_revision");parity(source,target,"current");
    await assert.rejects(refresh("current","current",global),/exclusion database as its destination/);
  } finally {
    try { target?.close(); } finally {
      try { source?.close(); } finally {
        try { players?.close(); } finally {
          removeClosedFixture(t, dir);
        }
      }
    }
  }
});
