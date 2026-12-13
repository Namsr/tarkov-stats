import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const exec=promisify(execFile);
const interval=90*86_400_000;
test("raw analytics retention is bounded, read-only on check and preserves archive and visitor history", {timeout:20_000},async()=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-analytics-retention-"));
  const file=join(dir,"admin.db"),missing=join(dir,"missing.db");
  const db=new DatabaseSync(file);
  const run=(action,path=file)=>exec(rustBackendBinary(),[
    "maintain-analytics-retention",path,action,
  ],{env:{PATH:""},encoding:"utf8",timeout:6000}).then(({stdout})=>JSON.parse(stdout));
  try {
    await assert.rejects(run("--check",missing),error=>error.code===1);
    assert.equal(existsSync(missing),false);
    await assert.rejects(run("--apply"),error=>error.code===1);
    db.exec(`CREATE TABLE analytics_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
      CREATE TABLE request_events(id INTEGER PRIMARY KEY,occurred_at INTEGER NOT NULL);
      CREATE TABLE page_views(id INTEGER PRIMARY KEY,occurred_at INTEGER NOT NULL);
      CREATE TABLE auth_activity_daily(day TEXT NOT NULL,subject_hash TEXT NOT NULL,PRIMARY KEY(day,subject_hash));
      CREATE INDEX idx_requests_retention ON request_events(occurred_at);
      CREATE INDEX idx_page_views_retention ON page_views(occurred_at);
      CREATE TABLE analytics_monthly(day TEXT);INSERT INTO analytics_monthly VALUES('historic');
      CREATE TABLE first_seen(visitor TEXT);INSERT INTO first_seen VALUES('lifetime');
      CREATE TABLE browser_performance(occurred_at INTEGER);INSERT INTO browser_performance VALUES(1);
      CREATE TABLE system_metrics(occurred_at INTEGER);INSERT INTO system_metrics VALUES(1);`);
    const old=Date.now()-interval-60_000,recent=Date.now()-interval+60_000;
    const floor=Date.now()-interval;
    const dayBefore=new Date(floor-86_400_000).toISOString().slice(0,10),dayAt=new Date(floor).toISOString().slice(0,10);
    db.prepare(`WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5005)
      INSERT INTO request_events SELECT i,? FROM n`).run(old);
    db.prepare("INSERT INTO request_events VALUES(5010,?)").run(recent);
    db.prepare("INSERT INTO page_views VALUES(1,?),(2,?)").run(old,recent);
    db.prepare("INSERT INTO auth_activity_daily VALUES(?,'expired'),(?,'boundary')").run(dayBefore,dayAt);
    const count=table=>db.prepare("SELECT COUNT(*) AS n FROM "+table).get().n;
    const stamp=()=>db.prepare("SELECT value FROM analytics_meta WHERE key='last_cleanup_at'").get()?.value;
    const before=db.prepare("PRAGMA data_version").get();
    assert.deepEqual(await run("--check"),{applied:false,due:true,pending:true,lastCleanupAt:null});
    assert.deepEqual(db.prepare("PRAGMA data_version").get(),before);
    assert.deepEqual([count("request_events"),count("page_views"),count("auth_activity_daily")],[5006,2,2]);
    db.exec("BEGIN IMMEDIATE");
    try{await assert.rejects(run("--apply"),error=>error.code===75);}finally{db.exec("ROLLBACK");}
    db.exec("CREATE TRIGGER broken_page_delete BEFORE DELETE ON page_views BEGIN SELECT RAISE(ABORT,'fixture interrupted'); END");
    await assert.rejects(run("--apply"),error=>error.code===1);
    assert.deepEqual([count("request_events"),count("page_views"),count("auth_activity_daily"),stamp()],[5006,2,2,undefined]);
    db.exec("DROP TRIGGER broken_page_delete");
    const partial=await run("--apply");
    assert.equal(partial.pending,true);
    assert.deepEqual(partial.pruned,{requestEvents:5000,pageViews:1,authActivity:1});
    assert.equal(stamp(),undefined);
    const complete=await run("--apply");
    assert.equal(complete.pending,false);
    assert.equal(complete.pruned.requestEvents,5);
    assert.equal(Number(stamp()),complete.lastCleanupAt);
    assert.deepEqual([count("request_events"),count("page_views"),count("auth_activity_daily")],[1,1,1]);
    assert.deepEqual([count("analytics_monthly"),count("first_seen"),count("browser_performance"),count("system_metrics")],[1,1,1,1]);
    assert.deepEqual(await run("--apply"),{applied:false,due:false,pending:false,lastCleanupAt:complete.lastCleanupAt});
  }finally{db.close();rmSync(dir,{recursive:true,force:true});}
});
