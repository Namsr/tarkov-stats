import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join,resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if(specifier.startsWith("@/")) return {shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href};
    return nextResolve(specifier,context);
  },
});
const exec=promisify(execFile);

test("one native night runs real collectors and their legacy-parser replay under the same deadline",{
  skip:process.env.PVE_SYNC_HTTP_FIXTURE!=="1"&&"debug backend and controlled HTTP fixture required",
  timeout:30_000,
},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-profile-night-"));
  let server,history,current;
  t.after(async()=>{
    try {
      if(server?.listening) await new Promise((resolve,reject)=>{
        server.close(error=>error?reject(error):resolve());
        server.closeAllConnections();
      });
    } finally {
      try{current?.close();}finally{history?.close();}
    }
    removeClosedFixture(t,dir);
  });
  const players=join(dir,"players.db"),progression=join(dir,"progression.db"),checkpoint=join(dir,"state.json"),lock=join(dir,"lock");
  process.env.SQLITE_PATH=players;process.env.PROGRESSION_SQLITE_PATH=progression;process.env.BANS_SQLITE_PATH=join(dir,"bans.db");
  const { getStore }=await import("../lib/db.ts");
  const { createSqliteProgressionStore }=await import("../lib/progression-db.ts");
  const { upsertSqliteSeasonCycle }=await import("../lib/seasonal/storage.ts");
  history=new DatabaseSync(progression);
  const ts=Math.floor(Date.now()/1000)*1000-60_000,started=ts-86_400_000,cycleId="night-cycle";
  const raw={aid:981,updated:ts,info:{nickname:"Legacy fixture",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},achievements:{x:12}};
  const calls=[];
  let fail=false,hold=false,onHold,newVersion=null;
  server=createServer((req,res)=>{
    const address=new URL(req.url,"http://127.0.0.1");
    assert.equal(req.method,"GET");
    assert.equal(req.headers.authorization,undefined);
    calls.push(address.pathname);
    if(address.pathname==="/arena/updated.json"&&hold){onHold();return;}
    if(address.pathname.endsWith("/updated.json")){
      if(address.pathname==="/pve/updated.json"&&fail)return res.writeHead(503).end();
      return res.end(JSON.stringify(address.pathname==="/profile/updated.json" && newVersion ? {981:newVersion} : {}));
    }
    if(address.pathname==="/profile/981.json")return res.end(JSON.stringify({...raw,updated:newVersion??raw.updated}));
    if(address.pathname==="/regular/items")return res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:1000}]}}));
    res.writeHead(404).end();
  });
  assert.ok(await getStore("regular"));
  current=new DatabaseSync(players);createSqliteProgressionStore(history);
  upsertSqliteSeasonCycle(history,{cycleId,mode:"seasonal",startsAt:started,endsAt:null,enabled:true,upstreamContract:"direct_profile"});
  current.prepare("INSERT INTO players(aid,nickname,side,profile_updated_at,fetched_at) VALUES(981,'Old','USEC',?,?)").run(ts,ts);
  history.prepare("INSERT INTO progression_snapshots(aid,profile_updated_at,upstream_updated_at,captured_at,local_date,stats_json) "+
    "VALUES(981,?,?,?,'2026-01-01',?)").run(ts,ts,ts,'{"pvpStatsParserVersion":1}');
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  const env={PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
    LEADERBOARD_WARMUP_MAX_PROFILES:"1",LEADERBOARD_WARMUP_MAX_RUN_MS:"10000",LEADERBOARD_WARMUP_MAX_RETRIES:"0",
    ARENA_PROFILE_SYNC_MAX_RETRIES:"0",REGULAR_PROFILE_SYNC_MAX_RETRIES:"0",PVE_PROFILE_SYNC_MAX_RETRIES:"0",SEASONAL_FEED_MAX_RETRIES:"0",
    AVERAGE_PUBLICATIONS_ENABLED:"false",
    SEASONAL_CYCLE_ID:cycleId,SEASONAL_STARTS_AT:String(started),SEASONAL_ENABLED:"true",
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",
    SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json"};
  const args=["run-native-profile-night",players,progression,checkpoint,lock];
  const run=(remaining,overrides={})=>exec(rustBackendBinary(),args,{env:{...env,...overrides,PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+remaining)},timeout:15_000,encoding:"utf8"})
    .then(({stdout})=>JSON.parse(stdout));
  const verifySummaries = (report, expectedModes = ["arena","pve","regular","seasonal"]) => {
    const modes=report.collectors.modes;
    assert.deepEqual(Object.keys(modes).sort(), expectedModes);
    for (const [mode, summary] of Object.entries(modes)) {
      const metadata = mode === "seasonal"
        ? history.prepare("SELECT value FROM seasonal_profile_sync_meta WHERE cycle_id=? AND key='last_summary'").get(cycleId)
        : current.prepare("SELECT value FROM "+mode+"_profile_sync_meta WHERE key='last_summary'").get();
      const saved=JSON.parse(metadata.value);
      assert.ok(summary.summaryAt > 0);
      assert.equal(summary.summaryAt,saved.at);
      assert.equal(summary.lastAttempted,saved.attempted);
      assert.equal(summary.lastCompleted,saved.completed);
      assert.equal(summary.cycleId,mode === "seasonal" ? cycleId : null);
    }
  };
  const short=await run(20_000);
  verifySummaries(short);
  assert.ok(Object.values(short.collectors.modes).every(mode=>mode.lastAttempted===0 && mode.lastCompleted===0));
  assert.equal(short.ok,true);
  assert.equal(short.legacyParserRefresh,"short_window");
  assert.equal(existsSync(checkpoint),false);
  assert.ok(!calls.includes("/profile/981.json"));
  fail=true;
  await assert.rejects(run(7500),error=>{
    const report=JSON.parse(error.stdout);
    return error.code===75&&!report.ok&&report.phase==="collectors"&&report.legacyParserRefresh==="not_run";
  });
  assert.equal(existsSync(checkpoint),false);
  fail=false;
  const complete=await run(120_000);
  assert.equal(complete.ok,true);
  assert.equal(complete.collectors.collectorsComplete,true);
  assert.equal(complete.legacyParserRefresh.processed,1);
  assert.equal(JSON.parse(readFileSync(checkpoint,"utf8")).modes.regular.completed,1);
  assert.equal(existsSync(lock),false);
  assert.equal(calls.filter(path=>path==="/profile/981.json").length,1);
  assert.equal(history.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode='regular' AND aid=981").get().n,1);
  newVersion=ts+1_000;
  const collected=await run(20_000);
  verifySummaries(collected);
  assert.equal(collected.collectors.modes.regular.lastAttempted,1);
  assert.equal(collected.collectors.modes.regular.lastCompleted,1);
  assert.equal(history.prepare("SELECT MAX(profile_updated_at) AS at FROM progression_snapshots WHERE mode='regular' AND aid=981").get().at,newVersion);
  const beforeOffseason=calls.length;
  const offseason=await run(20_000, {TARKOVSTATS_NIGHT_SCOPE:"offseason",
    SEASONAL_ENABLED:"false",SEASONAL_CYCLE_ID:undefined,TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"disabled"});
  verifySummaries(offseason, ["arena","pve","regular"]);
  assert.ok(!calls.slice(beforeOffseason).some(path=>path.startsWith("/pvp-season/")));
  hold=true;
  const pending=new Promise(resolve=>{onHold=resolve;});
  const child=spawn(rustBackendBinary(),args,
    {env:{...env,PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+120_000)},stdio:["ignore","pipe","pipe"]});
  let stdout="",stderr="";
  child.stdout.setEncoding("utf8").on("data",chunk=>{stdout+=chunk;});
  child.stderr.setEncoding("utf8").on("data",chunk=>{stderr+=chunk;});
  const closed=new Promise(resolve=>child.once("close",resolve));
  try {
    await Promise.race([pending,closed.then(code=>assert.fail(`early exit ${code}: ${stderr}`))]);
    child.kill("SIGTERM");
    assert.equal(await closed,143);
    const interrupted=JSON.parse(stdout);
    assert.equal(interrupted.reason,"signal");
    assert.equal(interrupted.collectors.modes.arena.summaryAt,null);
    assert.equal(current.prepare("SELECT COUNT(*) AS n FROM arena_profile_sync_lease").get().n,0);
  } finally {
    if(child.exitCode==null && child.signalCode==null){
      const stopped=once(child,"close",{signal:AbortSignal.timeout(10_000)});
      child.kill("SIGKILL");
      await stopped;
    }
  }
});
