import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec=promisify(execFile);
const records=stdout=>stdout.trim().split("\n").filter(Boolean).map(line=>JSON.parse(line));
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith("@/")) return { shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href };
    return nextResolve(specifier,context);
  },
});

test("profile queue passes all four real native collectors and bounds failure and SIGTERM", {
  skip: process.env.PVE_SYNC_HTTP_FIXTURE!=="1" && "debug backend and controlled HTTP fixture required",
  timeout:30_000,
}, async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-native-profile-round-"));
  let server,history;
  t.after(async()=>{
    try {
      if(server?.listening) await new Promise((resolve,reject)=>{
        server.close(error=>error?reject(error):resolve());
        server.closeAllConnections();
      });
    } finally {
      history?.close();
    }
    removeClosedFixture(t,dir);
  });
  const players=join(dir,"players.db"), progression=join(dir,"progression.db");
  process.env.SQLITE_PATH=players;
  process.env.BANS_SQLITE_PATH=join(dir,"bans.db");
  process.env.PROGRESSION_SQLITE_PATH=progression;
  const { getStore }=await import("../lib/db.ts");
  const { createSqliteProgressionStore }=await import("../lib/progression-db.ts");
  const { upsertSqliteSeasonCycle }=await import("../lib/seasonal/storage.ts");
  history=new DatabaseSync(progression);
  const started=Date.now()-3*86_400_000,cycleId="night-fixture";
  const requestOrder=[];
  let fail=false,hold=false,onHold;
  server=createServer((req,res)=>{
    const address=new URL(req.url,"http://127.0.0.1");
    if (address.pathname==="/arena/updated.json" && hold) { onHold?.();return; }
    requestOrder.push(address.pathname);
    if (address.pathname==="/pve/updated.json" && fail) return res.writeHead(503).end();
    res.setHeader("Content-Type","application/json");
    res.end("{}");
  });
  const result=async options=>{
    const cmd=["drain-profile-queues",players,progression];
    const { stdout }=await exec(rustBackendBinary(),cmd,options);
    return records(stdout);
  };
  assert.ok(await getStore("regular"));
  createSqliteProgressionStore(history);
  upsertSqliteSeasonCycle(history,{cycleId,mode:"seasonal",startsAt:started,endsAt:null,enabled:true,upstreamContract:"direct_profile"});
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  const env={PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
    PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+20_000),AVERAGE_PUBLICATIONS_ENABLED:"false",
    ARENA_PROFILE_SYNC_MAX_RETRIES:"0",REGULAR_PROFILE_SYNC_MAX_RETRIES:"0",PVE_PROFILE_SYNC_MAX_RETRIES:"0",
    SEASONAL_CYCLE_ID:cycleId,SEASONAL_STARTS_AT:String(started),SEASONAL_ENABLED:"true",
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",
    SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json",SEASONAL_FEED_MAX_RETRIES:"0"};
  const complete=await result({env,timeout:15_000});
  const report=complete.at(-1);
  assert.deepEqual(complete.slice(0,-1).map(event=>event.mode),["arena","regular","pve","seasonal"]);
  assert.deepEqual(requestOrder.filter(path=>path.endsWith("updated.json")),
    ["/arena/updated.json","/profile/updated.json","/pve/updated.json","/pvp-season/updated.json"]);
  assert.equal(report.collectorsComplete,true);
  assert.equal(report.legacyParserRefresh,"not_run");
  assert.deepEqual(Object.keys(report.modes).sort(), ["arena","pve","regular","seasonal"]);
  assert.ok(Object.values(report.modes).every(mode=>mode.feedHttpStatus===200&&mode.backlog===0));
  fail=true;
  await assert.rejects(result({env:{...env,PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+7200)},timeout:12_000}),error=>{
    const partial=records(error.stdout).at(-1);
    return error.code===75 && partial.reason==="deadline" && partial.modes.pve.complete===false &&
      partial.modes.arena.complete && partial.modes.regular.complete && partial.modes.seasonal.complete;
  });
  hold=true;
  const pending=new Promise(resolve=>{onHold=resolve;});
  const worker=spawn(rustBackendBinary(),["drain-profile-queues",players,progression],{
    env:{...env,PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+20_000)},stdio:["ignore","pipe","pipe"],
  });
  let text="",errors="";
  worker.stdout.setEncoding("utf8").on("data",chunk=>{text+=chunk;});
  worker.stderr.setEncoding("utf8").on("data",chunk=>{errors+=chunk;});
  const exit=new Promise(resolve=>worker.once("close",resolve));
  try {
    await Promise.race([pending,exit.then(code=>assert.fail(`early exit ${code}: ${errors}`))]);
    worker.kill("SIGTERM");
    assert.equal(await exit,143);
    assert.equal(records(text).at(-1).reason,"signal");
    const check=new DatabaseSync(players,{readOnly:true});
    try { assert.equal(check.prepare("SELECT COUNT(*) AS n FROM arena_profile_sync_lease").get().n,0); }
    finally{check.close();}
  } finally {
    if(worker.exitCode==null && worker.signalCode==null){
      const stopped=once(worker,"close",{signal:AbortSignal.timeout(10_000)});
      worker.kill("SIGKILL");
      await stopped;
    }
  }
});
