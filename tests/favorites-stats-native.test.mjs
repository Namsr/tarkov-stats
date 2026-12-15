import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createArenaSeasonalFixture, ARENA_TEST_MODES } from "./fixtures/rust-arena-seasonal-data.mjs";
import { seedRouteOwners } from "./fixtures/rust-cohort-data.mjs";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

const owner="fixture-native-favorites";
const secret="synthetic test-only favorites stats secret";
const route="/api/favorites/stats";

registerHooks({resolve(specifier,context,nextResolve) {
  if(specifier==="next/server") return nextResolve("next/server.js",context);
  // Only the old framework session context is supplied by the test. The
  // legacy GET, SQLite, normalizers and upstream shape remain real.
  if(specifier==="@/lib/auth/session") {
    return {shortCircuit:true,url:"data:text/javascript,"+encodeURIComponent("export async function getSession(){return { sub:"+JSON.stringify(owner)+" }}")};
  }
  if(specifier.startsWith("next/dist/")) return nextResolve(specifier,context);
  try {return nextResolve(specifier,context);}
  catch(error) {
    if(specifier.startsWith(".")&&!/\.[cm]?[jt]sx?$/.test(specifier)) return nextResolve(specifier+".ts",context);
    throw error;
  }
}});

async function fixture(t,tag) {
  const f=await createArenaSeasonalFixture("native-fav-"+tag+"-");
  const apps=[];
  t.after(async()=>{
    for (const app of apps.reverse()) await app.stop();
    f.close();
    removeClosedFixture(t,f.directory);
  });
  const { getFavoritesStore }=await import("../lib/db.ts");
  const old=await getFavoritesStore();
  let stamp=Date.now()-40000;
  async function add(aid,mode="regular",nickname="saved favorite",subject=owner) {
    await old.add(subject,aid,nickname,"private fixture note",{mode,cycleId:mode==="seasonal"?"fixture-season":"persistent"});
    f.playersDb.prepare("UPDATE favorites SET created_at=? WHERE user_sub=? AND aid=?").run(++stamp,subject,aid);
  }
  const cookie=async(sub=owner)=>"session="+await new SignJWT({name:"Same",email:"same@example.test"}).setSubject(sub)
    .setProtectedHeader({alg:"HS256"}).setExpirationTime("1h").sign(new TextEncoder().encode(secret));
  const ownerCookie=await cookie();
  let ip=50;
  async function start(extra={}) {
    const app=await startRustBackend({AUTH_SECRET:secret,NODE_ENV:"production",PATH:"",
      TRUSTED_IP_HEADER:"x-fixture-ip",RUST_FAVORITE_STATS_API_ENABLED:"true",...extra});
    apps.push(app);
    return app;
  }
  async function get(app,query="",headers={}) {
    const res=await fetch(app.base+route+query,{headers:{cookie:ownerCookie,"x-fixture-ip":"192.0.2."+ ++ip,...headers},
      signal:AbortSignal.timeout(14000)});
    assert.equal(res.headers.get("cache-control"),"no-store");
    return [res.status,await res.json()];
  }
  return {...f,old,add,cookie,start,get,ownerCookie};
}

test("native favorite statistics router matches saved and refreshed behavior", {timeout:45000}, async (t)=>{
  const f=await fixture(t,"saved");
  await t.test("real legacy stored response for four modes without refreshing", async(st)=>{
  const { GET }=await import("../app/api/favorites/stats/route.ts");
  const { NextRequest }=await import("next/server");
  const ts=await startTsGetAdapter(GET,NextRequest);
  st.after(()=>ts.stop());
  const persisted=await seedRouteOwners(9000,1,"regular");
  await f.add(persisted.matched[0]); await f.add(9002,"pve");
  await f.add(9003,"arena"); await f.add(9004,"arena"); await f.add(9005,"seasonal");
  await f.add(9999,"pve","private to viewer","other-viewer");
  f.seedPlayers([{aid:9002,stats_json:JSON.stringify({nickname:"Stored PvE",level:20,kdRatio:0})}],Date.now(),"pve");
  f.seedPlayers([{aid:9003,nickname:"Native Arena",stats_json:JSON.stringify({nickname:"ignored"})},
    {aid:9004,nickname:"Legacy Arena",stats_json:JSON.stringify({nickname:"Legacy Arena",level:12})}],Date.now(),"arena");
  const { encodeStorageJson }=await import("../lib/storage-json.ts");
  const raw=encodeStorageJson({normalized:{source:"complete_mode_sum"},sourceCounters:{padding:"x".repeat(8192)}});
  for (const mode of ARENA_TEST_MODES) {
    f.seedArena([{aid:9003,arena_mode:mode,hours:mode==="overall"?25:20,games_count:0,
      kd_ratio:-1,win_rate:null,headshot_rate:3,raw_json:raw}]);
  }
  f.seedArena([{aid:9004,arena_mode:"lastHero"}]);
  const native=await f.start();
  const [status,data]=await f.get(native);
  const old=await fetch(ts.base+route,{headers:{"x-real-ip":"192.0.2.15"}});
  assert.equal(old.status,200);
  assert.equal(status,200);
  assert.deepEqual(data,await old.json());
  const complete=data.favorites.find(x=>x.aid===9003);
  assert.equal(complete.arena.overall.source,"complete_mode_sum");
  assert.equal(complete.arena.overall.counters.matches,0);
  assert.equal(complete.arena.modes.lastHero.hours,null);
  assert.equal(data.favorites.find(x=>x.aid===9004).arenaStatus,"legacy_incomplete");
  assert.equal(data.favorites.find(x=>x.aid===9005).stats,null);
  const viewer=await f.get(native,"",{cookie:await f.cookie("other-viewer")});
  assert.deepEqual(viewer[1].favorites.map(row=>row.aid),[9999]);
  assert.deepEqual(await f.get(native,"",{cookie:""}),[401,{error:"Unauthorized"}]);
  const empty=await f.get(native,"",{cookie:await f.cookie("unseeded")});
  assert.deepEqual(empty,[200,{favorites:[]}]);
  const disabled=await f.start({RUST_FAVORITE_STATS_API_ENABLED:"false"});
  assert.equal((await fetch(disabled.base+route)).status,404);
  for(let i=0;i<7;i++){
    const [code]=await f.get(native,"",{cookie:"","x-fixture-ip":"192.0.2.17","x-forwarded-for":"192.0.2."+i});
    assert.equal(code,i<6?401:429);
  }
  assert.equal((await fetch(native.base+route,{method:"OPTIONS"})).headers.get("allow"),"GET, HEAD, OPTIONS");
  });
  await t.test("refresh bounds network work and preserves per-mode updates", async(st)=>{
  if(process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return st.skip("debug native backend and controlled HTTP source required");
  f.playersDb.exec("DELETE FROM favorites");
  await seedRouteOwners(9100,4,"regular");
  const at=Date.now()+1000;
  let step="first",peak=0,active=0,levelsCalls=0;
  const calls=[];
  const raw=(aid)=>({aid,updated:at,info:{nickname:"fresh-"+aid,side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:432000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:25},{Key:["Deaths"],Value:10},{Key:["KilledPmc"],Value:17}]}}},
    skills:{Common:[]},achievements:{joined:at-10}});
  const arena=(aid)=>({aid,updated:at,info:{nickname:"fresh Arena",side:"Usec"},
    stat:{totalInGameTime:4200,arenaOverAllCounters:{
      UnrankedOverall:{Counters:{GamesCount:12,BestArp:2030}},
      UnrankedTeamFight:{Counters:{GamesCount:12,ArenaWins:6,Kills:30,Deaths:15,DamageDealt:100.5}},
    }},achievements:{}});
  const source=createServer((req,res)=>{
    const address=new URL(req.url,"http://127.0.0.1");
    if(address.pathname==="/regular/items") {
      levelsCalls++;res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:2000}]}}));return;
    }
    const aid=Number(address.pathname.split("/").at(-1).split(".")[0]);
    calls.push({step,aid,path:address.pathname,query:address.search,auth:req.headers.authorization,cookie:req.headers.cookie});
    active++;peak=Math.max(peak,active);
    res.once("close",()=>active--);
    if(step==="deadline") return;
    setTimeout(()=>{
      if(aid===9100){res.writeHead(503).end();return;}
      if(aid===9101){res.writeHead(404).end();return;}
      if(aid===9102){res.end(JSON.stringify(raw(aid+99)));return;}
      res.end(JSON.stringify(address.pathname.startsWith("/arena/")?arena(aid):raw(aid)));
    },25);
  });
  await new Promise((ok,reject)=>{source.once("error",reject);source.listen(0,"127.0.0.1",ok);});
  t.after(()=>{source.closeAllConnections();source.close();});
  const native=await f.start({NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+source.address().port});
  for(const aid of [9100,9101,9102,9103,9110]) await f.add(aid);
  await f.add(9111,"arena"); await f.add(9112,"pve"); await f.add(9113,"seasonal");
  await f.add(9110,"regular","must not rewrite","other-viewer");
  f.seedPlayers([{aid:9112,stats_json:JSON.stringify({nickname:"Stored PvE"})}],Date.now(),"pve");
  const [first,initial]=await f.get(native);
  assert.equal(first,200);
  assert.deepEqual(calls.map(x=>[x.path,x.query]),[["/profile/9110.json",""]]);
  assert.equal(initial.favorites.find(x=>x.aid===9110).stats.level,2);
  assert.equal(initial.favorites.find(x=>x.aid===9110).nickname,"fresh-9110");
  assert.equal(f.playersDb.prepare("SELECT nickname FROM favorites WHERE user_sub='other-viewer' AND aid=9110").get().nickname,"must not rewrite");
  step="force";
  const [second,refreshed]=await f.get(native,"?refresh=1");
  assert.equal(second,200);
  const forced=calls.filter(x=>x.step==="force");
  assert.deepEqual(forced.map(x=>x.aid).sort(),[9100,9101,9102,9103,9110,9111]);
  assert.ok(forced.every(x=>/^\?v=\d+$/.test(x.query)));
  assert.ok(calls.every(x=>x.auth===undefined&&x.cookie===undefined));
  assert.ok(peak<=2);
  assert.equal(levelsCalls,1);
  const byAid=Object.fromEntries(refreshed.favorites.map(row=>[row.aid,row]));
  assert.equal(byAid[9100].stats.nickname,"synthetic-owner","transient failure retains saved profile");
  assert.equal(byAid[9101].stats,null,"explicit Regular 404 removes the stale stats from this reply");
  assert.equal(byAid[9102].stats.nickname,"synthetic-owner","wrong upstream AID never writes or replaces");
  assert.equal(byAid[9103].stats.nickname,"fresh-9103");
  assert.equal(byAid[9111].arena.nickname,"fresh Arena");
  assert.equal(byAid[9111].arenaStatus,undefined);
  assert.equal(byAid[9112].stats.nickname,"Stored PvE");
  assert.equal(byAid[9113].stats,null);
  assert.equal(f.playersDb.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid=9111").get().n,6);
  assert.equal(f.seasonalDb.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid IN(9103,9110)").get().n,3);
  const brokenRoot=mkdtempSync(join(tmpdir(),"native-fav-lock-"));
  t.after(()=>removeClosedFixture(t,brokenRoot));
  const broken=join(brokenRoot,"blocked");
  mkdirSync(broken);
  // A store that cannot be opened is still the authenticated empty state.
  assert.deepEqual(await f.get(await f.start({SQLITE_PATH:broken})),[200,{favorites:[]}]);
  f.playersDb.exec("DELETE FROM favorites");
  await seedRouteOwners(9201,6,"regular");
  for(let id=9201;id<=9206;id++) await f.add(id);
  step="deadline";
  const started=performance.now();
  const [deadline,trimmed]=await f.get(native,"?refresh=1");
  const elapsed=performance.now()-started;
  assert.equal(deadline,200);
  assert.ok(elapsed>=9000 && elapsed<13500,`the shared response deadline must apply: ${elapsed}`);
  const cancelled=calls.filter(x=>x.step==="deadline");
  assert.ok(cancelled.length>=2&&cancelled.length<=4,"the deadline must not start more upstream work");
  assert.ok(trimmed.favorites.every(row=>row.stats.nickname==="synthetic-owner"));
  });
});
