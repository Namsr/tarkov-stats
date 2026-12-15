import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join,resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if(specifier.startsWith("@/")) return {shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href};
    return nextResolve(specifier,context);
  },
});
const { selectWarmupCandidates }=await import("../scripts/warmup-leaderboard-profiles.mjs");

test("actual Rust parser-debt CLI matches the old scan, with read-only bounded continuations",(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-parser-scan-"));
  t.after(()=>removeClosedFixture(t,dir));
  const file=join(dir,"players ? db"),history=join(dir,"progression # db"),input=join(dir,"options.json");
  const players=new DatabaseSync(file);
  let progression;
  try{
    progression=new DatabaseSync(history);
    players.exec(`
      CREATE TABLE players(aid INTEGER PRIMARY KEY,profile_updated_at INTEGER);
      CREATE TABLE mode_players(mode TEXT,aid INTEGER,profile_updated_at INTEGER,stats_json TEXT,PRIMARY KEY(mode,aid));
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT,upstream_version INTEGER,parser_version INTEGER);
      INSERT INTO players VALUES(1,100),(2,200),(3,300),(11,1100),(12,1200);
      INSERT INTO excluded_players VALUES (12),(18);
      INSERT INTO mode_players VALUES
      ('pve',5,0,'{}'),('pve',6,600,'broken'),('pve',7,700,'{"pvpStatsParserVersion":2}'),
      ('arena',13,1300,'{}'),('arena',14,1400,'{}'),('arena',15,1500,'{}'),('arena',18,1800,'{}');
      INSERT INTO arena_mode_stats VALUES
      (13,'overall',1234,5),(13,'blastGang',1300,5),(13,'teamFight',1300,5),
      (13,'lastHero',1300,5),(13,'checkpoint',1300,5),(13,'shootOutDuo',1300,5),
      (14,'overall',1490,5),(14,'blastGang',1490,5),
      (15,'overall',1501,2);`);
    progression.exec(`
      CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,stats_json TEXT);
      CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,pvp_stats_parser_version INTEGER,confirmed_banned INTEGER,
        PRIMARY KEY(mode,cycle_id,aid));
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
      INSERT INTO progression_snapshots VALUES
       (1,'regular','persistent',1,100,'{"pvpStatsParserVersion":2}'),
       (2,'regular','persistent',2,199,'{"pvpStatsParserVersion":2}'),
       (3,'regular','persistent',3,300,'{"pvpStatsParserVersion":0}');
      INSERT INTO player_profiles VALUES
       ('seasonal','s1',17,1700,1,0),('seasonal','s1',18,1800,0,0),('seasonal','archive',19,1900,0,0),
       ('seasonal','s1',20,2000,0,0),('seasonal','s1',21,2100,0,1),('seasonal','s1',22,2200,0,0);
      INSERT INTO excluded_players VALUES(20);`);
    const scope="s1",pveVersions={5:500};
    const checkpoint={modes:{regular:{scanAid:null,lastAid:2},pve:{scanAid:5},arena:{lastAid:14}},
      skipped:{"regular:persistent:11:1100:parser-2":1,"pvp-season:s1:22:2200:parser-1":false}};
    players.prepare("ATTACH DATABASE ? AS progression_scan").run(history);
    const before=[players.prepare("PRAGMA data_version").get(),progression.prepare("PRAGMA data_version").get()];
    const run=(mode,cycle,options={},limit=20,scanLimit=100)=>
    {
      writeFileSync(input,JSON.stringify(options));
      return JSON.parse(execFileSync(rustBackendBinary(),[
        "scan-profile-parser-debt",file,history,mode,cycle,input,String(limit),String(scanLimit),
      ],{env:{PATH:""},encoding:"utf8",timeout:5000}));
    };
    for(const mode of ["regular","pve","arena","pvp-season"]){
      const cycle=mode==="pvp-season"?scope:"-";
      const expected=selectWarmupCandidates(players,scope,new Map([[5,500]]),[mode],{checkpoint});
      const all=run(mode,cycle,{checkpoint,pveVersions});
      assert.equal(all.completeScan,true,mode);
      assert.deepEqual(all.candidates,expected,mode);
      let cursor=null;const collected=[];
      for(let page=0;page<20;page++){
        const next=run(mode,cycle,{checkpoint,pveVersions,cursor},1,2);
        collected.push(...next.candidates);
        if(next.completeScan){cursor=null;break;}
        cursor=next.nextCursor;
        assert.ok(cursor);
      }
      assert.equal(cursor,null,"continuation eventually covers the whole identity range once");
      assert.deepEqual(collected,expected,"chunked scan has no missing/duplicate candidates");
    }
    const pve=run("pve","-");
    assert.equal(pve.needsPveVersions,true);
    assert.ok(!pve.candidates.some(item=>item.aid===5));
    assert.throws(()=>run("pvp-season","../bad"),/invalid parser scan cycle/);
    assert.throws(()=>run("regular","-",{cursor:{pivot:10,after:2,wrapped:false}}),/invalid bounded scan cursor/);
    assert.deepEqual([players.prepare("PRAGMA data_version").get(),progression.prepare("PRAGMA data_version").get()],before);
  }finally{try{progression?.close();}finally{players.close();}}
});
