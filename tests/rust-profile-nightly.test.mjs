import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join,resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { nativeProfileFixtureBinary, verifyProfileFixtureOrigin } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if(specifier.startsWith("@/")) return {shortCircuit:true,url:pathToFileURL(resolve(specifier.slice(2)+".ts")).href};
    return nextResolve(specifier,context);
  },
});
const exec=promisify(execFile);
const fixtureBinary = nativeProfileFixtureBinary();

test("one native night runs real collectors and their legacy-parser replay under the same deadline",{
  skip:!fixtureBinary&&"debug backend and controlled HTTP fixture required",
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
  const binary = fixtureBinary;
  if (process.platform === "linux") {
    const { stdout } = await exec(binary, ["init-seasonal-schema", "--synthetic-export-sqlite"], {
      env: { PATH: "", NODE_ENV: "test" },
      encoding: "buffer", maxBuffer: 8 * 1024 * 1024, timeout: 10_000,
    });
    assert.equal(stdout.subarray(0, 16).toString("binary"), "SQLite format 3\0");
    writeFileSync(progression, stdout, { flag: "wx", mode: 0o600 });
  }
  history=new DatabaseSync(progression);
  const ts=Math.floor(Date.now()/1000)*1000-60_000,started=ts-86_400_000,cycleId="night-cycle";
  const raw={aid:981,updated:ts,info:{nickname:"Legacy fixture",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},achievements:{x:12}};
  const calls=[];
  let fail=false,hold=false,onHold;
  server=createServer((req,res)=>{
    const address=new URL(req.url,"http://127.0.0.1");
    assert.equal(req.method,"GET");
    assert.equal(req.headers.authorization,undefined);
    calls.push(address.pathname);
    if(address.pathname==="/arena/updated.json"&&hold){onHold();return;}
    if(address.pathname.endsWith("/updated.json")){
      if(address.pathname==="/pve/updated.json"&&fail)return res.writeHead(503).end();
      return res.end("{}");
    }
    if(address.pathname==="/profile/981.json")return res.end(JSON.stringify(raw));
    if(address.pathname==="/regular/items")return res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:1000}]}}));
    res.writeHead(404).end();
  });
  if (process.platform === "linux") {
    // Both inputs are fresh synthetic files owned by this case. Use the same
    // staged Rust command, not a TS bootstrap or ad hoc CREATE TABLE fixture.
    assert.equal(existsSync(players), false);
    const initialized = await exec(binary, ["init-players-core-schema", players], {
      env: { PATH: "", NODE_ENV: "test" }, timeout: 10_000,
    });
    assert.equal(initialized.stdout, "");
    // New synthetic source and no prior publication destination or cursor.
    // Reuse the audited Rust installer, not a second schema implementation.
    const installJournal = async () => JSON.parse((await exec(binary,
      ["install-leaderboard-profile-journal", players], {
        env: { PATH: "", NODE_ENV: "test" }, timeout: 10_000,
      })).stdout);
    const firstJournal = await installJournal();
    assert.equal(firstJournal.journalCreated, true);
    assert.equal(firstJournal.journalRevision, 1);
    assert.equal(firstJournal.fullRebuildRequired, true);
    const repeatedJournal = await installJournal();
    assert.deepEqual(repeatedJournal, {
      journalCreated: false, indexChanged: false, updatedTriggers: [],
      journalRevision: 1, fullRebuildRequired: false,
    });
  } else {
    const { getStore }=await import("../lib/db.ts");
    assert.ok(await getStore("regular"));
  }
  current=new DatabaseSync(players);
  if (process.platform === "linux") {
    history.prepare(`INSERT INTO season_cycles(mode,cycle_id,starts_at,ends_at,enabled,upstream_contract)
      VALUES('seasonal',?,?,NULL,1,'direct_profile')`).run(cycleId, started);
  } else {
    const { createSqliteProgressionStore }=await import("../lib/progression-db.ts");
    const { upsertSqliteSeasonCycle }=await import("../lib/seasonal/storage.ts");
    createSqliteProgressionStore(history);
    upsertSqliteSeasonCycle(history,{cycleId,mode:"seasonal",startsAt:started,endsAt:null,enabled:true,upstreamContract:"direct_profile"});
  }
  current.prepare("INSERT INTO players(aid,nickname,side,profile_updated_at,fetched_at) VALUES(981,'Old','USEC',?,?)").run(ts,ts);
  const journalRevision = () => current.prepare(
    "SELECT revision FROM leaderboard_profile_changes WHERE mode='regular' AND aid=981"
  ).get()?.revision ?? 0;
  const beforeReplayJournal = journalRevision();
  assert.equal(beforeReplayJournal, 1);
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
  await verifyProfileFixtureOrigin(binary, join(dir, "never-create-origin-check.db"), env);
  const args=["run-native-profile-night",players,progression,checkpoint,lock];
  const run=remaining=>exec(binary,args,{env:{...env,PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+remaining)},timeout:15_000,encoding:"utf8"})
    .then(({stdout})=>JSON.parse(stdout));
  const short=await run(20_000);
  assert.equal(short.ok,true);
  assert.equal(short.legacyParserRefresh,"short_window");
  assert.equal(existsSync(checkpoint),false);
  assert.ok(!calls.includes("/profile/981.json"));
  fail=true;
  const failedStart = calls.length;
  await assert.rejects(run(7500),error=>{
    const report=JSON.parse(error.stdout);
    return error.code===75&&!report.ok&&report.phase==="collectors"&&report.legacyParserRefresh==="not_run";
  });
  assert.equal(existsSync(checkpoint),false);
  assert.ok(calls.slice(failedStart).includes("/pve/updated.json"), "the failed run reached the injected PvE failure");
  fail=false;
  const completeStart = calls.length;
  const complete=await run(120_000);
  assert.equal(complete.ok,true);
  assert.equal(complete.collectors.collectorsComplete,true);
  assert.equal(complete.collectors.modes.seasonal.complete, true);
  assert.ok(calls.slice(completeStart).includes("/pvp-season/updated.json"), "the complete run reached the real Seasonal collector");
  assert.equal(history.prepare("SELECT COUNT(*) AS n FROM seasonal_profile_sync_lease").get().n,0);
  assert.equal(complete.legacyParserRefresh.processed,1);
  assert.ok(journalRevision() > beforeReplayJournal, "real Regular change advanced the installed profile journal");
  assert.equal(JSON.parse(readFileSync(checkpoint,"utf8")).modes.regular.completed,1);
  assert.equal(existsSync(lock),false);
  assert.equal(calls.filter(path=>path==="/profile/981.json").length,1);
  assert.equal(history.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode='regular' AND aid=981").get().n,1);
  hold=true;
  const pending=new Promise(resolve=>{onHold=resolve;});
  const child=spawn(binary,args,
    {env:{...env,PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+120_000)},stdio:["ignore","pipe","pipe"]});
  let stdout="",stderr="";
  child.stdout.setEncoding("utf8").on("data",chunk=>{stdout+=chunk;});
  child.stderr.setEncoding("utf8").on("data",chunk=>{stderr+=chunk;});
  const closed=new Promise(resolve=>child.once("close",resolve));
  try {
    await Promise.race([pending,closed.then(code=>assert.fail(`early exit ${code}: ${stderr}`))]);
    child.kill("SIGTERM");
    assert.equal(await closed,143);
    assert.equal(JSON.parse(stdout).reason,"signal");
    assert.equal(current.prepare("SELECT COUNT(*) AS n FROM arena_profile_sync_lease").get().n,0);
  } finally {
    if(child.exitCode==null && child.signalCode==null){
      const stopped=once(child,"close",{signal:AbortSignal.timeout(10_000)});
      child.kill("SIGKILL");
      await stopped;
    }
  }
});
