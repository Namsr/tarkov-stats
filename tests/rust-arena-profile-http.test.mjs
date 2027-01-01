import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import assert from "node:assert/strict";
import { existsSync, mkdirSync, symlinkSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { registerHooks } from "node:module";
import test from "node:test";
import { createArenaSeasonalFixture, ARENA_TEST_MODES } from "./fixtures/rust-arena-seasonal-data.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { sendProfile, startRustBackend, waitForCondition } from "./fixtures/rust-seasonal-http.mjs";

function observedAfterWriter(read) {
  try { return read(); }
  catch (error) {
    // The Rust refresh can hold the SQLite lock during this bounded poll.
    // Retry only transient SQLite lock results; all other errors still fail.
    const primary = Number.isInteger(error?.errcode) ? error.errcode & 0xff : null;
    if (error?.code === "ERR_SQLITE_ERROR" && (primary === 5 || primary === 6)) return false;
    throw error;
  }
}

registerHooks({resolve(specifier,context,nextResolve) {
  try {return nextResolve(specifier,context);}
  catch(error) {
    if(specifier.startsWith(".")&&!/\.[cm]?[jt]sx?$/.test(specifier)) return nextResolve(specifier+".ts",context);
    throw error;
  }
}});

test("native Arena player profile preserves the public mode-specific contract", {timeout:30000}, async(t)=>{
  const f=await createArenaSeasonalFixture("native-arena-profile-");
  const apps=[];
  t.after(async()=>{
    try {
      const results=await Promise.allSettled(apps.map(app=>app.stop()));
      const failed=results.find(result=>result.status==="rejected");
      if(failed)throw failed.reason;
    }finally{f.close();removeClosedFixture(t,f.directory);}
  });
  const { getArenaProfile, getArenaProfileRisk, getStoredArenaProfileRisk }=await import("../lib/arena/service.ts");
  const { rateArena }=await import("../lib/arena/ts-rating.ts");
  const { arenaTsReference }=await import("../lib/arena/ts-rating-reference.ts");
  const now=Date.now(), savedAid=8100, legacyAid=8101, noMatchesAid=8104;
  f.seedPlayers([{aid:savedAid,nickname:"Saved Arena"},{aid:legacyAid,nickname:"Legacy Arena",
    stats_json:JSON.stringify({nickname:"Legacy Arena",profileUpdatedAt:now-6000,kdRatio:0})},
    {aid:noMatchesAid,nickname:"No matches"}],now-5000,"arena");
  for(const mode of ARENA_TEST_MODES) {
    f.seedArena([{aid:savedAid,arena_mode:mode,hours:125,games_count:mode==="overall"||mode==="teamFight"?52:0,
      upstream_version:now-5000,raw_json:JSON.stringify({normalized:{source:"upstream"}})},
      {aid:noMatchesAid,arena_mode:mode,hours:50,games_count:0,upstream_version:now-6000}]);
  }
  f.playersDb.exec("UPDATE arena_mode_stats SET arena_wins=24,arena_losses=27,kills=105,deaths=99,damage_dealt=5600 "+
    "WHERE aid=8100 AND arena_mode='teamFight'");
  const notNode={};
  if(process.platform!=="win32"){
    const nice=["/usr/bin/nice","/bin/nice"].find(existsSync);
    assert.ok(nice);
    const bin=join(f.directory,"only-nice");
    mkdirSync(bin);
    symlinkSync(nice,join(bin,"nice"));
    notNode.PATH=bin;
  }
  async function start(extra={}) {
    const app=await startRustBackend({...notNode,RUST_COHORT_BIN:rustCohortBinary(),
      TRUSTED_IP_HEADER:"x-test-ip",RUST_ARENA_PROFILE_API_ENABLED:"true",NODE_ENV:"production",...extra});
    apps.push(app);
    return app;
  }
  let ip=20;
  const get=async(app,query,headers={})=>{
    const reply=await fetch(app.base+"/api/player/profile?"+query,{headers:{"x-test-ip":"198.51.100."+ ++ip,...headers},
      signal:AbortSignal.timeout(6000)});
    return {status:reply.status,headers:reply.headers,data:await reply.json()};
  };
  const query=(aid,tail="")=>"mode=arena&aid="+aid+tail;
  const native=await start();
  await t.test("saved and legacy responses, risk freshness, rating, and rollout guard",async()=>{
    for(const aid of [savedAid,noMatchesAid]){
      const old=await getArenaProfile(aid);
      assert.ok(old);
      const risk=await getArenaProfileRisk(aid);
      const data=await get(native,query(aid));
      assert.equal(data.status,200,JSON.stringify(data.data));
      assert.equal(data.headers.get("cache-control"),"public, max-age=60, stale-while-revalidate=300");
      assert.match(data.headers.get("server-timing"),/total;dur=\d+/);
      const rated=rateArena(old,arenaTsReference);
      const tsRating=data.data.tsRating;
      function normalize(actual,expected,key){
        if(typeof expected==="number"&&["rating","kd_ratio","kills_per_match","win_rate","damage_per_match"].includes(key)){
          assert.ok(Math.abs(actual-expected)<1e-12);return expected;
        }
        if(expected&&typeof expected==="object")for(const [field,value] of Object.entries(expected))actual[field]=normalize(actual[field],value,field);
        return actual;
      }
      assert.deepEqual(normalize(tsRating,rated,""),rated);
      assert.deepEqual(data.data,{profile:null,arena:old,tsRating:rated,risk,
        identity:{aid,mode:"arena",cycleId:"persistent"},profileUpdatedAt:old.profileUpdatedAt,
        capture:{inserted:false,status:"stored"},freshness:{fetchedAt:old.fetchedAt,profileUpdatedAt:old.profileUpdatedAt}});
    }
    const legacy=await get(native,query(legacyAid));
    assert.equal(legacy.status,200);
    assert.equal(legacy.data.arenaStatus,"legacy_incomplete");
    assert.equal(legacy.data.arena,null);
    assert.equal(legacy.data.stats.nickname,"Legacy Arena");
    assert.equal(legacy.data.stats.kdRatio,0);
    const switched=await get(native,"mode=arena&aid="+encodeURIComponent("https://tarkov.dev/players/arena/"+savedAid+"?x=1"));
    assert.deepEqual(switched.data.identity,{aid:savedAid,mode:"arena",cycleId:"persistent"});
    assert.equal((await get(native,"mode=arena&aid=abc")).status,400);
    assert.equal((await get(native,query(savedAid,"&cycle=%20"))).status,400);
    assert.equal((await get(native,"mode=bogus&aid="+savedAid)).status,400);
    assert.equal((await get(native,"mode=pve&aid="+savedAid)).status,503);
    const disabled=await start({RUST_ARENA_PROFILE_API_ENABLED:"false"});
    assert.equal((await fetch(disabled.base+"/api/player/profile?"+query(savedAid))).status,404);
    f.playersDb.prepare("UPDATE arena_risk_evaluations SET risk_json=json_set(risk_json,'$.freshness.evaluatedAt',1) WHERE aid=?").run(savedAid);
    const stale=await get(native,query(savedAid));
    assert.equal(stale.data.risk,null);
    await waitForCondition(()=>observedAfterWriter(()=>f.playersDb.prepare("SELECT json_extract(risk_json,\'$.freshness.evaluatedAt\') AS seen FROM arena_risk_evaluations WHERE aid=?").get(savedAid).seen>now),
      "stale Arena risk repaired by the native worker");
    assert.ok((await getStoredArenaProfileRisk(savedAid)).freshness.evaluatedAt>now);
  });

  await t.test("explicit refresh waits, ordinary refresh does not, and cold requests coalesce",async(st)=>{
    if(process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return st.skip("debug native backend and controlled HTTP source required");
    let requested=[],policy="new";
    let release;
    const barrier=()=>new Promise(resolve=>{release=resolve;});
    let paused;
    const raw=(aid)=>({aid,updated:now+2000,info:{nickname:"New Arena",side:"Usec"},
      stat:{totalInGameTime:4200,arenaOverAllCounters:{
        UnrankedOverall:{Counters:{GamesCount:12,BestArp:2030}},
        UnrankedTeamFight:{Counters:{GamesCount:12,ArenaWins:6,Kills:30,Deaths:15,DamageDealt:100.5}},
      }},achievements:{}});
    const mirror=createServer(async(req,res)=>{
      const address=new URL(req.url,"http://127.0.0.1");
      const aid=Number(address.pathname.split("/").at(-1).split(".")[0]);
      requested.push([aid,address.search,req.headers.authorization,req.headers.cookie]);
      if(policy==="hold")await paused;
      if(policy==="offline"){res.writeHead(503).end();return;}
      if(policy==="missing"){res.writeHead(404).end();return;}
      sendProfile(req, res, raw(aid));
    });
    await new Promise((ok,reject)=>{mirror.once("error",reject);mirror.listen(0,"127.0.0.1",ok);});
    st.after(()=>{release?.();mirror.closeAllConnections();mirror.close();});
    const app=await start({NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+mirror.address().port});
    assert.equal((await get(app,query(legacyAid))).data.arenaStatus,"legacy_incomplete");
    assert.deepEqual(requested,[]);
    paused=barrier(); policy="hold";
    const pending=Array.from({length:6},()=>get(app,query(8102)));
    await waitForCondition(()=>requested.length>=1,"cold native profile reaches the fixture");
    assert.equal(requested.length,1);
    policy="new";release();
    const cold=await Promise.all(pending);
    assert.ok(cold.every(item=>item.status===200),JSON.stringify(cold.map(item=>item.data)));
    // A request reaching SQLite after the shared capture commits can legally
    // receive the same new card as a stored response, without upstream JSON.
    assert.ok(cold.some(item=>item.data.capture.status==="updated"));
    for(const item of cold) {
      assert.equal(item.data.arena.nickname,"New Arena");
      if(item.data.capture.status==="stored"){
        assert.equal(item.data.profile,null);
      }else{
        assert.equal(item.data.capture.status,"updated");
        assert.equal(item.data.profile.info.nickname,"New Arena");
      }
    }
    assert.deepEqual(requested.map(x=>x.slice(0,2)),[[8102,""]]);
    requested=[];policy="hold";paused=barrier();
    const immediate=await get(app,query(savedAid,"&refresh=1"));
    assert.equal(immediate.status,200);
    assert.equal(immediate.headers.get("cache-control"),"no-store");
    assert.equal(immediate.data.arena.nickname,"Saved Arena");
    assert.equal(immediate.data.profile,null);
    await waitForCondition(()=>requested.length===1,"background forced source request starts");
    const waiting=get(app,query(savedAid,"&refresh=1&wait=1"));
    policy="new";release();
    const explicit=await waiting;
    assert.equal(explicit.status,200);
    assert.equal(explicit.data.arena.nickname,"New Arena");
    assert.equal(explicit.data.capture.status,"updated");
    assert.ok(requested.every(x=>x[0]===savedAid&&/^\?v=\d+$/.test(x[1])&&x[2]===undefined&&x[3]===undefined));
    policy="offline";
    const degraded=await get(app,query(savedAid,"&refresh=1&wait=1"));
    assert.equal(degraded.status,200);
    assert.equal(degraded.data.capture.status,"refresh_failed");
    assert.equal(degraded.headers.get("cache-control"),"no-store");
    assert.equal((await get(app,query(8105))).status,503);
    policy="missing";
    const absent=await get(app,query(savedAid,"&refresh=1&wait=1"));
    assert.equal(absent.data.capture.status,"refresh_failed");
    assert.equal(absent.data.arena.nickname,"New Arena");
    const missing=await get(app,query(8105));
    assert.equal(missing.status,404);
    assert.equal(missing.data.code,"mode_profile_unavailable");
  });
});
