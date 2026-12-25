import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, truncateSync, writeFileSync } from "node:fs";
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

test("native replay resumes the legacy checkpoint and safely refreshes four profile modes",{
  skip:process.env.PVE_SYNC_HTTP_FIXTURE!=="1"&&"debug backend and controlled HTTP fixture required",
  timeout:30_000,
},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-profile-parser-refresh-"));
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
  const players=join(dir,"players.db"),progression=join(dir,"progression.db"),checkpoint=join(dir,"checkpoint.json"),lock=join(dir,"replay.lock");
  process.env.SQLITE_PATH=players;process.env.PROGRESSION_SQLITE_PATH=progression;process.env.BANS_SQLITE_PATH=join(dir,"bans.db");
  const { getStore }=await import("../lib/db.ts");
  const { createSqliteProgressionStore }=await import("../lib/progression-db.ts");
  const { upsertSqliteSeasonCycle }=await import("../lib/seasonal/storage.ts");
  const { initializeArenaSchema }=await import("../lib/arena/storage.ts");
  history=new DatabaseSync(progression);
  const ts=Math.floor(Date.now()/1000)*1000-60_000,started=ts-86_400_000,cycleId="native-replay-cycle";
  const arena=JSON.parse(readFileSync(new URL("./fixtures/arena-compare-profiles.json",import.meta.url),"utf8"))[0];
  const season=JSON.parse(readFileSync(new URL("./fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const regular=aid=>({ aid,updated:ts,info:{nickname:"Legacy fixture",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},skills:{Common:[{Id:"skill",Progress:1,LastAccess:1763154000}]},achievements:{x:12}});
  const paths=[];
  let hold=false,misidentify=false,onHold;
  server=createServer((req,res)=>{
    const address=new URL(req.url,"http://127.0.0.1");
    assert.equal(req.method,"GET");
    assert.equal(req.headers.authorization,undefined);
    paths.push(address.pathname);
    if(address.pathname==="/regular/items") return res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:1000}]}}));
    if(address.pathname==="/pve/updated.json") return res.end(JSON.stringify({972:ts}));
    if(address.pathname==="/profile/976.json"&&hold){onHold();return;}
    const entries={
      "/profile/971.json":regular(971),"/pve/972.json":regular(972),
      "/arena/973.json":{...arena,aid:973,updated:ts},
      "/pvp-season/974.json":{...season,aid:974,updated:ts,skills:{Common:[]},achievements:{}},
      "/profile/976.json":regular(misidentify?977:976),
    };
    if(!(address.pathname in entries))return res.writeHead(404).end();
    res.end(JSON.stringify(entries[address.pathname]));
  });
  assert.ok(await getStore("regular"));
  current=new DatabaseSync(players);initializeArenaSchema(current);createSqliteProgressionStore(history);
  upsertSqliteSeasonCycle(history,{cycleId,mode:"seasonal",startsAt:started,endsAt:null,enabled:true,upstreamContract:"direct_profile"});
  const put=current.prepare("INSERT INTO players(aid,nickname,side,profile_updated_at,fetched_at) VALUES(?,'Old fixture','USEC',?,?)");
  put.run(971,ts,ts);put.run(975,ts,ts);
  const mode=current.prepare("INSERT INTO mode_players(mode,aid,nickname,side,profile_updated_at,fetched_at,stats_json) VALUES(?,?,'Old fixture','USEC',?,?,'{}')");
  mode.run("pve",972,0,ts);mode.run("arena",973,ts,ts);
  history.prepare("INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,"+
    "experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at) "+
    "VALUES('seasonal',?,974,'Old fixture',?,?,1,1,1,1,1,1,1,?,?)").run(cycleId,ts,ts,ts,ts);
  const legacy={version:1,nextMode:"regular",modes:{regular:{attempted:7,completed:6,skipped:1,lastAid:970}},
    skipped:{["regular:persistent:975:"+ts+":parser-2"]:{outcome:"not_found",at:ts}}};
  writeFileSync(checkpoint,JSON.stringify(legacy));
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  const env={PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
    LEADERBOARD_WARMUP_MAX_PROFILES:"2",LEADERBOARD_WARMUP_MAX_RUN_MS:"10000",LEADERBOARD_WARMUP_MAX_RETRIES:"0",
    AVERAGE_PUBLICATIONS_ENABLED:"false",
    SEASONAL_CYCLE_ID:cycleId,SEASONAL_STARTS_AT:String(started),SEASONAL_ENABLED:"true",
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",
    SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json"};
  const args=["refresh-profile-parser-debt",players,progression,checkpoint,lock];
  const run=(override={})=>exec(rustBackendBinary(),args,{env:{...env,...override},timeout:15_000,encoding:"utf8"})
    .then(({stdout})=>JSON.parse(stdout));
  const stored=()=>JSON.parse(readFileSync(checkpoint,"utf8"));
  writeFileSync(lock,"another process");
  await assert.rejects(run(),/lock is already held/);
  assert.deepEqual(stored(),legacy);
  rmSync(lock);
  assert.equal((await run()).processed,2);
  assert.equal(stored().modes.regular.completed,7);
  assert.equal(stored().modes.pve.completed,1);
  assert.equal(stored().nextMode,"arena");
  assert.deepEqual(stored().skipped,legacy.skipped);
  assert.equal(existsSync(lock),false);
  assert.equal((await run()).processed,2);
  assert.equal(stored().modes.arena.completed,1);
  assert.equal(stored().modes["pvp-season"].completed,1);
  assert.deepEqual(paths.filter(path=>path.endsWith(".json")),
    ["/profile/971.json","/pve/updated.json","/pve/972.json","/arena/973.json","/pvp-season/974.json"]);
  assert.equal((await run({PROFILE_QUEUE_DEADLINE_MS:String(Date.now()-1000)})).bounded,true);
  const beforeSignal=stored();
  put.run(976,ts,ts);
  hold=true;
  const pending=new Promise(resolve=>{onHold=resolve;});
  const child=spawn(rustBackendBinary(),args,{env,stdio:["ignore","pipe","pipe"]});
  let stdout="",stderr="";
  child.stdout.setEncoding("utf8").on("data",chunk=>{stdout+=chunk;});
  child.stderr.setEncoding("utf8").on("data",chunk=>{stderr+=chunk;});
  const closed=new Promise(resolve=>child.once("close",resolve));
  try {
    await Promise.race([pending,closed.then(code=>assert.fail(`early exit ${code}: ${stderr}`))]);
    child.kill("SIGTERM");
    assert.equal(await closed,143);
    assert.equal(JSON.parse(stdout).stopped,true);
    assert.equal(stored().modes.regular.completed,beforeSignal.modes.regular.completed);
    assert.equal(existsSync(lock),false);
  } finally {
    if(child.exitCode==null && child.signalCode==null){
      const stopped=once(child,"close",{signal:AbortSignal.timeout(10_000)});
      child.kill("SIGKILL");
      await stopped;
    }
  }
  hold=false;misidentify=true;
  await assert.rejects(run(),error=>error.code===1&&JSON.parse(error.stdout).failed===true);
  assert.equal(stored().modes.regular.lastAid,976);
  assert.equal(stored().modes.regular.lastError,"native parser capture failed");
  assert.equal(stored().modes.regular.completed,beforeSignal.modes.regular.completed);
  assert.equal(stored().nextMode,"pve");
  assert.equal(existsSync(lock),false);
  writeFileSync(checkpoint,"damaged state");
  await assert.rejects(run(),/native parser refresh failed/);
  assert.equal(readFileSync(checkpoint,"utf8"),"damaged state");
  assert.equal(existsSync(lock),false);
});

// No external HTTP or live credentials. Even the release binary can run this fixture.
test("Night reuses private staged feeds across collectors and later PvE parser replay", async t => {
  const dir = mkdtempSync(join(tmpdir(), "night-staged-"));
  const stage = join(dir, "stage"), spool = join(dir, "spool");
  mkdirSync(stage); mkdirSync(spool);
  const players = join(dir, "players.db"), history = join(dir, "history.db");
  let db, snapshots;
  t.after(() => {
    try { db?.close(); } finally {
      try { snapshots?.close(); } finally { removeClosedFixture(t,dir); }
    }
  });
  // getStore caches an open handle for this process's lifetime. Initialize in a child
  // so Windows, like Linux, releases every handle before fixture deletion.
  await exec(process.execPath, ["--experimental-strip-types", "--experimental-sqlite",
    "--experimental-loader", "./scripts/ts-alias-loader.mjs", "--input-type=module",
    "-e", 'await (await import("./lib/db.ts")).getStore("regular")'], {
    env:{...process.env, SQLITE_PATH:players, PROGRESSION_SQLITE_PATH:history, BANS_SQLITE_PATH:join(dir,"bans.db")}
  });
  const { createSqliteProgressionStore } = await import("../lib/progression-db.ts");
  db = new DatabaseSync(players); snapshots = new DatabaseSync(history);
  createSqliteProgressionStore(snapshots);
  // A missing TMPDIR makes a second consumer spool impossible, deterministically.
  const env = {PATH:"", TMPDIR:join(dir,"no-spool-dir"), TEMP:join(dir,"no-spool-dir"), TMP:join(dir,"no-spool-dir"),
    TARKOVSTATS_NIGHT_RANGES:stage, TARKOVSTATS_NIGHT_SCOPE:"offseason",
    SEASONAL_ENABLED:"false", TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY:"disabled",
    ARENA_PROFILE_SYNC_MAX_RETRIES:"0", LEADERBOARD_WARMUP_MAX_RETRIES:"0"};
  const cli = async (args, opts={}, input) => {
    const task = exec(rustBackendBinary(),args,{env:{...env,...opts},timeout:10_000});
    if (input !== undefined) task.child.stdin.end(input);
    return JSON.parse((await task).stdout);
  };
  const path = mode => join(stage,mode==="regular" ? "profile" : mode);
  const put = (mode, body, tag) => {
    writeFileSync(path(mode),body); writeFileSync(path(mode)+".etag",tag);
  };
  const args = mode => [`reconcile-${mode}-profile-feed`, players, ...(mode==="arena" ? [] : [history])];
  const rows = mode => db.prepare(`SELECT aid,feed_updated_at,status,attempts FROM ${mode}_profile_sync_queue ORDER BY aid`).all().map(row=>Object.values(row));
  const meta = (mode,key) => db.prepare(`SELECT value FROM ${mode}_profile_sync_meta WHERE key=?`).get(key)?.value;
  const ts = Math.floor(Date.now()/1000)*1000-60_000;
  const valid = JSON.stringify({41:ts});
  for (const mode of ["regular","pve","arena"]) {
    put(mode,valid,'"v1"');
    const first = await cli(args(mode));
    assert.deepEqual([first.feedHttpStatus,first.sourceEntries,first.queuedVersions], [200,1,1], mode);
    const queued = [[41,ts,"pending",0]];
    assert.deepEqual(rows(mode),queued);
    for (let n=0;n<2;n++) {
      const repeat = await cli(args(mode));
      assert.equal(repeat.feedHttpStatus,304);
      assert.equal(repeat.queuedVersions,0);
      assert.deepEqual(rows(mode),queued);
    }
    assert.equal(readFileSync(path(mode),"utf8"),valid);
    assert.equal(readFileSync(path(mode)+".etag","utf8"),'"v1"');
    if (mode==="arena") db.prepare("INSERT INTO arena_player_index VALUES('arena',75,'Index','index',?)").run(ts);
    put(mode,`{"42":${ts+1000}} trailing`, '"invalid"');
    if (mode==="arena") {
      const fallback = await cli(args(mode));
      assert.equal(fallback.feedError,"Arena feed malformed");
      assert.deepEqual(rows(mode),[...queued,[75,1,"pending",0]]); // local index reconciliation survives
    } else {
      await assert.rejects(cli(args(mode)),/invalid .* feed/i);
      assert.deepEqual(rows(mode),queued);
    }
    assert.equal(meta(mode,"feed_etag"),'"v1"');
    assert.equal(Number(meta(mode,"feed_watermark")),ts);
    assert.equal(readFileSync(path(mode)+".etag","utf8"),'"invalid"');
    assert.match(readFileSync(path(mode),"utf8"),/trailing$/);
    put(mode,valid,'"v2"');
    assert.equal((await cli(args(mode))).feedHttpStatus,200);
  }

  // This tracked, old-parser PvE row has no known version: replay must reopen the feed.
  // Its AID is absent from the source, so no actual profile request is eligible.
  db.prepare("INSERT INTO mode_players(mode,aid,nickname,side,profile_updated_at,fetched_at,stats_json) VALUES('pve',88,'fixture','USEC',0,?,'{}')").run(ts);
  const replay = ["refresh-profile-parser-debt",players,history,join(dir,"checkpoint"),join(dir,"lock")];
  const clean = await cli(replay);
  assert.deepEqual([clean.failed,clean.stopped,clean.processed], [false,false,0]);
  assert.equal(readFileSync(path("pve"),"utf8"),valid);
  put("pve","{} truncated",'"v2"');
  await assert.rejects(cli(replay), e=>e.code===1 && JSON.parse(e.stdout).failed===true);

  put("pve","{}",'"big"');
  truncateSync(path("pve"),128*1024*1024+1); // sparse non-network fixture
  await assert.rejects(cli(args("pve")),/invalid staged feed size/);
  assert.equal(meta("pve","feed_etag"),'"v2"');
  put("pve","{}","bad\nheader");
  await assert.rejects(cli(args("pve")),/invalid staged tag/);

  // Ordinary stdin owns its temporary file, both when parsing succeeds and fails.
  const opts={TMPDIR:spool,TEMP:spool,TMP:spool};
  assert.equal((await cli([...args("pve"),"--from-stdin"],opts,"{}")).feedHttpStatus,200);
  assert.deepEqual(readdirSync(spool),[]);
  await assert.rejects(cli([...args("pve"),"--from-stdin"],opts,"{} bad"),/invalid .* feed/i);
  assert.deepEqual(readdirSync(spool),[]);
});
