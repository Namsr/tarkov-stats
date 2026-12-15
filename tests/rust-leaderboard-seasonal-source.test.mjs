import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { leaderboardSourceRows } from "../lib/leaderboard/source.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const cli=(cycle,source,players,aid)=>exec(rustBackendBinary(),[
  "read-leaderboard-seasonal-source",cycle,source,players,...(aid===undefined?[]:[String(aid)]),
],{env:{PATH:""},encoding:"utf8",timeout:10_000}).then(({stdout})=>stdout.split("\n").filter(Boolean).map(s=>JSON.parse(s)));

test("native Seasonal candidates match older and current source SQLite by cycle with global exclusions",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-seasonal-leaderboard-source-"));
  function file(name){return join(dir,name);}
  const global=file("Global excludes # with spaces.sqlite");
  let players, old, modern;
  try{
    players = new DatabaseSync(global);
    old = new DatabaseSync(file("old.sqlite"));
    modern = new DatabaseSync(file("modern.sqlite"));
    players.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);INSERT INTO excluded_players VALUES (5),(17);");
    const core="mode TEXT,cycle_id TEXT,aid INTEGER,nickname TEXT,profile_updated_at INTEGER,pmc_raids INTEGER,pmc_deaths INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER";
    const extra=",pmc_killed_pmc INTEGER,pvp_stats_version INTEGER,pvp_stats_parser_version INTEGER,leaderboard_activity_at INTEGER";
    old.exec("CREATE TABLE player_profiles("+core+");");
    modern.exec("CREATE TABLE player_profiles("+core+extra+");"+
      "CREATE TABLE leaderboard_seasonal_profile_changes(cycle_id TEXT, aid INTEGER,revision INTEGER,PRIMARY KEY(cycle_id,aid));"+
      "CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,prestige INTEGER);");
    for(const db of [old,modern]){
      db.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);INSERT INTO excluded_players VALUES (7),(23);");
      db.prepare("ATTACH DATABASE ? AS players_db").run(global);
    }
    const before=[old,modern,players].map(db=>db.prepare("PRAGMA data_version").get().data_version);
    for(const [mode,cycles] of [["seasonal",["current","closed_42"]],["pve",["current"]]]){
      for(const cycle of cycles){
        for(let aid=1;aid<=39;aid++){
          const base=[mode,cycle,aid,aid%8===0?null:"Игрок "+aid,12300+aid,aid%10===0?0:aid*5,
            aid%7===0?null:aid%10,aid%5===0?null:aid*1.5,Number(aid===12&&cycle==="current")];
          const opts=[aid%4===0?null:aid*2,aid%6===0?0:3,aid%5===0?0:8,aid%8===0?null:11200+aid];
          old.prepare("INSERT INTO player_profiles VALUES (?,?,?,?,?,?,?,?,?)").run(...base);
          modern.prepare("INSERT INTO player_profiles VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)").run(...base,...opts);
          if(mode!=="seasonal"){
            modern.prepare("INSERT INTO progression_snapshots VALUES (null,?,?,?,?,?)").run(mode,cycle,aid,23000,99);
            continue;
          }
          modern.prepare("INSERT INTO leaderboard_seasonal_profile_changes VALUES (?,?,?)").run(cycle,aid,cycle==="current"?aid*2:aid*6);
          for(const [at,n] of [[12200,4],[13100,7],[13100,9],[13500,-1],[14000,null]]){
            modern.prepare("INSERT INTO progression_snapshots VALUES (null,?,?,?,?,?)").run(mode,cycle,aid,at,n==null?n:n+Number(cycle!=="current"));
          }
        }
      }
    }
    for(const [name,db] of [["old.sqlite",old],["modern.sqlite",modern]]){
      for(const cycle of ["current","closed_42","missing"]){
        for(const aid of [undefined,1,5,7,12,23,39,99]){
          const expected=Array.from(leaderboardSourceRows(db,{mode:"pvp-season",cycleId:cycle},aid));
          assert.deepEqual(await cli(cycle,file(name),global,aid),expected,name+":"+cycle+":"+String(aid));
        }
      }
    }
    const sample=(await cli("current",file("modern.sqlite"),global,3))[0];
    assert.equal(sample.prestige,9);assert.equal(sample.sourceRevision,6);
    assert.deepEqual([old,modern,players].map(db=>db.prepare("PRAGMA data_version").get().data_version),before);
    await assert.rejects(cli("current",file("modern.sqlite"),file("not-found.sqlite")),/distinct existing/);
    await assert.rejects(cli("../current",file("modern.sqlite"),global),/read-leaderboard-seasonal-source/);
    await assert.rejects(cli("current",file("modern.sqlite"),global,0),/invalid Seasonal/);
    assert.equal(existsSync(file("not-found.sqlite")),false);
  } finally {
    try { old?.close(); } finally {
      try { modern?.close(); } finally {
        try { players?.close(); } finally {
          removeClosedFixture(t, dir);
        }
      }
    }
  }
});
