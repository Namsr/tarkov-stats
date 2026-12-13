import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { registerHooks } from "node:module";
import { createArenaSeasonalFixture } from "./fixtures/rust-arena-seasonal-data.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import test from "node:test";

registerHooks({resolve(specifier,context,nextResolve) {
  try {return nextResolve(specifier,context);}
  catch(error) {
    if(specifier.startsWith(".")&&!/\.[cm]?[jt]sx?$/.test(specifier)) return nextResolve(specifier+".ts",context);
    throw error;
  }
}});

test("native Arena risk scores and stored publication match the existing display-only model",{timeout:30000},async(t)=>{
  const f=await createArenaSeasonalFixture("native-arena-risk-");
  t.after(()=>{f.close();try{rmSync(f.directory,{force:true,recursive:true});}catch{/* Next can keep its handles on Windows. */}});
  const { getArenaProfileRisk, getStoredArenaProfileRisk }=await import("../lib/arena/service.ts");
  const notNode={};
  if(process.platform!=="win32"){
    const nice=["/usr/bin/nice","/bin/nice"].find(existsSync);
    assert.ok(nice);
    const bin=join(f.directory,"only-nice");
    mkdirSync(bin);
    symlinkSync(nice,join(bin,"nice"));
    notNode.PATH=bin;
  }
  const env={...process.env,...notNode,RUST_COHORT_BIN:rustCohortBinary()};
  const worker=(aid,at)=>{
    const checked=spawnSync(rustCohortBinary(),[],{env,encoding:"utf8",timeout:10000,
      input:JSON.stringify({version:1,id:1,args:[{kind:"arena_risk",args:[aid,at]}]})+"\n"});
    assert.equal(checked.status,0,checked.stderr);
    const frame=JSON.parse(checked.stdout.trim());
    assert.equal(frame.error,undefined,checked.stdout);
    assert.ok(Object.hasOwn(frame,"result"),checked.stdout);
    return frame.result;
  };
  const publish=(aid,at)=>{
    const checked=spawnSync(rustBackendBinary(),["refresh-arena-risk",String(aid),String(at)],{env,encoding:"utf8",timeout:10000});
    assert.equal(checked.status,0,checked.stderr);
    return checked.stdout.trim().split("\n").map(line=>JSON.parse(line)).at(-1);
  };
  const now=Date.now(), aid=901;
  const target=(mode,extra={})=>({aid,arena_mode:mode,hours:100,games_count:100,
    kd_ratio:7,win_rate:88,headshot_rate:51,kills_per_match:29,damage_per_match:1500,
    upstream_version:now-6000,fetched_at:now-2000,...extra});
  f.seedArena([target("overall"),target("teamFight"),target("lastHero"),target("checkpoint"),
    target("blastGang"),target("shootOutDuo",{parser_version:4})]);
  const peers=[];
  function group(mode,count,hours,matches,offset){
    for(let i=0;i<count;i++)peers.push({aid:offset+i,arena_mode:mode,hours:hours+i%3,games_count:matches+i%3,
      kd_ratio:.85+i/100,win_rate:i%10===0?null:34+i/10,
      kills_per_match:3+i/10,damage_per_match:420,upstream_version:now-5000});
  }
  group("overall",105,400,130,1000);
  group("teamFight",48,100,100,1200);
  group("teamFight",20,220,220,1260);
  group("lastHero",18,100,100,1300);
  group("lastHero",20,112,112,1320);
  group("checkpoint",42,500,700,1400);
  group("blastGang",12,110,110,1500);
  // Removed and old-parser profiles are not peers.
  peers.push({...peers[0],aid:1550,arena_mode:"lastHero",hours:100,games_count:100,kd_ratio:9},
    {...peers[1],aid:1552,arena_mode:"teamFight",hours:100,games_count:100,parser_version:4});
  f.seedArena(peers);
  f.playersDb.prepare("INSERT INTO excluded_players(aid,reason,created_at) VALUES(1550,'fixture',?)").run(now);
  // Also compare the no-matches overall DTO, missing target and excluded target.
  const second=902;
  f.seedArena([{...target("overall"),aid:second,games_count:0},{...target("teamFight"),aid:second,games_count:1}]);
  const selected=await getArenaProfileRisk(aid);
  assert.ok(selected);
  assert.equal(selected.overall.metrics.damage_per_match.reason,"zero_std");
  assert.deepEqual(selected.modes.map(row=>[row.mode,row.peerCount,row.percent]),[
    ["teamFight",48,10],["lastHero",38,15],["checkpoint",42,30],["blastGang",12,30],["shootOutDuo",0,30],
  ]);
  assert.equal(selected.tier,"severe");
  for(const id of [aid,second,1550,777777]){
    const old=await getArenaProfileRisk(id);
    const value=worker(id,now+1000);
    if(old) old.freshness.evaluatedAt=now+1000;
    const check=(actual,expected,key)=> {
      if(typeof expected==="number"&&["std","z","mean","points"].includes(key)){
        assert.equal(typeof actual,"number");
        assert.ok(Math.abs(actual-expected)<=1e-12*Math.max(1,Math.abs(expected)),key+" "+actual+" != "+expected);
        return expected;
      }
      if(expected&&typeof expected==="object") for(const [name,wanted] of Object.entries(expected)) actual[name]=check(actual[name],wanted,name);
      return actual;
    };
    assert.deepEqual(check(value,old,""),old,"Arena display risk "+id);
  }
  const first=publish(aid,now+2000);
  assert.equal(first.published,true);
  const old=await getStoredArenaProfileRisk(aid);
  assert.deepEqual(old,first.risk);
  assert.equal(first.risk.freshness.evaluatedAt,now+2000);
  assert.equal(publish(aid,now+1000).published,false,"older evaluation cannot overwrite the current one");
  assert.deepEqual(await getStoredArenaProfileRisk(aid),old);
  assert.deepEqual(publish(1550,now+5000),{published:false,risk:null});
  const table=f.playersDb.prepare("SELECT name FROM sqlite_schema WHERE name IN ('admin_reviews','risk_evaluations','banned_accounts')").all();
  assert.deepEqual(table,[],"Arena display risk must not write moderation tables");
});
