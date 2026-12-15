import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { backfillRegularRiskReferences } from "../lib/regular-risk-reference-backfill.ts";
import { encodeStorageJson } from "../lib/storage-json.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const cli=(players,source)=>exec(rustBackendBinary(),[
  "backfill-regular-risk-references",players,source,
],{env:{PATH:""},encoding:"utf8",timeout:20_000}).then(({stdout})=>JSON.parse(stdout));
const playerSchema="CREATE TABLE players(aid INTEGER PRIMARY KEY,profile_updated_at INTEGER,risk_raids INTEGER,risk_deaths INTEGER,"+
  "risk_survived INTEGER,risk_kills INTEGER,risk_killed_pmc INTEGER,risk_streak INTEGER,risk_prestige INTEGER,risk_parser_version INTEGER);"+
  "CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);";
const sourceSchema="CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,"+
  "upstream_updated_at INTEGER,captured_at INTEGER,stats_json TEXT);";
const seen=(db)=>db.prepare("SELECT * FROM players ORDER BY aid").all();

test("native Regular risk backfill reads exactly matching snapshot revisions and mirrors TS",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-risk-backfill-"));
  const file=join(dir,"players.db"),sourcePath=join(dir,"progression.db");
  let source, native, legacy;
  try{
    source = new DatabaseSync(sourcePath);
    native = new DatabaseSync(file);
    legacy = new DatabaseSync(":memory:");
    source.exec(sourceSchema);
    for(const db of [native,legacy])db.exec(playerSchema+"INSERT INTO excluded_players VALUES (5),(17);");
    const put=source.prepare("INSERT INTO progression_snapshots VALUES(null,?,?,?,?,?,?)");
    for(let i=1;i<=1120;i++){
      const version=2000+i;
      const stats={profileUpdatedAt:version,pmcRaids:30+i,pmcDeaths:i%7,pmcSurvived:i%5,pmcKills:i+1,
        pmcKilledPmc:i%9,longestWinStreak:i%5,prestige:i%3,pvpStatsVersion:i%2,pvpStatsKnown:i%9!==0,
        pvpStatsParserVersion:i%4,opaque:"many bytes".repeat(120)};
      if(i%11===0)stats.regularRiskInputs={raids:40,deaths:0,survived:39,kills:i,killedPmc:i%9,streak:1,prestige:0};
      if(i%13===0)stats.profileUpdatedAt--;
      if(i%15===0)stats.pmcRaids=0;
      const payload=i%21===0?"not json":i%3===0?encodeStorageJson(JSON.stringify(stats)):JSON.stringify(stats);
      for(const db of [native,legacy])db.prepare("INSERT INTO players VALUES(?,?,?,null,null,null,null,null,null,?)")
        .run(i,version,i%19===0?9:null,i%23===0?2:0);
      put.run("regular","persistent",i,version-1,3000,JSON.stringify({...stats,profileUpdatedAt:version-1,pmcRaids:5000}));
      put.run("pve","persistent",i,version,4000,JSON.stringify({...stats,pmcRaids:5000}));
      put.run("regular","archived",i,version,4000,JSON.stringify({...stats,pmcRaids:5000}));
      if(i%29!==0){
        put.run("regular","persistent",i,version,3000,JSON.stringify({...stats,pmcRaids:5000}));
        put.run("regular","persistent",i,version,3000,payload);
      }
    }
    const before=source.prepare("PRAGMA data_version").get().data_version;
    const updated=backfillRegularRiskReferences(legacy,source);
    assert.ok(updated>700);
    const result=await cli(file,sourcePath);
    assert.equal(result.updated,updated);
    assert.deepEqual(seen(native),seen(legacy));
    assert.equal(source.prepare("PRAGMA data_version").get().data_version,before);
    assert.equal((await cli(file,sourcePath)).updated,0);
    const absent=join(dir,"absent.db");await assert.rejects(cli(file,absent),/distinct existing/);
    await assert.rejects(cli(file,file),/distinct existing/);
    assert.equal(existsSync(absent),false);
  } finally {
    try { native?.close(); } finally {
      try { legacy?.close(); } finally {
        try { source?.close(); } finally {
          removeClosedFixture(t, dir);
        }
      }
    }
  }
});

test("backfill rolls back a failed batch but retains previously committed exact matches",async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-risk-backfill-batches-"));
  const file=join(dir,"players.db"),sourcePath=join(dir,"progression.db");
  let db, source;
  try{
    db = new DatabaseSync(file);
    source = new DatabaseSync(sourcePath);
    db.exec(playerSchema);
    source.exec(sourceSchema);
    for(let i=1;i<=530;i++){
      db.prepare("INSERT INTO players(aid,profile_updated_at) VALUES (?,?)").run(i,2000+i);
      source.prepare("INSERT INTO progression_snapshots VALUES(null,'regular','persistent',?,?,1000,?)")
        .run(i,2000+i,JSON.stringify({profileUpdatedAt:2000+i,pmcRaids:30,pmcDeaths:14,pvpStatsVersion:1,pvpStatsKnown:true,pvpStatsParserVersion:2}));
    }
    db.exec("CREATE TRIGGER broken_batch BEFORE UPDATE ON players WHEN NEW.aid=520 BEGIN SELECT RAISE(ABORT,'risk backfill interrupted'); END;");
    await assert.rejects(cli(file,sourcePath),/risk backfill interrupted/);
    assert.deepEqual(db.prepare("SELECT COUNT(*) AS n,MAX(aid) AS last FROM players WHERE risk_raids IS NOT NULL").get(),
      Object.assign(Object.create(null),{n:500,last:500}));
    db.exec("DROP TRIGGER broken_batch;");
    assert.equal((await cli(file,sourcePath)).updated,30);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM players WHERE risk_raids IS NOT NULL").get().n,530);
  } finally {
    try { source?.close(); } finally {
      try { db?.close(); } finally {
        removeClosedFixture(t, dir);
      }
    }
  }
});
