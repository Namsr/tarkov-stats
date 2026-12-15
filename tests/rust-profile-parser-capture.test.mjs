import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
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

test("four legacy candidates fetch directly and persist through native validators without site HTTP or Node", {
  skip: process.env.PVE_SYNC_HTTP_FIXTURE!=="1" && "debug backend and controlled HTTP fixture required",
  timeout:20_000,
},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-parser-capture-"));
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
  const players=join(dir,"players.db"),progression=join(dir,"progression.db");
  process.env.SQLITE_PATH=players;
  process.env.BANS_SQLITE_PATH=join(dir,"bans.db");
  process.env.PROGRESSION_SQLITE_PATH=progression;
  const { getStore }=await import("../lib/db.ts");
  const { createSqliteProgressionStore }=await import("../lib/progression-db.ts");
  const { upsertSqliteSeasonCycle }=await import("../lib/seasonal/storage.ts");
  const { initializeArenaSchema }=await import("../lib/arena/storage.ts");
  history=new DatabaseSync(progression);
  const ts=Math.floor(Date.now()/1000)*1000-60_000,started=ts-86_400_000,cycleId="capture-cycle";
  const arena=JSON.parse(readFileSync(new URL("./fixtures/arena-compare-profiles.json",import.meta.url),"utf8"))[0];
  const season=JSON.parse(readFileSync(new URL("./fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const regular=aid=>({ aid,updated:ts,info:{nickname:"Legacy fixture",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},skills:{Common:[{Id:"skill",Progress:1,LastAccess:1763154000}]},achievements:{x:12}});
  const paths=[];
  server=createServer((req,res)=>{
    const address=new URL(req.url,"http://127.0.0.1");
    assert.equal(req.method,"GET");
    assert.equal(req.headers.authorization,undefined);
    paths.push(address.pathname);
    if(address.pathname==="/regular/items") return res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:1000}]}}));
    const fixture={
      "/profile/771.json":regular(771),"/pve/772.json":regular(772),
      "/arena/773.json":{...arena,aid:773,updated:ts},
      "/pvp-season/774.json":{...season,aid:774,updated:ts,skills:{Common:[]},achievements:{}},
      "/profile/775.json":regular(777),
    };
    if(!(address.pathname in fixture))return res.writeHead(404).end();
    res.end(JSON.stringify(fixture[address.pathname]));
  });
  assert.ok(await getStore("regular"));
  current=new DatabaseSync(players);
  initializeArenaSchema(current);
  createSqliteProgressionStore(history);
  upsertSqliteSeasonCycle(history,{cycleId,mode:"seasonal",startsAt:started,endsAt:null,enabled:true,upstreamContract:"direct_profile"});
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  const env={PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
    AVERAGE_PUBLICATIONS_ENABLED:"false",
    SEASONAL_CYCLE_ID:cycleId,SEASONAL_STARTS_AT:String(started),SEASONAL_ENABLED:"true",
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",
    SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json"};
  const run=(mode,cycle,aid,observed=ts)=>exec(rustBackendBinary(),[
    "capture-profile-parser-candidate",players,progression,mode,cycle,String(aid),String(observed),
  ],{env,timeout:6000,encoding:"utf8"}).then(({stdout})=>JSON.parse(stdout));
  for(const [mode,cycle,aid] of [["regular","-",771],["pve","-",772],["arena","-",773],["pvp-season",cycleId,774]]){
    const response=await run(mode,cycle,aid);
    assert.equal(response.outcome,"completed",mode);
    assert.equal(response.profileUpdatedAt,ts,mode);
  }
  const proof=()=>[
    history.prepare("SELECT mode,aid FROM progression_snapshots ORDER BY aid").all().map(row=>Object.values(row)),
    current.prepare("SELECT DISTINCT aid,parser_version FROM arena_mode_stats WHERE aid=773").all().map(row=>Object.values(row)),
  ];
  const saved=proof();
  assert.deepEqual(saved,[[["regular",771],["pve",772],["seasonal",774]],[[773,5]]]);
  assert.deepEqual(paths.slice(0,5),["/profile/771.json","/regular/items","/pve/772.json","/arena/773.json","/pvp-season/774.json"]);
  assert.equal((await run("regular","-",999)).state,"not_found");
  await assert.rejects(run("regular","-",775),error=>error.code===1);
  await assert.rejects(run("regular","-",771,ts+2000),error=>error.code===75&&JSON.parse(error.stdout).state==="stale");
  const noArchiveRequest=paths.length;
  await assert.rejects(run("pvp-season","archived",774),error=>error.code===1);
  assert.equal(paths.length,noArchiveRequest);
  assert.deepEqual(proof(),saved);
});
