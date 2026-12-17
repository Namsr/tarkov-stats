import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { promisify } from "node:util";
import { createAnalyticsStore } from "../lib/admin/analytics-db.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("native admin events list matches Unicode-safe filtering, rank cursor and legacy snapshot counts", async (t) => {
  const dir=mkdtempSync(join(tmpdir(),"rust-admin-accounts-core-"));
  const file=key=>join(dir,key+".db");
  const now=Date.now();
  let history,analytics;
  try{
    history=new DatabaseSync(file("history"));
    analytics=new DatabaseSync(file("events"));
    history.exec(`CREATE TABLE player_profiles(aid INTEGER,mode TEXT,snapshot_count INTEGER);
      CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,aid INTEGER,mode TEXT);
      CREATE INDEX history_aid ON progression_snapshots(aid,mode);
      INSERT INTO player_profiles VALUES(10,'regular',5),(10,'pve',2),(11,'pve',2),(12,'seasonal',1),(13,'regular',2);
      INSERT INTO progression_snapshots(aid,mode) VALUES(10,'regular'),(10,'regular'),(11,'pve'),(11,'pve'),(11,'pve'),(12,'seasonal');`);
    const store=createAnalyticsStore(analytics,{progressionDbPath:file("history")});
    const add=analytics.prepare("INSERT INTO request_events(occurred_at,host,operation,aid,nickname,outcome,status,latency_ms,mode,source,force) VALUES(?,?,?,?,?,?,200,5,?,?,?)");
    for(const [delta,aid,nick,host] of [
      [1000,10,"Old name","tarkovstats.ru"],[1000,10,"A%_\\B","tarkovstats.ru"],[2000,11,"Игрок","tarkovstats.ru"],
      [2000,12,"Player","tarkovstats.online"],[5000,13,"Night","tarkovstats.ru"],[5000,14,"Bright","tarkovstats.online"],
      [6500,14,"Bright","tarkovstats.online"],[8000,15,null,"tarkovstats.ru"],[901_000,16,"Previous","tarkovstats.ru"],
    ])add.run(now-delta,host,"player_search",aid,nick,"success",null,null,0);
    for(const [offset,aid,mode,source,host,force] of [
      [500,10,"regular","stored","tarkovstats.ru",1],[550,10,"pve","cache","tarkovstats.ru",0],[550,11,"pve","upstream","tarkovstats.ru",1],
      [600,12,"seasonal","stored","tarkovstats.online",1],[650,13,"regular","stored","tarkovstats.ru",0],[700,14,"arena","cache","tarkovstats.online",1],
    ])add.run(now-offset,host,"player_profile",aid,null,"success",mode,source,force);
    add.run(now-800,"tarkovstats.ru","risk_evaluation",15,"not from search","success","regular","upstream",1);
    add.run(now-400,"tarkovstats.ru","player_search",321,"failed search","error","regular","upstream",0);
    const call=(query,overrides={})=>promisify(execFile)(rustBackendBinary(),["list-admin-accounts",new URLSearchParams(query).toString(),String(now)],{
      encoding:"utf8",timeout:8000,env:{PATH:"",ADMIN_ANALYTICS_SQLITE_PATH:file("events"),PROGRESSION_SQLITE_PATH:file("history"),...overrides},
    }).then(({stdout})=>JSON.parse(stdout));
    const version=analytics.prepare("PRAGMA data_version").get().data_version;
    for(const query of [
      {},{sort:"requests",limit:"1"},{sort:"snapshots",limit:"2"},{sort:"last",limit:"2"},
      {source:"stored",mode:"regular"},{source:"cache"},{mode:"pve",sort:"snapshots",limit:"1"},{mode:"seasonal"},
      {search:"A%_\\B"},{search:"Игрок"},{search:"0011"},{search:"%_"},{search:"missing"},
      {period:"15m",domain:"tarkovstats.ru"},{period:"24h",domain:"tarkovstats.online"},{period:"90d",limit:"2"},
    ]){
      const params={period:query.period??"7d",domain:query.domain??"all",...query,limit:Number(query.limit??50),now};
      const first=await call(query);
      const old=store.accounts(params);
      assert.deepEqual(first,old,JSON.stringify(query));
      if(first.nextCursor){
        const next={...query,cursor:first.nextCursor};
        const expected=store.accounts({...params,cursor:first.nextCursor});
        assert.deepEqual(await call(next),expected);
        assert.ok(expected.accounts.every(row=>!first.accounts.some(other=>other.aid===row.aid)));
      }
    }
    for(const query of [{source:"suspicious"},{source:"none"},{period:"0"},{mode:"other"},{limit:"101"},
      {limit:"1.5"},{cursor:"abc"},{sort:"wrong"},{search:"🔥".repeat(33)}]){
      await assert.rejects(call(query),/list-admin-accounts QUERY/);
    }
    assert.equal(analytics.prepare("PRAGMA data_version").get().data_version,version);
    const missing=file("not-created");
    await assert.rejects(call({},{ADMIN_ANALYTICS_SQLITE_PATH:missing}),/unavailable/);
    assert.equal(existsSync(missing),false);
  }finally{
    try { analytics?.close(); } finally {
      try { history?.close(); } finally { removeClosedFixture(t, dir); }
    }
  }
});
