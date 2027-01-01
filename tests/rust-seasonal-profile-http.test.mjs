import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { createSeasonalPopulationFixture, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { sendProfile, startRustBackend, startTsGetAdapter, waitForCondition } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({resolve(specifier,context,nextResolve) {
  if(specifier==="next/server") return { shortCircuit:true,
    url:pathToFileURL(resolve("tests/fixtures/favorite-stats-next-shim.mjs")).href };
  try {return nextResolve(specifier,context);} catch(error) {
    if(specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return nextResolve(`${specifier}.ts`,context);
    throw error;
  }
}});

const route="/api/player/profile";
async function request(app, aid, query = "", options = {}) {
  const response=await fetch(app.base+route+"?mode=seasonal&aid="+aid+query,
    {signal:AbortSignal.timeout(6000),...options});
  const text=await response.text();
  return {status:response.status,headers:response.headers,data:text?JSON.parse(text):null};
}

test("native profile HTTP serves the active Seasonal path with storage parity, capture, and safe retention", {timeout:45_000}, async (t) => {
  const f=await createSeasonalPopulationFixture("rust-seasonal-profile-http-");
  f.seasonalDb.exec("PRAGMA busy_timeout=1000");
  const apps=[];
  t.after(async()=>{for(const app of apps)await app.stop();await f.cleanup(t);});
  const cycle=SEASONAL_TEST_CYCLE, previous="archive-s0", aid=6401;
  const now=Date.now(), day=86_400_000, starts=now-20*day, version=now-day;
  const query="&cycle="+cycle;
  const environment={
    SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:cycle,SEASONAL_STARTS_AT:new Date(starts).toISOString(),
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json",
    SEASONAL_COLLECTION_SOURCE:"operator",ACHIEVEMENTS_CACHE_DIR:f.directory,
  };
  Object.assign(process.env,environment);
  f.seed([{aid,nickname:"Saved Seasonal",lifetime_pvp_hours:150,pmc_raids:100,pmc_survived:50,
    snapshot:{pmc_raids:100,pmc_survived:50,prestige:2,achievements:JSON.stringify([{id:"first_raid",unlockedAt:starts+day}])}}],now);
  f.seed([{aid,cycle_id:previous,nickname:"Archive not active",snapshot:{achievements:"[]"}}],now);
  f.seedSeasonal([{aid:6402,nickname:"Repair one baseline",lifetime_pvp_hours:150,pmc_raids:100,pmc_survived:50}],now);
  f.seasonalDb.prepare("UPDATE season_cycles SET starts_at=? WHERE cycle_id=?").run(starts,cycle);
  f.seasonalDb.prepare("UPDATE player_profiles SET pvp_stats_parser_version=1,snapshot_count=1 WHERE aid=?").run(aid);
  f.seasonalDb.prepare("UPDATE player_profiles SET pvp_stats_parser_version=1,snapshot_count=0 WHERE aid=?").run(6402);
  const { getModerationStore }=await import("../lib/admin/moderation-db.ts");
  const moderation=await getModerationStore();
  moderation.saveRisk({aid,mode:"seasonal",cycleId:cycle,score:22,tier:"medium",scope:"seasonal",
    profileUpdatedAt:version,evaluatedAt:now,scoreVersion:2,sampleN:30,confidence:1,
    factors:[{key:"pmc_kd_ratio",points:0,value:1,z:0,moderatorOnly:"not public"}]});
  const label={id:"first_raid",name:"First raid",nameEn:"First raid",nameRu:"Первый рейд",rarity:"common",side:"pmc",
    playersCompletedPercent:0,adjustedPlayersCompletedPercent:0,descriptionEn:null,descriptionRu:null,imageUrl:null};
  await writeFile(join(f.directory,"achievements-seasonal.json"),JSON.stringify({
    version:2,mode:"seasonal",cycleId:cycle,savedAt:now,entries:[label],
  }));
  async function start(extra={}) {
    const app=await startRustBackend({...environment,PATH:"",RUST_SEASONAL_PROFILE_API_ENABLED:"true",
      RUST_REGULAR_PROFILE_API_ENABLED:"false",RUST_PVE_PROFILE_API_ENABLED:"false",RUST_ARENA_PROFILE_API_ENABLED:"false",
      AVERAGE_PUBLICATIONS_ENABLED:"false",...extra});
    apps.push(app);return app;
  }
  const native=await start();
  assert.equal((await request(await start({RUST_SEASONAL_PROFILE_API_ENABLED:"false"}),aid,query)).status,404);
  assert.equal((await request(native,aid)).status,400);
  assert.equal((await request(native,aid,"&cycle=persistent")).status,400);
  assert.equal((await request(native,aid,"&cycle=unknown")).status,404);
  const catalog=await (await fetch(native.base+"/api/seasonal/cycles")).json();
  assert.deepEqual(catalog.map(s=>s.cycleId),[cycle,previous]);
  assert.equal(catalog[1].endsAt,starts);
  const archived=await request(native,aid,"&cycle="+previous+"&refresh=1&wait=1");
  assert.equal(archived.status,200);
  assert.equal(archived.data.archived,true);
  assert.equal(archived.data.profile.nickname,"Archive not active");
  assert.equal(archived.data.identity.cycleId,previous);
  assert.deepEqual(archived.data.capture,{inserted:false,status:"stored"});
  assert.equal(archived.data.risk,null);
  const missing=await request(native,6402,"&cycle="+previous);
  assert.equal(missing.status,404);
  assert.equal(missing.data.archived,true);
  const actual=await request(native,aid,query);
  assert.equal(actual.status,200,JSON.stringify(actual.data)+native.logs());
  assert.equal(actual.data.capture.status,"stored");
  assert.equal(actual.data.risk.score,22);
  assert.equal(actual.data.viewModel.achievements.items[0].name,"First raid");
  assert.equal(actual.headers.get("cache-control"),"public, max-age=60, stale-while-revalidate=300");
  assert.ok(!JSON.stringify(actual.data).includes("moderatorOnly"));

  const { GET }=await import("../app/api/player/profile/route.ts");
  const { NextRequest }=await import("next/server");
  const fetchLoopback=globalThis.fetch;
  t.mock.method(globalThis,"fetch",(input,init)=>{
    assert.equal(new URL(input instanceof Request?input.url:input).hostname,"127.0.0.1","fixture must not call external sources");
    return fetchLoopback(input,init);
  });
  const legacy=await startTsGetAdapter(GET,NextRequest);
  apps.push(legacy);
  const saved=await request(legacy,aid,"&cycle="+previous+"&refresh=1");
  assert.equal(saved.status,200);
  assert.equal(saved.data.archived,true);
  assert.equal(saved.data.profile.nickname,archived.data.profile.nickname);
  const expected=await request(legacy,aid,query);
  assert.equal(expected.status,200,JSON.stringify(expected.data));
  assert.deepEqual(actual.data,expected.data);
  const repaired=await request(native,6402,query);
  assert.equal(repaired.status,200);
  assert.deepEqual(repaired.data.capture,{inserted:true,status:"baseline"});
  assert.equal((await request(native,6402,query)).data.capture.status,"stored");

  await t.test("cold Seasonal snapshot capture, queue bookkeeping and risk run locally without Node",{
    skip:process.env.PVE_SYNC_HTTP_FIXTURE!=="1" && "debug backend and controlled HTTP fixture required",
  },async()=>{
    const fixture=JSON.parse(await readFile(new URL("./fixtures/seasonal-game-mode.json",import.meta.url),"utf8")).profile;
    const perks=["69c41a86383fc5c9ad03f3d5","6a578b8c5372fb646802e5fa"];
    fixture.selectedSeasonalPerkIds=[...perks,perks[0],"invalid"];
    const calls=[];
    let next=now,name="New Seasonal",mode="good";
    const source=createServer((req,res)=>{
      const url=new URL(req.url,"http://127.0.0.1");
      calls.push({path:url.pathname,search:url.search,auth:req.headers.authorization,cookie:req.headers.cookie});
      if(mode==="missing"){res.writeHead(404).end();return;}
      if(mode==="error"){res.writeHead(503).end();return;}
      const requested=Number(url.pathname.split("/").at(-1).split(".")[0]);
      const payload=structuredClone(fixture);
      payload.aid=requested+(mode==="wrong"?1:0);
      payload.updated=next;
      payload.skills.Common.forEach(skill=>{skill.LastAccess=Math.floor(next/1000);});
      payload.info.nickname=name;
      payload.achievements.first_raid=Math.floor((starts+day)/1000);
      payload.pmcStats.eft.totalInGameTime=540000;
      if(mode==="no-raids"){
        payload.pmcStats.eft.overAllCounters.Items=[];
        payload.scavStats.eft.overAllCounters.Items=[];
      }
      if(mode==="invalid")delete payload.pmcStats;
      res.setHeader("Content-Type","application/json");
      sendProfile(req, res, payload);
    });
    try {
      await new Promise(resolve=>source.listen(0,"127.0.0.1",resolve));
      const pilot=await start({NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+source.address().port});
      const coldAid=9400;
      const cold=await request(pilot,coldAid,query,{headers:{authorization:"Bearer do-not-forward",cookie:"local=no"}});
      assert.equal(cold.status,200,JSON.stringify(cold.data)+pilot.logs());
      assert.equal(cold.data.profile.nickname,name);
      assert.equal(cold.data.profile.profileUpdatedAt,next);
      assert.deepEqual(cold.data.profile.selectedSeasonalPerkIds,perks);
      assert.deepEqual(cold.data.capture,{inserted:true,status:"baseline"});
      assert.deepEqual(calls[0],{path:"/pvp-season/9400.json",search:"",auth:undefined,cookie:undefined});
      assert.equal(cold.data.viewModel.achievements.items[0].name,"First raid");
      await waitForCondition(()=>f.seasonalDb.prepare(`SELECT 1 FROM scan_tasks
          WHERE mode='seasonal' AND cycle_id=? AND aid=? AND kind='profile'`).get(cycle,coldAid),"native Seasonal queue bookkeeping");
      const admin=new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH,{readOnly:true});
      try{
        admin.exec("PRAGMA busy_timeout=1000");
        await waitForCondition(()=>admin.prepare("SELECT 1 FROM risk_evaluations WHERE aid=? AND mode='seasonal' AND cycle_id=?").get(coldAid,cycle),
          "native Seasonal background risk published");
      }finally{admin.close();}
      const stored=await request(pilot,coldAid,query);
      assert.equal(stored.data.capture.status,"stored");
      assert.deepEqual(stored.data.profile.selectedSeasonalPerkIds,perks);
      assert.equal(calls.length,1);
      next+=3000;name="New Seasonal version";
      const refreshed=await request(pilot,coldAid,query+"&refresh=1");
      assert.equal(refreshed.status,200);
      assert.equal(refreshed.data.profile.nickname,name);
      assert.equal(refreshed.headers.get("cache-control"),"no-store");
      assert.match(calls[1].search,/^\?v=\d+$/);
      mode="wrong";assert.equal((await request(pilot,9401,query)).status,502);
      assert.equal(f.seasonalDb.prepare("SELECT 1 FROM player_profiles WHERE aid=9401").get(),undefined);
      mode="no-raids";
      const none=await request(pilot,9402,query);
      assert.equal(none.status,200);
      assert.equal(none.data.profile.counters.pmcRaids,0);
      mode="invalid";assert.equal((await request(pilot,9405,query)).status,502);
      mode="missing";
      const absent=await request(pilot,9403,query);
      assert.equal(absent.status,404);
      assert.equal(absent.data.code,"mode_profile_unavailable");
      assert.equal((await request(pilot,coldAid,query+"&refresh=1")).data.profile.nickname,name);
      mode="error";assert.equal((await request(pilot,9404,query)).status,502);
      const fallback=await request(pilot,coldAid,query+"&refresh=1&wait=1");
      assert.equal(fallback.data.profile.nickname,name);
      assert.equal(fallback.data.refreshFailed,true);
      assert.equal(refreshed.data.refreshFailed,undefined);
    }finally{source.closeAllConnections();source.close();}
  });
});
