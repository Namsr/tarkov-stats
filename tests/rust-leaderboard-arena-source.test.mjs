import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { leaderboardSourceRows, arenaTabCounts } from "../lib/leaderboard/source.ts";
import { storeArenaHistoryPayloadGroup } from "../lib/arena/history-payloads.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec=promisify(execFile);
const CUTOFF=1_796_904_000_000;
const ARENA_MODES=["blastGang","teamFight","lastHero","checkpoint","shootOutDuo"];
const cli=(file,mode,period,aid)=>exec(rustBackendBinary(),[
  "read-leaderboard-arena-source",mode,period,file,String(CUTOFF),...(aid===undefined?[]:[String(aid)]),
],{env:{PATH:""},encoding:"utf8",timeout:10_000}).then(({stdout})=>stdout.split("\n").filter(Boolean).map(s=>JSON.parse(s)));

test("native Arena seeds and era tabs match TS across complete, partial, missing and compressed snapshots", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-arena-leaderboard-source-"));
  t.after(()=>removeClosedFixture(t,dir));
  const modernPath=join(dir,"current + #.db"),oldPath=join(dir,"old.db");
  const schemas=[];
  try{
    schemas.push([modernPath,new DatabaseSync(modernPath),true]);
    schemas.push([oldPath,new DatabaseSync(oldPath),false]);
    for(const [path,db,modern] of schemas){
      const base="aid INTEGER,arena_mode TEXT,upstream_version INTEGER,parser_version INTEGER,fetched_at INTEGER,"+
        (modern?"gameplay_activity_at":"last_played_at")+" INTEGER,games_count INTEGER,kills INTEGER,deaths INTEGER,hours REAL,raw_json TEXT";
      db.exec("CREATE TABLE arena_mode_stats("+base+(modern?",best_arp REAL,current_arp REAL":"")+",PRIMARY KEY(aid,arena_mode));"+
        "CREATE TABLE mode_players(mode TEXT,aid INTEGER,nickname TEXT,PRIMARY KEY(mode,aid));"+
        "CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);INSERT INTO excluded_players VALUES (9);");
      if(modern)db.exec("CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats WHERE 0;"+
        "CREATE TABLE leaderboard_profile_changes(change_id INTEGER PRIMARY KEY,mode TEXT,aid INTEGER,revision INTEGER,UNIQUE(mode,aid));");
      const payload=JSON.stringify({sourceCounters:{Counters:{Items:[{Key:["BestArp"],Value:1900}]}},padding:"test".repeat(900)});
      const grouped=modern?storeArenaHistoryPayloadGroup(db,[payload])?.[0]:payload;
      assert.ok(grouped);
      const n=modern?13:11;
      const placeholders=Array(n).fill("?").join(",");
      const insert=db.prepare("INSERT INTO arena_mode_stats VALUES("+placeholders+")");
      const history=modern&&db.prepare("INSERT INTO arena_mode_stats_history VALUES("+placeholders+")");
      for(let aid=1;aid<=35;aid++){
        if(aid%4!==0)db.prepare("INSERT INTO mode_players VALUES('arena',?,?)").run(aid,"Игрок "+aid);
        db.prepare("INSERT INTO mode_players VALUES('pve',?,?)").run(aid,"PvE "+aid);
        if(modern)db.prepare("INSERT INTO leaderboard_profile_changes VALUES(?,'arena',?,?),(?,'pve',?,?)")
          .run(aid*2,aid,aid*7,aid*2-1,aid,aid*4);
        for(const [index,mode] of ["overall",...ARENA_MODES].entries()){
          if(aid%13===0&&mode==="overall" || aid%(index+7)===0&&mode!=="overall")continue;
          const baseRow=[aid,mode,2,5,CUTOFF+(aid%6!==0?1000:-1000),aid%3===0?null:CUTOFF-10000,
            aid%8===0?null:30+aid,aid*3,aid%6,50+aid,aid%5===1?grouped:"{}"];
          const current=[...baseRow,...(modern?[aid%5===1?null:1300+aid,aid%7===0?900+aid:null]:[])];
          insert.run(...current);
          if(!modern||aid%7===0||aid===34&&mode==="overall")continue;
          const prev=[...current];
          prev[2]=1;prev[3]=4;prev[4]=CUTOFF-100;
          prev[5]=null;prev[6]=aid%9===1?null:12+aid;prev[7]=aid*2;prev[9]=20+aid;
          prev[10]=aid===1?grouped:"{}";prev[11]=aid===1?null:1100+aid;prev[12]=null;
          history.run(...prev);
          if(aid===1){
            const loser=[...prev];loser[2]=0;loser[4]=CUTOFF-1;loser[7]=777;
            history.run(...loser);
            const lowerParser=[...prev];lowerParser[3]=3;lowerParser[4]=CUTOFF-2;lowerParser[7]=851;
            history.run(...lowerParser);
          }
        }
      }
      const version=db.prepare("PRAGMA data_version").get().data_version;
      for(const period of ["before-pve","after-pve"]){
        const byPeriod={arenaPeriod:period,arenaScanCutoffMs:CUTOFF};
        const [tabs]=await cli(path,"tabs",period);
        assert.deepEqual(tabs,arenaTabCounts(db,byPeriod));
        for(const mode of ARENA_MODES){
          for(const aid of [undefined,1,7,9,13,35,99]){
            const rows=Array.from(leaderboardSourceRows(db,{...byPeriod,mode:"arena",arenaMode:mode},aid));
            assert.deepEqual(await cli(path,mode,period,aid),rows,[modern,period,mode,aid].join(":"));
          }
        }
      }
      if(modern){
        const [first]=await cli(path,"blastGang","before-pve",1);
        assert.equal(first.bestArp,1900);assert.equal(first.sourceRevision,7);assert.equal(first.kills,2);
      }
      assert.equal(db.prepare("PRAGMA data_version").get().data_version,version);
    }
    const absent=join(dir,"absent.db");await assert.rejects(cli(absent,"blastGang","before-pve"),/existing players/);
    await assert.rejects(cli(modernPath,"overall","before-pve"),/invalid Arena leaderboard source selection/);
    await assert.rejects(cli(modernPath,"tabs","after-pve",1),/invalid Arena leaderboard source selection/);
    assert.equal(existsSync(absent),false);
  }finally{for(const [,db] of schemas)db.close();}
});
