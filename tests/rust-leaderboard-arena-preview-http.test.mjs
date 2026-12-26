import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { registerHooks } from "node:module";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { createArenaSeasonalFixture, syntheticArenaRows } from "./fixtures/rust-arena-seasonal-data.mjs";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

// The legacy Seasonal store has extensionless relative imports; resolve them
// the same way its Next bundler does while exercising the exported handler.
registerHooks({resolve(specifier,context,next) {
  try { return next(specifier,context); }
  catch (error) {
    if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return next(specifier+".ts",context);
    throw error;
  }
}});
const { NextRequest } = await import("next/server");
const { GET } = await import("../app/api/leaderboard/preview/route.ts");
const { ARENA_MODE_KEYS } = await import("../types/arena.ts");
const { arenaTsReference } = await import("../lib/arena/ts-rating-reference.ts");
const { encodeStorageJson } = await import("../lib/storage-json.ts");
const { initializeLeaderboardSchema } = await import("../lib/leaderboard/publication.ts");

const endpoint="/api/leaderboard/preview";
function equal(actual,expected,query) {
  const clean=structuredClone(actual);
  for (const [i,metric] of expected.metrics?.entries()??[]) {
    for (const field of ["value","average"]) {
      if (typeof metric[field]!=="number") continue;
      assert.equal(typeof clean.metrics[i][field],"number",query);
      assert.ok(Math.abs(clean.metrics[i][field]-metric[field]) <= 1e-12 * Math.max(1,Math.abs(metric[field])),
        query+" "+metric.label+" "+field);
      clean.metrics[i][field]=metric[field];
    }
  }
  assert.deepEqual(clean,expected,query);
}

test("the native Arena calibration matches every legacy reference input", () => {
  const ref=JSON.parse(readFileSync(new URL("../rust/shared/arena_tsr_baselines.json",import.meta.url)));
  assert.equal(ref.version,arenaTsReference.version);
  for (const [mode,entries] of Object.entries(ref.modes)) {
    assert.equal(Object.keys(entries).length,4);
    for (const [key,fixture] of Object.entries(entries)) {
      const row=arenaTsReference.modes[mode].metrics[key];
      assert.deepEqual(fixture,[row.value,row.count]);
    }
  }
  assert.deepEqual(Object.keys(ref.modes).sort(),[...ARENA_MODE_KEYS].sort());
});

async function fixture(t) {
  const source = await createArenaSeasonalFixture("native-arena-hover-");
  const directory=source.directory;
  const workerPath=join(directory,"rust-only-path");
  mkdirSync(workerPath);
  if (process.platform !== "win32") {
    const nice = ["/usr/bin/nice","/bin/nice"].find(existsSync);
    assert.ok(nice,"the Rust worker starts with nice on Unix");
    symlinkSync(nice,join(workerPath,"nice"));
  }
  const previous = {...process.env};
  Object.assign(process.env,{
    LEADERBOARD_SQLITE_PATH:join(directory,"leaderboards.db"),LEADERBOARD_ENABLED:"true",
    ARENA_COHORT_BACKEND:"typescript",REGULAR_COHORT_BACKEND:"typescript",PVE_COHORT_BACKEND:"typescript",RUST_COHORT_BIN:rustCohortBinary(),NODE_ENV:"production",OBSERVABILITY_SAMPLE_RATE:"0",
    SEASONAL_CYCLE_ID:"fixture",SEASONAL_ENABLED:"true",SEASONAL_STARTS_AT:"1",SEASONAL_COLLECTION_SOURCE:"operator",
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
  });
  const pub=new DatabaseSync(process.env.LEADERBOARD_SQLITE_PATH);
  initializeLeaderboardSchema(pub);
  const servers=[];
  t.after(async()=>{
    for (const s of servers.reverse()) await s.stop();
    pub.close(); source.close();
    for (const key of ["LEADERBOARD_SQLITE_PATH","LEADERBOARD_ENABLED","ARENA_COHORT_BACKEND","REGULAR_COHORT_BACKEND","PVE_COHORT_BACKEND","RUST_COHORT_BIN","NODE_ENV",
      "OBSERVABILITY_SAMPLE_RATE","SEASONAL_CYCLE_ID","SEASONAL_ENABLED","SEASONAL_STARTS_AT","SEASONAL_COLLECTION_SOURCE",
      "SEASONAL_UPSTREAM_CONTRACT"]) {
      if (previous[key]===undefined) delete process.env[key]; else process.env[key]=previous[key];
    }
    try { rmSync(directory,{recursive:true,force:true}); } catch { /* cached SQLite handles can retain files on Windows */ }
  });
  for (const mode of [...ARENA_MODE_KEYS,"overall"]) source.seedArena(
    [...syntheticArenaRows(100,{arenaMode:mode}), ...[500,501,502,503,504,505].flatMap(aid=>
      aid===505&&mode==="teamFight"?[]:[{aid,arena_mode:mode,hours:mode==="overall"?110:100,
        games_count:aid===500?98:aid===501?25:aid===502||aid===503?0:aid===504?10000:95,
        kd_ratio:1.75,win_rate:65,headshot_rate:31,kills_per_match:17,damage_per_match:2400,upstream_version:555}])],
  );
  for (const [aid,extra] of [
    [500,"kills=175,deaths=100,arena_wins=65,arena_losses=24,damage_dealt=270000"],
    [501,"kills=45,deaths=28,arena_wins=15,arena_losses=10,damage_dealt=65000"],
    [502,"kills=NULL,deaths=NULL,arena_wins=NULL,arena_losses=NULL,damage_dealt=NULL"],
    [503,"kills=NULL,deaths=NULL,arena_wins=NULL,arena_losses=NULL,damage_dealt=NULL,assists=1"],
    [504,"kills=12000,deaths=8000,arena_wins=6500,arena_losses=3500,damage_dealt=25800000"],
  ]) source.playersDb.exec("UPDATE arena_mode_stats SET best_arp=2350,"+extra+" WHERE aid="+aid);
  source.seedPlayers([500,501,502,503,504,505].map(aid=>({aid,nickname:"Fixture "+aid})),Date.now(),"arena");
  const start=async (extra={})=>{
    const app=await startRustBackend({PATH:workerPath,RUST_COHORT_BIN:rustCohortBinary(),
      AVERAGE_PUBLICATION_SQLITE_PATH:join(directory,"preview-native.db"),
      RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED:"true",RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED:"true",RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED:"true",...extra});
    servers.push(app);
    return app;
  };
  const old=await startTsGetAdapter(GET,NextRequest);
  servers.push(old);
  const app=await start();
  const get=(server,query,headers={})=>fetch(server.base+endpoint+"?"+query,{headers,signal:AbortSignal.timeout(15000)});
  async function compare(query,status=200,headers={}) {
    const [rust,legacy]=await Promise.all([get(app,query,headers),get(old,query,headers)]);
    assert.equal(legacy.status,status,query);
    assert.equal(rust.status,status,query);
    assert.equal(rust.headers.get("cache-control"),legacy.headers.get("cache-control"),query);
    const actual=await rust.json();
    equal(actual,await legacy.json(),query);
    return actual;
  }
  return { app,old,get,compare,start,source,directory };
}

test("Axum cards match the published hover contract across every game mode", async t => {
  const f=await fixture(t);
  for (const mode of ARENA_MODE_KEYS) {
    for (const aid of [500,501,502,503,504]) {
      const card=await f.compare("mode=arena&aid="+aid+"&arenaMode="+mode);
      assert.equal(card.nickname,"Fixture "+aid);
      assert.equal(card.bestArp,2350);
      assert.equal(card.metrics.at(-1).note,aid===501?"arena.tsr.provisional":aid===502?
        "arena.tsr.reason.no_matches":aid===503?"arena.tsr.reason.inconsistent_results":"leaderboard.preview.ratingBaseline");
      if (aid===504) assert.ok(card.metrics.slice(0,5).some(metric=>metric.average!==null),"population comparison retained");
    }
  }
  await f.compare("mode=arena&aid=505",404); // requires all five published mode rows
  await f.compare("mode=arena&aid=98765",404);
  f.source.playersDb.exec("INSERT INTO excluded_players(aid, reason, created_at) VALUES(500, 'fixture', 1)");
  await f.compare("mode=arena&aid=500",404); // must not use a previous profile result
  await f.compare("mode=arena&aid=500&cycle=fixture",400);
  const disabled=await f.start({RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED:"false",RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED:"false",RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED:"false"});
  assert.equal((await f.get(disabled,"mode=arena&aid=501")).status,404);


  await t.test("Seasonal preview keeps exact PMC counters, the selected cycle, and preserved snapshots in Rust", async () => {
    const headers={"x-real-ip":"192.0.2.31"};
    const compare=(query,status=200)=>f.compare(query,status,headers);
    const stamp=Date.parse("2026-07-12T12:00:00Z");
    f.source.seedSeasonal([
      ...Array.from({length:100},(_,i)=>({aid:7010+i,cycle_id:"fixture",nickname:"Season peer",
        profile_updated_at:stamp,lifetime_pvp_hours:90+(i%20),pmc_raids:35+(i%12),pmc_killed_pmc:16+(i%8)})),
      {aid:700,cycle_id:"fixture",nickname:"Exact Season",profile_updated_at:stamp,pmc_raids:37,pmc_killed_pmc:0,pmc_deaths:0},
      {aid:701,cycle_id:"fixture",nickname:"Legacy Season",profile_updated_at:stamp,lifetime_pvp_hours:10000,pmc_raids:1000,pmc_killed_pmc:66,pvp_stats_version:0},
      {aid:702,cycle_id:"fixture",nickname:"No Snapshot",profile_updated_at:stamp,lifetime_pvp_hours:95,pmc_raids:38,pmc_killed_pmc:28},
      {aid:703,cycle_id:"different",nickname:"Wrong Cycle",profile_updated_at:stamp,pmc_raids:35},
    ]);
    const snapshot=f.source.seasonalDb.prepare(`INSERT INTO progression_snapshots
      (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,side,prestige,level,total_raids,
       pmc_raids,survived,deaths,total_kills,longest_win_streak,achievements)
      VALUES('seasonal','fixture',?,?,?,?,?,'Usec',4,37,42,37,28,14,168,7,'[]')`);
    for (const aid of [700,701]) snapshot.run(aid,stamp,stamp,stamp,"2026-07-12");

    const query="mode=pvp-season&cycle=fixture";
    const exact=await compare(query+"&aid=700");
    assert.equal(exact.nickname,"Exact Season");
    assert.equal(exact.prestige,4);
    assert.equal(exact.level,37);
    assert.equal(exact.totals[1].value,0);
    assert.equal(exact.metrics[0].value,0);
    assert.equal(exact.metrics[2].percent,true);
    assert.ok(exact.metrics.some(metric=>metric.average!==null));
    const legacy=await compare(query+"&aid=701");
    assert.equal(legacy.metrics[0].value,null);
    assert.equal(legacy.totals[1].value,null);
    const noSnapshot=await compare(query+"&aid=702");
    assert.equal(noSnapshot.level,null);
    assert.equal(noSnapshot.metrics[0].value,28/50);
    await compare(query+"&aid=703",404);
    // seedSeasonal registers every fixture cycle as enabled. A disabled
    // cycle must stay unavailable; an enabled older one is a real archive.
    f.source.seasonalDb.exec("UPDATE season_cycles SET enabled=0 WHERE cycle_id='different'");
    await compare("mode=pvp-season&cycle=different&aid=703",400);
    f.source.seasonalDb.exec("UPDATE season_cycles SET enabled=1, ends_at=999 WHERE cycle_id='different'");
    f.source.seasonalDb.exec("UPDATE player_profiles SET nickname='Stored archive', profile_updated_at=500 WHERE mode='seasonal' AND cycle_id='different' AND aid=703");
    // The Rust archive catalog is intentionally loaded at HTTP service startup.
    const archiveApp=await f.start();
    const archiveQuery="mode=pvp-season&cycle=different&aid=703";
    const [rustArchive,tsArchive]=await Promise.all([f.get(archiveApp,archiveQuery,headers),f.get(f.old,archiveQuery,headers)]);
    assert.equal(rustArchive.status,200);
    assert.equal(tsArchive.status,200);
    const archive=await rustArchive.json();
    equal(archive,await tsArchive.json(),archiveQuery);
    assert.equal(archive.nickname,"Stored archive");
    await archiveApp.stop();
    f.source.seasonalDb.exec("UPDATE player_profiles SET confirmed_banned=1 WHERE mode='seasonal' AND cycle_id='fixture' AND aid=702");
    await compare(query+"&aid=702",404);
    f.source.playersDb.exec("INSERT INTO excluded_players (aid,reason,created_at) VALUES(700,'fixture',1)");
    await compare(query+"&aid=700",404);
    const seasonalDisabled=await f.start({RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED:"false"});
    assert.equal((await f.get(seasonalDisabled,query+"&aid=701",headers)).status,503);
  });


  await t.test("Regular and PvE use preserved snapshots, with PvE's stored profile as its only alternate source", async () => {
    const headers={"x-real-ip":"192.0.2.32"};
    const compare=(query,status=200)=>f.compare(query,status,headers);
    const stamp=Date.parse("2026-07-14T12:00:00Z");
    const insert=f.source.seasonalDb.prepare(`INSERT INTO progression_snapshots
      (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,stats_json,achievements)
      VALUES(?,'persistent',?,?,?,?,'2026-07-14',?,'[]')`);
    const data={side:"Usec",level:35,prestige:2,profileUpdatedAt:stamp,hoursPlayed:100,pmcRaids:40,
      pmcKilledPmc:33,pmcDeaths:14,pmcSurvived:26,totalKills:100,kdRatio:3.26,pmcKdRatio:2.35,
      pmcSurvivalRate:65,killsPerRaid:2.5,longestWinStreak:6,pvpStatsVersion:1,pvpStatsKnown:true,pad:"synthetic".repeat(900)};
    const row=(mode,aid,nickname,stats)=>{
      const raw=encodeStorageJson({...data,...stats,nickname});
      assert.ok(raw.includes("__tarkovstats_storage"));
      insert.run(mode,aid,stamp,stamp,stamp,raw);
    };
    row("regular",800,"Regular latest good",{pmcKilledPmc:0,pmcKdRatio:0});
    row("pve",800,"PvE has a snapshot",{pmcKilledPmc:16,pmcKdRatio:1.142});
    insert.run("regular",800,stamp+1,stamp+1,stamp+1,"{bad");
    const peers=Array.from({length:100},(_,i)=>({aid:8200+i,nickname:"Persistent peer",
      hours:95+(i%11),pmc_raids:35+(i%12),total_raids:45+(i%15),pmc_killed_pmc:16+(i%12)}));
    for (const mode of ["regular","pve"]) f.source.seedPlayers(peers,Date.now(),mode);
    f.source.seedPlayers([{aid:801,nickname:"Only cross-section"}],stamp,"regular");
    f.source.seedPlayers([
      {aid:800,nickname:"Old PvE fallback",stats_json:encodeStorageJson({...data,nickname:"Old PvE fallback",pmcKilledPmc:99})},
      {aid:801,nickname:"PvE stored only",stats_json:encodeStorageJson({...data,nickname:"PvE stored only",pvpStatsVersion:0,pvpStatsKnown:false})},
      {aid:802,nickname:"Malformed fallback",stats_json:"{bad"},
    ],stamp,"pve");
    const regular=await compare("mode=regular&aid=800");
    assert.equal(regular.nickname,"Regular latest good");
    assert.equal(regular.totals[1].value,0);
    assert.ok(regular.metrics.some(metric=>metric.average!==null));
    await compare("mode=regular&aid=801",404);
    const pve=await compare("mode=pve&aid=800");
    assert.equal(pve.nickname,"PvE has a snapshot");
    assert.equal(pve.totals[1].value,16);
    const legacy=await compare("mode=pve&aid=801");
    assert.equal(legacy.nickname,"PvE stored only");
    assert.equal(legacy.metrics[0].value,null);
    assert.equal(legacy.metrics[4].value,null);
    assert.equal(legacy.totals[1].value,null);
    await compare("mode=pve&aid=802",404);
    f.source.playersDb.exec("INSERT INTO excluded_players (aid,reason,created_at) VALUES(800,'fixture',1)");
    await compare("mode=regular&aid=800",404);
    await compare("mode=pve&aid=800",404);
    const disabled=await f.start({RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED:"false"});
    assert.equal((await f.get(disabled,"mode=pve&aid=801",headers)).status,503);
  });

  await t.test("rate limits and explicit unavailable without Node", async () => {
    const missing=await f.start({AVERAGE_PUBLICATION_SQLITE_PATH:join(f.directory,"cold-no-worker.db"),
      RUST_COHORT_BIN:join(f.directory,"missing-worker")});
    assert.equal((await f.get(missing,"mode=arena&aid=501")).status,503);
    assert.equal((await f.get(f.app,"mode=regular&aid=500")).status,404);
    assert.equal((await f.get(f.app,"mode=pvp-season&cycle=wrong&aid=500")).status,400);
    const headers={"x-real-ip":"192.0.2.30"};
    for(let i=0;i<30;i++) assert.equal((await f.get(f.app,"mode=arena&aid=505",headers)).status,404);
    const blocked=await f.get(f.app,"mode=arena&aid=505",headers);
    assert.equal(blocked.status,429);
    assert.deepEqual(await blocked.json(),{error:"preview_rate_limited"});
  });
});
