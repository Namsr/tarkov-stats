import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { initializeProfileChangeJournal } from "../lib/profile-change-journal.ts";
import { leaderboardChangeWindow } from "../lib/leaderboard/source.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const call=(file)=>exec(rustBackendBinary(),["install-leaderboard-profile-journal",file],{
  env:{PATH:""},encoding:"utf8",timeout:10_000,
}).then(({stdout})=>JSON.parse(stdout));
const sourceSchema=`
  CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,
    hours REAL,pvp_stats_known INTEGER,pmc_killed_pmc INTEGER,last_played_at INTEGER,pvp_stats_version INTEGER,
    prestige INTEGER,fetched_at INTEGER,unrelated INTEGER);
  CREATE TABLE mode_players AS SELECT 'pve' AS mode,players.*,'{}' AS stats_json FROM players;`;
const ddl=(db)=>db.prepare("SELECT name,sql FROM sqlite_schema WHERE name LIKE '%leaderboard_change%' OR name IN("+
  "'leaderboard_profile_changes','idx_leaderboard_profile_changes_mode_change') ORDER BY name").all();
const revision=(db)=>db.prepare("SELECT change_id,mode,aid,revision FROM leaderboard_profile_changes ORDER BY change_id").all();

test("native profile journal bootstrap preserves the TS trigger definitions and change ordering",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-profile-journal-"));
  const file=join(dir,"profiles.db");
  let native, legacy;
  try{
    native = new DatabaseSync(file);
    legacy = new DatabaseSync(":memory:");
    native.exec(sourceSchema);legacy.exec(sourceSchema);
    assert.deepEqual(initializeProfileChangeJournal(legacy),{created:true});
    const result=await call(file);
    assert.equal(result.journalCreated,true);
    assert.equal(result.indexChanged,true);
    assert.equal(result.fullRebuildRequired,true);
    assert.equal(result.journalRevision,1);
    assert.equal(result.updatedTriggers.length,6);
    assert.deepEqual(ddl(native),ddl(legacy));
    const previous=native.prepare("PRAGMA schema_version").get().schema_version;
    const externalVersion=native.prepare("PRAGMA data_version").get().data_version;
    assert.deepEqual(await call(file),{journalCreated:false,indexChanged:false,updatedTriggers:[],journalRevision:1,fullRebuildRequired:false});
    assert.equal(native.prepare("PRAGMA data_version").get().data_version,externalVersion);
    assert.deepEqual(initializeProfileChangeJournal(native),{created:false});
    assert.equal(native.prepare("PRAGMA schema_version").get().schema_version,previous);
    const writes=[
      "INSERT INTO players VALUES (9,'Name',522,12,70,44,1,77,500,4,0,530,0);",
      "INSERT INTO mode_players SELECT 'pve',players.*,'{}' FROM players;",
      "INSERT INTO mode_players SELECT 'arena',players.*,'{}' FROM players;",
      "INSERT INTO mode_players SELECT 'not-ranked',players.*,'{}' FROM players;",
      "UPDATE players SET unrelated=5 WHERE aid=9;",
      "UPDATE players SET prestige=2 WHERE aid=9;",
      "UPDATE mode_players SET prestige=3 WHERE aid=9 AND mode='pve';",
      "UPDATE mode_players SET prestige=4 WHERE aid=9 AND mode='arena';",
      "UPDATE mode_players SET fetched_at=700 WHERE aid=9 AND mode='pve';",
      `UPDATE mode_players SET fetched_at=701,stats_json='{"wins":6}' WHERE aid=9 AND mode='arena';`,
      "UPDATE mode_players SET nickname='Новый ник' WHERE aid=9 AND mode='not-ranked';",
      "DELETE FROM players WHERE aid=9;",
      "DELETE FROM mode_players WHERE mode IN ('pve','arena');",
    ];
    for(const sql of writes){
      native.exec(sql);legacy.exec(sql);
      assert.deepEqual(revision(native),revision(legacy),sql);
      for(const mode of ["regular","pve","arena"])assert.deepEqual(
        leaderboardChangeWindow(native,mode,3),leaderboardChangeWindow(legacy,mode,3),mode+":"+sql,
      );
    }
    assert.equal(revision(native).length,3);
    assert.ok(revision(native).every(row=>row.revision===3));
    assert.ok(native.prepare("SELECT MIN(changed_at) AS n FROM leaderboard_profile_changes").get().n>1_000_000_000_000);
  } finally {
    try { native?.close(); } finally {
      try { legacy?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});

test("stale or absent watched triggers require a full rebuild; failed repair leaves prior schema and cursor",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-journal-repair-"));
  const file=join(dir,"profiles.db");
  let native, legacy;
  try{
    native = new DatabaseSync(file);
    legacy = new DatabaseSync(":memory:");
    native.exec(sourceSchema);legacy.exec(sourceSchema);
    initializeProfileChangeJournal(native);initializeProfileChangeJournal(legacy);
    const goodSchema=ddl(legacy);
    native.exec("INSERT INTO players VALUES (9,'Fixture',522,12,70,44,1,77,500,4,0,530,0);"+
      "DROP TRIGGER trg_players_leaderboard_change_update;"+
      "CREATE TRIGGER trg_players_leaderboard_change_update AFTER UPDATE ON players BEGIN SELECT 1; END;"+
      "DROP TRIGGER trg_mode_players_leaderboard_change_delete;");
    const before=revision(native);
    const repair=await call(file);
    assert.deepEqual(repair,{journalCreated:false,indexChanged:false,
      updatedTriggers:["trg_players_leaderboard_change_update","trg_mode_players_leaderboard_change_delete"],
      journalRevision:1,fullRebuildRequired:true});
    assert.deepEqual(ddl(native),goodSchema);assert.deepEqual(revision(native),before);
    native.exec("DROP INDEX idx_leaderboard_profile_changes_mode_change;");
    assert.deepEqual(await call(file),{journalCreated:false,indexChanged:true,updatedTriggers:[],
      journalRevision:1,fullRebuildRequired:false});
    native.exec("DROP TRIGGER trg_players_leaderboard_change_update;"+
      "CREATE TRIGGER trg_players_leaderboard_change_update AFTER UPDATE ON players BEGIN SELECT 2; END;"+
      "CREATE TRIGGER simulate_epoch_write_failure BEFORE UPDATE ON leaderboard_native_journal_state "+
      "BEGIN SELECT RAISE(ABORT,'journal revision write failure'); END;");
    const badSchema=ddl(native);
    await assert.rejects(call(file),/journal revision write failure/);
    assert.deepEqual(ddl(native),badSchema);assert.deepEqual(revision(native),before);
    native.exec("DROP TRIGGER simulate_epoch_write_failure;");
    assert.equal((await call(file)).journalRevision,2);
    native.exec("UPDATE players SET prestige=6 WHERE aid=9;");
    assert.equal(revision(native)[0].revision,before[0].revision+1);
    assert.deepEqual(ddl(native),goodSchema);
    const missing=join(dir,"absent.db");await assert.rejects(call(missing),/requires an existing/);
    assert.equal(existsSync(missing),false);
    const bad=join(dir,"unrelated.db"),wrong=new DatabaseSync(bad);
    try{
      wrong.exec("CREATE TABLE unrelated(a INTEGER)");
      await assert.rejects(call(bad),/incompatible saved schema/);
      assert.equal(ddl(wrong).length,0);
      wrong.exec(sourceSchema+"CREATE TABLE leaderboard_profile_changes (change_id INTEGER);");
      await assert.rejects(call(bad),/change journal schema is incompatible/);
      assert.equal(ddl(wrong).length,1);
    }finally{wrong.close();}
  } finally {
    try { native?.close(); } finally {
      try { legacy?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
