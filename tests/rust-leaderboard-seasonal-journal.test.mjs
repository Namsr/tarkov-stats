import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { leaderboardChangeWindow } from "../lib/leaderboard/source.ts";
import { initializeSeasonalLeaderboardChangeJournal } from "../lib/seasonal/storage.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const cli=(file)=>exec(rustBackendBinary(),["install-leaderboard-seasonal-journal",file],{
  env:{PATH:""},encoding:"utf8",timeout:10_000,
}).then(({stdout})=>JSON.parse(stdout));
const sourceSchema=`
  CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,nickname TEXT,profile_updated_at INTEGER,
    pmc_deaths INTEGER,pmc_raids INTEGER,last_seen_at INTEGER,pmc_killed_pmc INTEGER,pvp_stats_version INTEGER,
    last_access_at INTEGER,leaderboard_activity_at INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER,unused INTEGER,
    PRIMARY KEY(mode,cycle_id,aid));
  CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,prestige INTEGER,captured_at INTEGER);`;
const schema=(db)=>db.prepare("SELECT name,sql FROM sqlite_schema WHERE name LIKE 'leaderboard_seasonal_%' OR "+
  "name='idx_leaderboard_seasonal_changes_cycle_change' ORDER BY name").all();
const revisions=(db)=>db.prepare("SELECT change_id,cycle_id,aid,revision FROM leaderboard_seasonal_profile_changes ORDER BY change_id").all();

test("native Seasonal journal is identical to TS across current and archived cycles and prestige writes",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-seasonal-journal-"));
  const file=join(dir,"profiles.db");
  let native, legacy;
  try{
    native = new DatabaseSync(file);
    legacy = new DatabaseSync(":memory:");
    native.exec(sourceSchema);legacy.exec(sourceSchema);
    initializeSeasonalLeaderboardChangeJournal(legacy);
    const fresh=await cli(file);
    assert.deepEqual(fresh,{journalCreated:true,indexChanged:true,updatedTriggers:[
      "leaderboard_seasonal_profile_insert","leaderboard_seasonal_profile_update","leaderboard_seasonal_profile_delete",
      "leaderboard_seasonal_snapshot_prestige_update"],journalRevision:1,fullRebuildRequired:true});
    assert.deepEqual(schema(native),schema(legacy));
    const version=native.prepare("PRAGMA data_version").get().data_version;
    assert.deepEqual(await cli(file),{journalCreated:false,indexChanged:false,updatedTriggers:[],journalRevision:1,fullRebuildRequired:false});
    assert.equal(native.prepare("PRAGMA data_version").get().data_version,version);
    const schemaVersion=native.prepare("PRAGMA schema_version").get().schema_version;
    assert.deepEqual(initializeSeasonalLeaderboardChangeJournal(native),{created:false});
    assert.equal(native.prepare("PRAGMA schema_version").get().schema_version,schemaVersion);
    const normal=["'seasonal'","'current'",2,"'test'",15,3,200,25,55,1,16,19,250,0,0];
    const inserts=(mode,cycle)=>"INSERT INTO player_profiles VALUES ("+[mode,cycle,...normal.slice(2)].join(",")+");";
    const changes=[
      inserts("'seasonal'","'current'"),inserts("'seasonal'","'archive'"),inserts("'pve'","'current'"),
      "UPDATE player_profiles SET unused=5 WHERE aid=2;",
      "UPDATE player_profiles SET leaderboard_activity_at=31 WHERE cycle_id='current';",
      "UPDATE player_profiles SET confirmed_banned=1 WHERE mode='seasonal' AND cycle_id='archive';",
      "INSERT INTO progression_snapshots VALUES(1,'seasonal','current',2,NULL,35),(2,'seasonal','archive',2,3,55),(3,'pve','current',2,1,65);",
      "UPDATE progression_snapshots SET prestige=9 WHERE id=1;",
      "UPDATE progression_snapshots SET prestige=NULL WHERE id=2;",
      "UPDATE progression_snapshots SET captured_at=75 WHERE id=1;",
      "UPDATE progression_snapshots SET prestige=8 WHERE id=3;",
      "DELETE FROM player_profiles WHERE cycle_id='archive';",
    ];
    for(const sql of changes){
      native.exec(sql);legacy.exec(sql);assert.deepEqual(revisions(native),revisions(legacy),sql);
      for(const cycle of ["current","archive","missing"])assert.deepEqual(
        leaderboardChangeWindow(native,"pvp-season",2,cycle),leaderboardChangeWindow(legacy,"pvp-season",2,cycle),cycle+":"+sql);
    }
    assert.deepEqual(revisions(native).map(row=>[row.cycle_id,row.revision]),[["current",3],["archive",4]]);
  } finally {
    try { native?.close(); } finally {
      try { legacy?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});

test("Seasonal repair increments only its own revision and is atomic if downstream SQLite fails",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-seasonal-journal-repair-"));
  const file=join(dir,"profiles.db");
  let native;
  try{
    native = new DatabaseSync(file);
    native.exec(sourceSchema);
    assert.equal((await cli(file)).journalRevision,1);
    native.exec("INSERT INTO player_profiles VALUES ('seasonal','archive',2,'test',15,3,200,25,55,1,16,19,250,0,0);");
    const rows=revisions(native);
    native.exec("DROP TRIGGER leaderboard_seasonal_profile_update; "+
      "CREATE TRIGGER leaderboard_seasonal_profile_update AFTER UPDATE ON player_profiles BEGIN SELECT 1; END; "+
      "DROP TRIGGER leaderboard_seasonal_snapshot_prestige_update; "+
      "CREATE TRIGGER stop_epoch BEFORE UPDATE ON leaderboard_native_seasonal_journal_state BEGIN SELECT RAISE(ABORT,'repair stopped'); END;");
    const before=schema(native);
    await assert.rejects(cli(file),/repair stopped/);
    assert.deepEqual(schema(native),before);assert.deepEqual(revisions(native),rows);
    native.exec("DROP TRIGGER stop_epoch;");
    const applied=await cli(file);
    assert.equal(applied.fullRebuildRequired,true);
    assert.equal(applied.journalRevision,2);
    assert.deepEqual(applied.updatedTriggers,["leaderboard_seasonal_profile_update","leaderboard_seasonal_snapshot_prestige_update"]);
    assert.deepEqual(revisions(native),rows);
    assert.equal(native.prepare("SELECT name FROM sqlite_schema WHERE name='leaderboard_native_journal_state'").get(),undefined);
    native.exec("UPDATE player_profiles SET confirmed_banned=1;");
    assert.equal(revisions(native)[0].revision,2);
    const missing=join(dir,"absent.db");await assert.rejects(cli(missing),/requires an existing/);
    assert.equal(existsSync(missing),false);
  } finally {
    try { native?.close(); } finally {
      removeClosedFixture(t, dir);
    }
  }
});
