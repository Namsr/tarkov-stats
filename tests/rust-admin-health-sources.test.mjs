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
import { createSystemMetricsStore } from "../lib/admin/system-metrics.ts";
import { beginAveragePublication, failAveragePublication, getAveragePublicationStates, markAveragePublicationDirty,
  publishAverageScope, resetAveragePublicationForTests } from "../lib/average-publication.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("native health sources match browser, host metrics and publication health independently", async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-admin-health-sources-"));
  function file(name){return join(dir,name+".db");}
  const env={PATH:"",NODE_ENV:"production",ADMIN_ANALYTICS_SQLITE_PATH:file("analytics"),
    SYSTEM_METRICS_SQLITE_PATH:file("system"),SYSTEM_METRICS_INGEST_TOKEN:"synthetic key sufficiently long for fixture",
    SQLITE_PATH:file("players"),AVERAGE_PUBLICATION_SQLITE_PATH:file("average"),AVERAGE_PUBLICATIONS_ENABLED:"true"};
  const keys = ["SQLITE_PATH", "AVERAGE_PUBLICATION_SQLITE_PATH", "AVERAGE_PUBLICATIONS_ENABLED"];
  const previous = keys.map(key => [key, process.env[key]]);
  let main,system;
  t.after(() => {
    try { resetAveragePublicationForTests(); } finally {
      for (const [key, value] of previous) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
      try { main?.close(); } finally {
        try { system?.close(); } finally { removeClosedFixture(t, dir); }
      }
    }
  });
  for (const key of keys) process.env[key] = env[key];
  main=new DatabaseSync(file("analytics"));
  system=new DatabaseSync(file("system"));
  const now=1_800_000_004_000,day=86_400_000;
  const store=createAnalyticsStore(main,{progressionDbPath:null});
  const systemStore=createSystemMetricsStore(system);
  const event=main.prepare("INSERT INTO browser_performance(occurred_at,host,path,endpoint,metric,value)VALUES(?,?,?,?,?,?)");
  for(let i=0;i<165;i++){
    const path="/fixture-"+i;
    event.run(now-i,"tarkovstats.online",path,null,"lcp",i/3);
    if(i<45)event.run(now-i,"tarkovstats.online",path,null,"lcp",i/2);
    if(i<5)event.run(now-i,"tarkovstats.ru",path,null,"lcp",i/3);
  }
  event.run(now,"tarkovstats.ru","/player/:account","profile","api_total",30.97);
  event.run(now-3*day,"tarkovstats.online","/player/:account","profile","api_total",25.12);
  event.run(now-8*day,"tarkovstats.online","/player/:account","profile","api_total",51);
  event.run(now+1,"tarkovstats.online","/future",null,"lcp",22);
  for(const [delta,i] of [[day,30],[2*60_000,34],[1000,38],[0,42]]){
    systemStore.record({uptimeSeconds:i,load1:1,load5:2,load15:3,cpuUser:10*i,cpuNice:0,cpuSystem:10*i,
      cpuIdle:100*i,cpuIowait:10*i,cpuIrq:0,cpuSoftirq:0,cpuSteal:0,memoryTotalBytes:100_000,
      memoryAvailableBytes:40_000+100*i,swapTotalBytes:5000,swapFreeBytes:50*i,diskTotalBytes:100_000,
      diskUsedBytes:10_000*i,diskAvailableBytes:5000,diskReadSectors:50*i,diskWriteSectors:50*i,
      networkRxBytes:10_000*i,networkTxBytes:1000*i},now-delta);
  }
  const payload=new Map([["fixture",{n:4}],["other",{n:3}]]);
  await publishAverageScope("regular",payload,now-day,now-day+30);
  await publishAverageScope("pve",payload,now-2000,now-1000);
  await beginAveragePublication("arena",now-1100);
  await markAveragePublicationDirty("seasonal:fixture",now-6000);
  await failAveragePublication("seasonal:failed",new Error("synthetic failing scope"));
  const version=main.prepare("PRAGMA data_version").get().data_version;
  async function read(period,domain,overrides={}){
    const {stdout}=await promisify(execFile)(rustBackendBinary(),[
      "read-admin-health-diagnostics",new URLSearchParams({period,domain}).toString(),String(now),
    ],{encoding:"utf8",timeout:10_000,env:{...env,...overrides}});
    return JSON.parse(stdout).sources;
  }
  const expectedPublications=await getAveragePublicationStates(now);
  for(const [period,domain] of [["15m","all"],["7d","tarkovstats.online"],["90d","tarkovstats.ru"]]){
    const result=await read(period,domain);
    assert.deepEqual(result.averagePublications,expectedPublications);
    assert.deepEqual(result.system,{available:true,configured:true,scope:"host",data:systemStore.range(period,now)});
    assert.deepEqual(result.browser,store.browserPerformanceSummary(period,domain,now));
    assert.ok(result.browser.metrics.length<=150);
    assert.equal(JSON.stringify(result).includes(env.SYSTEM_METRICS_INGEST_TOKEN),false);
  }
  const missing=await read("7d","all",{SYSTEM_METRICS_SQLITE_PATH:file("missing"),SYSTEM_METRICS_INGEST_TOKEN:"",
    AVERAGE_PUBLICATION_SQLITE_PATH:file("missing_publications")});
  assert.deepEqual(missing.system,{available:false,configured:false,scope:"host",data:null});
  assert.deepEqual(missing.averagePublications,[]);
  assert.equal(existsSync(file("missing")),false);
  assert.equal(existsSync(file("missing_publications")),false);
  assert.equal(main.prepare("PRAGMA data_version").get().data_version,version);
});
