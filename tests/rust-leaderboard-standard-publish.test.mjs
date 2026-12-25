import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, linkSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { materializeCandidate, referenceFormula } from "../lib/leaderboard/materialize.ts";
import { beginLeaderboardPublication, initializeLeaderboardSchema, publishLeaderboardScope } from "../lib/leaderboard/publication.ts";
import { leaderboardSourceRows } from "../lib/leaderboard/source.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const call=(mode,source,target,cutoff=10_000,min=6)=>exec(rustBackendBinary(),[
  "publish-leaderboard-standard",mode,source,target,String(cutoff),String(min),
],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const sourceSchema=`
  CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,
    hours REAL,pvp_stats_known INTEGER,pmc_killed_pmc INTEGER,last_played_at INTEGER,pvp_stats_version INTEGER,prestige INTEGER);
  CREATE TABLE mode_players AS SELECT 'pve' AS mode,players.*,'{}' AS stats_json FROM players;
  CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
  CREATE TABLE leaderboard_profile_changes(change_id INTEGER PRIMARY KEY,mode TEXT,aid INTEGER,revision INTEGER,UNIQUE(mode,aid));`;
const tables={
  leaderboard_current:"scope",leaderboard_generations:"scope,generation",
  leaderboard_members:"scope,generation,aid",leaderboard_order:"scope,generation,sort,aid",
  leaderboard_state:"scope",leaderboard_source_cursor:"mode",
};
function inspect(db,scope){
  return Object.fromEntries(Object.entries(tables).map(([table,order])=>[table,db.prepare(
    "SELECT * FROM "+table+(scope?" WHERE "+(table==="leaderboard_source_cursor"?"mode":"scope")+"=?":"")+" ORDER BY "+order,
  ).all(...(scope?[scope]:[])).map(row=>Object.fromEntries(Object.entries(row)
    .map(([k,v])=>[k,k.endsWith("_json")?JSON.parse(v):v])))]));
}
function approximate(actual,expected,path=[]){
  if(typeof actual==="number"&&typeof expected==="number"&&actual!==expected){
    // Javascript Math and Rust's libm may round performance values differently.
    assert.ok(["score","performanceScore","k1"].includes(path.at(-1))&&Math.abs(actual-expected)<1e-10,
      path.join(".")+": "+actual+" !== "+expected);
  }else if(actual!==null&&expected!==null&&typeof actual==="object"&&typeof expected==="object"){
    assert.deepEqual(Object.keys(actual).sort(),Object.keys(expected).sort(),path.join("."));
    for(const k of Object.keys(actual))approximate(actual[k],expected[k],[...path,k]);
  }else assert.deepEqual(actual,expected,path.join("."));
}

test("complete native Regular/PvE full publication recalibrates and matches TS staging and ranks", {timeout:60_000},async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-standard-publish-"));
  const sourcePath=join(dir,"profiles.db"),destPath=join(dir,"publication.db");
  let source, native, legacy;
  try{
    source = new DatabaseSync(sourcePath);
    native = new DatabaseSync(destPath);
    legacy = new DatabaseSync(":memory:");
    source.exec(sourceSchema+"INSERT INTO excluded_players VALUES (5),(70);");
    initializeLeaderboardSchema(legacy);
    for(let i=1;i<=240;i++){
      const row=[i,i===6?"Ник ⑥":"Fixture "+i,12500+i,i%11,i%8===0?i%17:i*8,
        i%9===1?null:i*1.25,Number(i%4!==0),i*2+i%13,i%5===0?9900:12000+i,4,i%9];
      source.prepare("INSERT INTO players VALUES(?,?,?,?,?,?,?,?,?,?,?)").run(...row);
      const pve=[...row];pve[2]+=100;pve[3]+=1;pve[7]+=i%8;pve[9]-=Number(i%12===0)*4;
      source.prepare("INSERT INTO mode_players VALUES('pve',?,?,?,?,?,?,?,?,?,?,?,'{}')").run(...pve);
      source.prepare("INSERT INTO mode_players VALUES('arena',?,?,?,?,?,?,?,?,?,?,?,'{}')").run(...row);
      source.prepare("INSERT INTO leaderboard_profile_changes VALUES(?,'regular',?,?),(?,'pve',?,?)")
        .run(i*2,i,i*4,i*2-1,i,i*6);
    }
    const sourceVersion=source.prepare("PRAGMA data_version").get().data_version;
    async function parity(mode,cutoff,min){
      const config={scope:mode,mode,arenaMode:null,cycleId:null,primaryMetric:"performance",minimumSample:min,
        activityCutoffMs:cutoff,arpSeasonId:null,arpSourceConfirmed:false};
      const rows=Array.from(leaderboardSourceRows(source,config));
      const formula=referenceFormula(rows,cutoff);
      const expected=legacy.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope=?").get(mode);
      const fingerprint=createHash("sha256").update(source.prepare("SELECT aid FROM excluded_players ORDER BY aid").all()
        .map(row=>row.aid+"\n").join("")).digest("hex");
      const received=await call(mode,sourcePath,destPath,cutoff,min);
      const current=native.prepare("SELECT generation,generated_at FROM leaderboard_current WHERE scope=?").get(mode);
      const state=native.prepare("SELECT last_started_at FROM leaderboard_state WHERE scope=?").get(mode);
      assert.ok(state.last_started_at<=current.generated_at);
      const metadata={formulaVersion:3,params:{...config,formula,metricVersion:7,exclusionFingerprint:fingerprint,
        backend:"rust",nativeScoreVersion:1},meta:{arenaTabs:null}};
      const candidates=rows.map(row=>materializeCandidate(row,{config,formula}));
      beginLeaderboardPublication(legacy,mode,state.last_started_at);
      const result=publishLeaderboardScope(legacy,mode,metadata,candidates.map(item=>item.member),
        candidates.flatMap(item=>item.orders),state.last_started_at,current.generated_at,
        {mode,changeId:source.prepare("SELECT MAX(change_id) AS n FROM leaderboard_profile_changes").get().n},
        expected?{generation:expected.generation,generatedAt:expected.generated_at}:null);
      assert.deepEqual(received,{...result,generatedAt:current.generated_at});
      approximate(inspect(native),inspect(legacy));
      return {formula,received};
    }
    assert.ok((await parity("regular",10_000,6)).received.rankedCount>100);
    assert.ok((await parity("pve",10_000,27)).received.rankedCount>100);
    const savedPve=inspect(native,"pve");
    source.exec("UPDATE players SET pmc_killed_pmc=pmc_killed_pmc+95 WHERE aid%7=0; INSERT INTO excluded_players VALUES(8);"+
      "INSERT INTO leaderboard_profile_changes VALUES(555,'arena',5,1);");
    assert.ok((await parity("regular",10_000,12)).formula.referenceTotalKills>0);
    assert.deepEqual(inspect(native,"pve"),savedPve);
    assert.equal((await parity("regular",99_000,12)).formula,null);
    assert.equal(native.prepare("SELECT COUNT(*) AS n FROM leaderboard_generations WHERE scope='regular'").get().n,2);
    assert.equal(source.prepare("PRAGMA data_version").get().data_version,sourceVersion);
    assert.equal(source.prepare("SELECT count(*) AS n FROM sqlite_schema WHERE name='leaderboard_current'").get().n,0);
    assert.equal(native.prepare("PRAGMA quick_check").get().quick_check,"ok");
  } finally {
    try { source?.close(); } finally {
      try { native?.close(); } finally {
        try { legacy?.close(); } finally {
          removeClosedFixture(t, dir);
        }
      }
    }
  }
});

test("native full run never advances or replaces a serving generation after an interrupted write or stale source",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-leaderboard-standard-rollback-"));
  const sourcePath=join(dir,"profiles.db"),destPath=join(dir,"publication.db");
  let source, dest;
  try{
    source = new DatabaseSync(sourcePath);
    dest = new DatabaseSync(destPath);
    source.exec(sourceSchema+`INSERT INTO players VALUES (1,'One',11000,8,50,45,1,86,12000,4,0);
      INSERT INTO leaderboard_profile_changes VALUES(11,'regular',1,1);`);
    await call("regular",sourcePath,destPath);
    const before=inspect(dest);
    dest.exec("CREATE TRIGGER broken_order BEFORE INSERT ON leaderboard_order BEGIN SELECT RAISE(ABORT,'testing writer rollback'); END;");
    source.exec("UPDATE players SET pmc_killed_pmc=90 WHERE aid=1; INSERT INTO leaderboard_profile_changes VALUES(20,'arena',2,1);");
    await assert.rejects(call("regular",sourcePath,destPath),/testing writer rollback/);
    assert.deepEqual(inspect(dest),before);
    dest.exec("DROP TRIGGER broken_order;");
    source.exec("DELETE FROM leaderboard_profile_changes;");
    await assert.rejects(call("regular",sourcePath,destPath),/precedes the published cursor/);
    source.exec("DROP TABLE leaderboard_profile_changes;");
    await assert.rejects(call("regular",sourcePath,destPath),/source journal is missing/);
    await assert.rejects(call("arena",sourcePath,destPath),/publish-leaderboard-standard/);
    await assert.rejects(call("pve",sourcePath,destPath,-1),/publish-leaderboard-standard/);
    const hardlink=join(dir,"same-file.db");linkSync(sourcePath,hardlink);
    await assert.rejects(call("regular",sourcePath,hardlink),/distinct existing/);
    await assert.rejects(call("regular",sourcePath,join(dir,"missing.db")),/distinct existing/);
    assert.equal(existsSync(join(dir,"missing.db")),false);
    assert.deepEqual(inspect(dest),before);
  } finally {
    try { source?.close(); } finally {
      try { dest?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
