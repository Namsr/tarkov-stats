import assert from "node:assert/strict";
import {spawnSync} from "node:child_process";
import {createServer, request} from "node:http";
import {mkdirSync, symlinkSync, realpathSync, rmSync, readFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {basename, dirname, join, resolve} from "node:path";
import {pathToFileURL} from "node:url";
import {DatabaseSync} from "node:sqlite";
import {test} from "node:test";

const fixtureUrl = name => pathToFileURL(resolve("tests/fixtures", name)).href;
const {createArenaSeasonalFixture} = await import(fixtureUrl("rust-arena-seasonal-data.mjs"));
const {startRustBackend, rustBackendBinary} = await import(fixtureUrl("rust-seasonal-http.mjs"));
const {encodeStorageJson} = await import(pathToFileURL(resolve("lib/storage-json.ts")).href);

test("real hosted Chrome displays the PvP card", {timeout: 90000}, async t => {
  const aid = 987654321;
  const deathless = 320000;
  const stamp = Date.now();
  const day = new Date(stamp).toISOString().slice(0,10);
  const source = await createArenaSeasonalFixture("rank-preview-synth-");
  const servers = [];
  let publicationReader;
  const path = realpathSync(source.directory);
  assert.equal(dirname(path), realpathSync(tmpdir()));
  assert.ok(basename(path).startsWith("rank-preview-synth-"));
  t.after(async () => {
    for (const app of servers.reverse()) await app.stop();
    publicationReader?.close();
    source.close();
    rmSync(path, {recursive:true,force:true,maxRetries:4,retryDelay:25});
  });
  const dir = join(path,"only-nice");
  mkdirSync(dir);
  symlinkSync("/usr/bin/nice",join(dir,"nice"));
  const pub = join(path,"leaderboards.db");
  const db = new DatabaseSync(pub);
  db.exec("PRAGMA user_version=1");
  db.close();
  const modes = ["regular","pve"];
  const others = Array.from({length:75},(_,i)=>({aid:320000+i,
    nickname:"Synthetic comparison " + i, hours:95+i%12, pmc_raids:35+i%22,
    total_raids:45+i%24, pmc_killed_pmc:16+i%13, pmc_kd_ratio:0.6+i%17/10,last_played_at:stamp}));
  const known = {nickname:"Synthetic published player",side:"Usec",level:35,prestige:2,
    profileUpdatedAt:stamp,hoursPlayed:100,pmcRaids:40,pmcKilledPmc:33,pmcDeaths:14,
    pmcSurvived:26,totalKills:100,kdRatio:3.26,pmcKdRatio:2.35,pmcSurvivalRate:65,
    killsPerRaid:2.5,longestWinStreak:6,pvpStatsVersion:1,pvpStatsKnown:true};
  const puts = source.seasonalDb.prepare("INSERT INTO progression_snapshots "+
    "(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,stats_json,achievements) "+
    "VALUES(?,'persistent',?,?,?,?,?,?, '[]')");
  const saved = new Map(modes.map(mode=>[mode,encodeStorageJson({...known,nickname:"Synthetic saved " + mode})]));
  const restore = mode => puts.run(mode,aid,stamp,stamp,stamp,day,saved.get(mode));
  for (const mode of modes) {
    source.seedPlayers([...others,{aid,nickname:known.nickname,hours:100,pmc_raids:40,
      total_raids:45,pmc_killed_pmc:33,fetched_at:stamp,profile_updated_at:stamp,last_played_at:stamp,
      stats_json: mode==="pve" ? encodeStorageJson({...known,nickname:"Synthetic saved PvE fallback"}) : "{}"}],stamp,mode);
    const sourceUpdate=mode==="regular" ? "UPDATE players SET pmc_deaths=12+(aid%13)" : "UPDATE mode_players SET pmc_deaths=12+(aid%13) WHERE mode='pve'";
    const filled=source.playersDb.prepare(sourceUpdate).run();
    assert.equal(filled.changes,76,mode+" fixture rank source rows");
    if (mode==="regular") {
      assert.equal(source.playersDb.prepare("UPDATE players SET pmc_deaths=0 WHERE aid=?").run(deathless).changes,1);
    }
    restore(mode);
    const run=spawnSync(rustBackendBinary(),["refresh-leaderboard-standard",mode,
      join(path,"players.db"),pub,"0","6"],{env:{PATH:""},encoding:"utf8",timeout:20_000});
    assert.equal(run.status,0,mode+" fixture rank publication");
    const result=JSON.parse(run.stdout);
    assert.ok(result.generation>0,mode+" fixture generation exists");
  }
  publicationReader=new DatabaseSync(pub,{readOnly:true});
  const snapshot=()=>publicationReader.prepare("SELECT scope,generation,generated_at FROM leaderboard_current ORDER BY scope").all();
  const before=snapshot();
  assert.equal(before.length,2);
  const versions=new Map(before.map(row=>[row.scope,row]));
  const start = async (label,extra={})=>{
    const app = await startRustBackend({
      PATH:dir, NODE_ENV:"production", LEADERBOARD_ENABLED:"true", LEADERBOARD_SQLITE_PATH:pub,
      LEADERBOARD_ACTIVITY_CUTOFF_MS:"0",LEADERBOARD_REGULAR_MINIMUM_RAIDS:"6",LEADERBOARD_PVE_MINIMUM_RAIDS:"6",
      AVERAGE_PUBLICATION_SQLITE_PATH:join(path,"averages-"+label+".db"),
      RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED:"true",
      RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED:"false",
      RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED:"true",
      ...extra,
    });
    servers.push(app);
    return app;
  };
  const get=async(app,resource,query)=>{
    assert.match(app.base,/^http:\/\/127[.]0[.]0[.]1:[0-9]+$/);
    const response=await fetch(app.base+resource+"?"+new URLSearchParams(query),{
      redirect:"error",signal:AbortSignal.timeout(6000),
    });
    const text=await response.text();
    return {code:response.status, body:text.length?JSON.parse(text):null, cache:response.headers.get("cache-control")};
  };
  const check=async(app, label, mode, want, reason, name=null)=>{
    const rank=await get(app,"/api/leaderboard",{mode,limit:"100"});
    assert.equal(rank.code,200,label+" published list");
    assert.equal(rank.body.meta.publicationStatus,"ready");
    assert.equal(rank.body.meta.generation,versions.get(mode).generation);
    assert.equal(rank.body.meta.generatedAt,versions.get(mode).generated_at);
    assert.ok(rank.body.meta.generatedAt>=stamp);
    assert.ok(rank.body.top.some(row=>row.aid===aid && row.nickname===known.nickname),label+" fixture identity on list");
    const card=await get(app,"/api/leaderboard/preview",{mode,aid:String(aid)});
    assert.equal(card.code,want,label);
    if(want===200){
      assert.equal(card.body.aid,aid); assert.equal(card.body.mode,mode);
      assert.equal(card.body.cycleId,null); assert.equal(card.body.arenaMode,null);
      assert.equal(card.body.nickname,name);
      assert.equal(card.cache,"private, max-age=60");
      assert.ok(card.body.metrics.length>0);
    }else if(reason==="unavailable"){
      assert.equal(card.body.error,"preview_unavailable");
      assert.equal(card.cache,"no-store");
    }else assert.equal(card.body,null,"the unmounted card route has no application response");
    assert.deepEqual(snapshot(),before,label+" reads did not change rank generations");
    console.log("CARD_WITNESS case="+label+" mode="+mode+" list=200/ready/same_generation card="+card.code);
  };
  const fullAid=320001;
  puts.run("regular",fullAid,stamp,stamp,stamp,day,
    encodeStorageJson({...known,nickname:"Synthetic comparison 1"}));
  assert.equal(source.seasonalDb.prepare("DELETE FROM progression_snapshots WHERE mode='regular' AND cycle_id='persistent' AND aid=?").run(aid).changes,1);
  const assets=process.env.TEST_LEADERBOARD_UI;
  const shell=process.env.TEST_ARENA_UI;
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  assert.equal(browser.hash, "9fcacbdef004dbf63d9db0d1cca649a580fc0e4289206648dfea4c9cba5e70fe");
  const active=await start("browser",{RUST_LEADERBOARD_SSR_ENABLED:"true",
    RUST_LEADERBOARD_UI_ASSETS:assets,RUST_UI_ASSETS:shell,ARENA_UI_UPSTREAM:"web:3000"});
  const bound = new URL(active.base);
  const localPages = /^\/(?:leaderboard|api\/leaderboard(?:\/preview)?|_rust\/arena\/[a-f0-9]{64}\/tarkov_ui(?:_bg\.wasm|\.css|\.js)|_rust\/client\/leaderboard\/[a-f0-9]{64}\/leaderboard\.js)$/;
  const fixture = createServer((incoming,outgoing)=>{
    const u = new URL(incoming.url, "http://127.0.0.1");
    if (u.origin!=="http://127.0.0.1" || !localPages.test(u.pathname) || !["GET","HEAD"].includes(incoming.method)) {
      outgoing.writeHead(404);outgoing.end();return;
    }
    const p = request({hostname:bound.hostname, port:bound.port, path:u.pathname+u.search, method:incoming.method,
      headers:{"accept-language":"ru","cookie":"lang=ru"},timeout:9000}, res=>{
      const csp = "connect-src 'self'; img-src 'self' data:; font-src 'self'; media-src 'self'; frame-src 'none'; form-action 'none'; object-src 'none'";
      const policies = res.headers["content-security-policy"];
      const h={...res.headers,"content-security-policy":policies?[policies,csp]:csp};
      outgoing.writeHead(res.statusCode,h); res.pipe(outgoing);
    });
    p.on("timeout",()=>p.destroy());
    p.on("error",()=>{if(!outgoing.headersSent)outgoing.writeHead(502);outgoing.end();});
    p.end();
  });
  await new Promise((ok,fail)=>{fixture.once("error",fail);fixture.listen(0,"127.0.0.1",ok);});
  const address=fixture.address();
  assert.equal(address.address,"127.0.0.1");
  try {
    const result=await new Promise((ok,fail)=>{
      const child=spawn(process.env.TEST_PYTHON,["-I",join(import.meta.dirname,"browser.py"),
        "http://127.0.0.1:"+address.port,browser.hash,String(aid),String(deathless),String(fullAid)],
        {env:process.env,timeout:65000,stdio:["ignore","pipe","ignore"]});
      let stdout="";
      child.stdout.on("data",b=>{stdout=(stdout+b).slice(-4096);});
      child.on("error",fail);
      child.on("close",status=>ok({status,stdout}));
    });
    const trace = result.stdout.split("\n").filter(line=>/^(?:CHROMIUM_SANDBOX_ATTESTED|GENUINE_PVP_CARD_BROWSER_PASS partial=2 deathless=1 full=1|PVP_CARD_BROWSER_HOLD [A-Za-z]+ [a-z-]+)$/.test(line));
    for (const line of trace) console.log(line);
    assert.equal(result.status,0);
    assert.deepEqual(trace,["CHROMIUM_SANDBOX_ATTESTED","GENUINE_PVP_CARD_BROWSER_PASS partial=2 deathless=1 full=1"]);
    assert.deepEqual(snapshot(),before);
  } finally {
    fixture.closeAllConnections();
    await new Promise(ok=>fixture.close(ok));
  }
});
