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
test("native Regular and PvE ranking sources match old and current SQLite shapes", async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-source-"));
  function file(name){return join(dir,name);}
  let older, modern;
  try{
    older = new DatabaseSync(file("old.db"));
    modern = new DatabaseSync(file("current.db"));
    const core="aid INTEGER,nickname TEXT,profile_updated_at INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,pvp_stats_known INTEGER";
    older.exec("CREATE TABLE players("+core+"); CREATE TABLE mode_players(mode TEXT,"+core+",stats_json TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);");
    const slots=",pmc_killed_pmc INTEGER,last_played_at INTEGER,pvp_stats_version INTEGER,prestige INTEGER";
    modern.exec("CREATE TABLE players("+core+slots+"); CREATE TABLE mode_players(mode TEXT,"+core+slots+",stats_json TEXT); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE leaderboard_profile_changes(mode TEXT,aid INTEGER,revision INTEGER,PRIMARY KEY(mode,aid));");
    for(const db of [older,modern])db.exec("INSERT INTO excluded_players VALUES (5),(17)");
    for(let i=1;i<=29;i++){
      const values=[i,i%3===0?null:"Fixture "+i,12200+i,i%6===0?-1:i%9,i%7===0?null:i*7,
        i%9===0?null:i%8===0?-2:i*1.25,Number(i%4!==0)];
      const extras=[i%6===0?null:i*2,i%5===0?null:12000+i,i%7===0?0:4,i%9===0?-1:i%8];
      const json=JSON.stringify({pmcKilledPmc:i*12,lastPlayedAt:i%8===0?null:12000+i,pvpStatsVersion:i%5===0?null:4});
      older.prepare("INSERT INTO players VALUES(?,?,?,?,?,?,?)").run(...values);
      older.prepare("INSERT INTO mode_players VALUES('pve',?,?,?,?,?,?,?,?),('arena',?,?,?,?,?,?,?,?)").run(...values,json,...values,json);
      modern.prepare("INSERT INTO players VALUES(?,?,?,?,?,?,?,?,?,?,?)").run(...values,...extras);
      modern.prepare("INSERT INTO mode_players VALUES('pve',?,?,?,?,?,?,?,?,?,?,?,?),('arena',?,?,?,?,?,?,?,?,?,?,?,?)")
        .run(...values,...extras,json,...values,...extras,json);
      modern.prepare("INSERT INTO leaderboard_profile_changes VALUES('regular',?,?),('pve',?,?),('arena',?,?)")
        .run(i,i*8,i,i*9,i,i*11);
    }
    const before=[older,modern].map(db=>db.prepare("PRAGMA data_version").get().data_version);
    const read=(name,mode,aid)=>exec(rustBackendBinary(),[
      "read-leaderboard-standard-source",mode,file(name),...(aid===undefined?[]:[String(aid)]),
    ],{encoding:"utf8",timeout:10_000,env:{PATH:""}}).then(({stdout})=>stdout.split("\n").filter(Boolean).map(line=>JSON.parse(line)));
    for(const [name,db] of [["old.db",older],["current.db",modern]]){
      for(const mode of ["regular","pve"]){
        for(const aid of [undefined,6,5,8,90]){
          const expected=Array.from(leaderboardSourceRows(db,{mode},aid));
          assert.deepEqual(await read(name,mode,aid),expected,name+":"+mode+":"+String(aid));
        }
      }
    }
    assert.ok((await read("old.db","pve")).some(row=>row.kills>0&&row.sourceRevision===0));
    assert.deepEqual([older,modern].map(db=>db.prepare("PRAGMA data_version").get().data_version),before);
    await assert.rejects(read("missing.db","regular"),/unavailable/);
    await assert.rejects(read("current.db","arena"),/read-leaderboard-standard-source/);
    assert.equal(existsSync(file("missing.db")),false);
  } finally {
    try { older?.close(); } finally {
      try { modern?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
