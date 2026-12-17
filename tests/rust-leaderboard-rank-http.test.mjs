import assert from "node:assert/strict";
import { existsSync, mkdtempSync, renameSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import "./fixtures/rust-cohort-data.mjs";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

const { NextRequest } = await import("next/server");
const { GET: rank } = await import("../app/api/leaderboard/rank/route.ts");
const { GET: page } = await import("../app/api/leaderboard/route.ts");
const { leaderboardScope } = await import("../lib/leaderboard/config.ts");
const { materializeCandidate } = await import("../lib/leaderboard/materialize.ts");
const { openLeaderboardDatabase, publishLeaderboardScope } = await import("../lib/leaderboard/publication.ts");
const { leaderboardSourceRows } = await import("../lib/leaderboard/source.ts");
const { resetLeaderboardRuntimeForTests } = await import("../lib/leaderboard/runtime.ts");
const { nativeLeaderboardScore } = await import("../lib/leaderboard/native-score.ts");
const { storeArenaHistoryPayloadGroup } = await import("../lib/arena/history-payloads.ts");

const ARENA_MODES = ["blastGang", "lastHero", "teamFight", "checkpoint", "shootOutDuo"];
const ARENA_PERIODS = ["before-pve", "after-pve"];
const CUTOFF = 1796904000000;
const modes = ["regular", "pve", "pvp-season"];
const area = { regular: "players", pve: "mode_players", "pvp-season": "player_profiles" };
const formula = { killsWeight: 0.4, kdWeight: 0.3, killsPerMatchWeight: 0.3, smoothing: 20,
  referenceTotalKills: 500, referenceKillsPerMatch: 1.25, referenceDeathsPerMatch: 0.54 };
const wasm = process.env.LEADERBOARD_RUST_WASM_PATH ?? resolve("rust/leaderboard-wasm/target/wasm32-unknown-unknown/release/tarkov_leaderboard_wasm.wasm");
const canCompareFresh = existsSync(wasm);
const small = [1, 2, 3, 5, 6, 8, 18, 19, 20, 5500];
const endpoint = "/api/leaderboard/rank";

async function setup(t, withArena = false, portableRows = 20) {
  const dir = mkdtempSync(join(tmpdir(), "native-leaderboard-rank-"));
  const env = {
    PATH: "", SQLITE_PATH: join(dir, "players.db"), PROGRESSION_SQLITE_PATH: join(dir, "progression.db"),
    LEADERBOARD_SQLITE_PATH: join(dir, "leaderboards.db"), LEADERBOARD_ENABLED: "true",
    LEADERBOARD_RUST_WASM_PATH: wasm, LEADERBOARD_ACTIVITY_CUTOFF_MS: "100",
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "cycle-1", SEASONAL_STARTS_AT: "0.1",
    SEASONAL_ENDS_AT: "", SEASONAL_COLLECTION_SOURCE: "operator", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    LEADERBOARD_ARP_SEASON_ID: "fixture-season", LEADERBOARD_ARP_SEASON_CONFIRMED: "true", LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100",
  };
  const lookup = Object.fromEntries(Object.keys(env).map(key => [key, process.env[key]]));
  Object.assign(process.env, env);
  let native, oracle, board, players, progression;
  t.after(async () => {
    await native?.stop(); await oracle?.stop();
    resetLeaderboardRuntimeForTests();
    board?.close(); players?.close(); progression?.close();
    for (const [key,value] of Object.entries(lookup)) {
      if (value === undefined) delete process.env[key]; else process.env[key] = value;
    }
    try { rmSync(dir, { recursive: true, force: true }); } catch { /* cached handles may retain files on Windows */ }
  });
  players = new DatabaseSync(env.SQLITE_PATH);
  players.exec(`
    CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
    CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,profile_updated_at INTEGER,
      pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,hours REAL,
      last_played_at INTEGER,pvp_stats_known INTEGER,pvp_stats_version INTEGER,prestige INTEGER);
    CREATE TABLE mode_players(mode TEXT,aid INTEGER,nickname TEXT,profile_updated_at INTEGER,pmc_deaths INTEGER,
      pmc_raids INTEGER,hours REAL,pvp_stats_known INTEGER,stats_json TEXT,PRIMARY KEY(mode,aid));
    WITH RECURSIVE seq(aid) AS (VALUES(1) UNION ALL SELECT aid+1 FROM seq WHERE aid<${portableRows})
    INSERT INTO players SELECT aid,'Player '||aid,1,100+aid,8,CASE WHEN aid=19 THEN 3 ELSE 30 END,50,
      CASE WHEN aid=20 THEN 20 ELSE 150 END, 1,1,aid%3 FROM seq;
    INSERT INTO mode_players SELECT 'pve',aid,nickname,profile_updated_at,pmc_deaths,pmc_raids,hours,pvp_stats_known,
       json_object('pmcKilledPmc',pmc_killed_pmc,'lastPlayedAt',last_played_at,'pvpStatsVersion',pvp_stats_version)
      FROM players;
  `);
  progression = new DatabaseSync(env.PROGRESSION_SQLITE_PATH);
  progression.prepare("ATTACH DATABASE ? AS players_db").run(env.SQLITE_PATH);
  progression.exec(`
    CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
    CREATE TABLE player_profiles(mode TEXT, cycle_id TEXT, aid INTEGER, nickname TEXT,profile_updated_at INTEGER,
      pmc_killed_pmc INTEGER,pmc_deaths INTEGER,pmc_raids INTEGER,lifetime_pvp_hours REAL,leaderboard_activity_at INTEGER,
      pvp_stats_version INTEGER,pvp_stats_parser_version INTEGER,confirmed_banned INTEGER,
      PRIMARY KEY(mode,cycle_id,aid));
    CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,prestige INTEGER);
    INSERT INTO player_profiles SELECT 'seasonal','cycle-1',aid,nickname,profile_updated_at,pmc_killed_pmc,
      pmc_deaths,pmc_raids,hours,last_played_at,1,4,0 FROM players_db.players;
    INSERT INTO progression_snapshots SELECT aid,'seasonal','cycle-1',aid,profile_updated_at,prestige FROM players_db.players;
    INSERT INTO progression_snapshots VALUES(1001,'seasonal','cycle-1',1,1,7),(1002,'seasonal','wrong',1,999,11);
  `);
  if (withArena) prepareArena(players);
  board = await openLeaderboardDatabase();
  const configs = [
    ...modes.map(mode => leaderboardScope(mode,null)),
    ...(withArena ? ARENA_PERIODS.flatMap(period => ARENA_MODES.map(mode => leaderboardScope("arena",mode,period))) : []),
  ];
  for (const config of configs) {
    const { mode } = config;
    const candidates = [];
    for (const row of leaderboardSourceRows(mode === "pvp-season" ? progression : players,config)) {
      const nativeScore = canCompareFresh ? await nativeLeaderboardScore(row, config, formula) : undefined;
      candidates.push(materializeCandidate(row,{config,formula},nativeScore));
    }
    publishLeaderboardScope(board, config.scope, { formulaVersion:3, params:{...config,formula,
      backend:"rust",nativeScoreVersion:1,metricVersion:7},
      meta:{arenaTabs:mode==="arena"?ARENA_MODES.map(mode=>({mode,knownMatchProfiles:8})):null} },
      candidates.map(c=>c.member), candidates.flatMap(c=>c.orders), Date.now()-100, Date.now()-50);
  }
  native = await startRustBackend(env);
  oracle = await startTsGetAdapter(request => request.nextUrl.pathname.endsWith("/rank") ? rank(request) : page(request), NextRequest);
  const get = (base, query, options, path = endpoint) => fetch(base + path + (query ? "?" + query : ""),
    { signal: AbortSignal.timeout(6000), ...options });
  async function compare(query, status = 200, path = endpoint) {
    const [ts, rust] = await Promise.all([get(oracle.base,query,{},path),get(native.base,query,{},path)]);
    assert.equal(ts.status,status,query);
    assert.equal(rust.status,status,query);
    const body = await rust.json();
    assert.deepEqual(body, await ts.json(), query);
    for (const key of ["content-type","cache-control","retry-after"]) {
      assert.equal(rust.headers.get(key),ts.headers.get(key),query + " " + key);
    }
    return body;
  }
  return { players, progression, board, compare, sourcePath: env.SQLITE_PATH,
    comparePage: (q,s)=>compare(q,s,"/api/leaderboard"), getPage:q=>get(native.base,q,{},"/api/leaderboard"), get: (query, options) => get(native.base,query,options) };
}

test("personal rank in native HTTP matches the old route for stored rows and live exclusions", async t => {
  const f = await setup(t);
  for (const mode of modes) {
    for (const aid of small) {
      const response = await f.compare("mode="+mode+"&aid="+aid,aid===5500?404:200);
      if (aid===19) assert.equal(response.subject.status,"insufficient_sample");
      if (aid===20) assert.equal(response.subject.status,"inactive");
      if (aid===1 && mode==="pvp-season") assert.equal(response.subject.stats.prestige,7);
    }
  }
  for (const query of ["","aid=","aid=0","aid=01","aid=%2B1","aid=9007199254740992","aid=1&mode=bad",
    "aid=1&mode=pvp-season&cycle=wrong","aid=1&limit=501","aid=1&dir=bad","aid=1&sort=bad"]) {
    await f.compare(query,400);
  }
  f.players.exec("INSERT INTO excluded_players VALUES (18),(19)");
  f.progression.exec("INSERT INTO excluded_players VALUES (17),(18); UPDATE player_profiles SET confirmed_banned=1 WHERE aid=16");
  for (const mode of modes) {
    for (const aid of [1, 2, 16, 17, 18, 19]) {
      const row = await f.compare("mode="+mode+"&aid="+aid);
      if (aid>=18 || mode==="pvp-season" && aid>=16) {
        assert.equal(row.subject.status,"excluded");
        assert.equal(row.subject.nickname,"");
      }
    }
  }
  await f.compare("mode=regular&mode=pve&aid=1&aid=2");
  const arena = await f.get("mode=arena&aid=1");
  assert.equal(arena.status,503);
  assert.equal(arena.headers.get("retry-after"),"300");
});

test("Axum applies fresh personal ranks in all three modes without calling a worker or using an incompatible score", async t => {
  const f = await setup(t);
  const update = (mode, sql) => (mode==="pvp-season"?f.progression:f.players).exec(sql);
  for (const mode of modes) {
    const table = area[mode], query = "mode="+mode+"&aid=1";
    update(mode, mode==="pve"
      ? "UPDATE mode_players SET stats_json=json_set(stats_json,'$.pmcKilledPmc',1000),hours=750 WHERE aid=1"
      : "UPDATE "+ table +" SET pmc_killed_pmc=1000,"+(mode==="regular"?"hours":"lifetime_pvp_hours")+"=750 WHERE aid=1");
    const result = await f.get(query);
    assert.equal(result.status,200,query);
    const fresh = await result.json();
    assert.equal(fresh.subject.position,1,query);
    assert.equal(fresh.subject.stats.kills,1000,query);
    assert.equal(fresh.subject.nickname,"Player 1");
    if (canCompareFresh) await f.compare(query);
    // Drop out of the ranked list, removing the old place and increasing the live group count.
    update(mode,"UPDATE "+table+" SET pmc_raids=2 WHERE aid=1");
    const grouped = await f.get(query).then(r=>r.json());
    assert.equal(grouped.subject.status,"insufficient_sample");
    assert.equal(grouped.subject.groupStart,grouped.meta.rankedCount+1);
    assert.equal(grouped.meta.rankedCount,fresh.meta.rankedCount-1);
    assert.equal(grouped.meta.groupCount,fresh.meta.groupCount+1);
    if (canCompareFresh) await f.compare(query);
    update(mode, {
      regular: "INSERT INTO players SELECT 31,'New tied profile',profile_updated_at,pmc_killed_pmc,pmc_deaths,pmc_raids,hours,last_played_at,pvp_stats_known,pvp_stats_version,prestige FROM players WHERE aid=14",
      pve: "INSERT INTO mode_players SELECT mode,31,'New tied profile',profile_updated_at,pmc_deaths,pmc_raids,hours,pvp_stats_known,stats_json FROM mode_players WHERE aid=14",
      "pvp-season": "INSERT INTO player_profiles SELECT mode,cycle_id,31,'New tied profile',profile_updated_at,pmc_killed_pmc,pmc_deaths,pmc_raids,lifetime_pvp_hours,leaderboard_activity_at,pvp_stats_version,pvp_stats_parser_version,confirmed_banned FROM player_profiles WHERE aid=14",
    }[mode]);
    const tiedQuery = "mode="+mode+"&aid=31";
    const [existingTie, insertedTie] = await Promise.all([f.get("mode="+mode+"&aid=14"), f.get(tiedQuery)]);
    assert.equal(insertedTie.status,200);
    const [existing, inserted] = await Promise.all([existingTie.json(), insertedTie.json()]);
    assert.equal(inserted.subject.position,existing.subject.position + 1);
    assert.equal(inserted.subject.nickname,"New tied profile");
    if (canCompareFresh) await f.compare(tiedQuery);
    const scope = leaderboardScope(mode,null).scope;
    f.board.prepare("UPDATE leaderboard_generations SET params_json=json_remove(params_json,'$.nativeScoreVersion') WHERE scope=?").run(scope);
    await f.compare(query,503);
    await f.compare("mode="+mode+"&aid=2");
    // A rebuild can replace the scorer. Never lie about readiness while there is no publication.
    f.board.prepare("DELETE FROM leaderboard_current WHERE scope=?").run(scope);
    await f.compare(query,503);
  }
});

test("the native rank pool reopens a replaced source database instead of serving the former inode", {
  skip: process.platform === "win32" && "atomic SQLite inode replacement is a Linux server behavior",
}, async t => {
  const f = await setup(t);
  const query = "aid=1&mode=regular";
  assert.equal((await (await f.get(query)).json()).subject.nickname,"Player 1");
  const swap = f.sourcePath + ".replacement";
  f.players.prepare("VACUUM INTO ?").run(swap);
  const replacement = new DatabaseSync(swap);
  try { replacement.exec("UPDATE players SET nickname='After restore',hours=750 WHERE aid=1"); }
  finally { replacement.close(); }
  renameSync(swap,f.sourcePath);
  const response = await f.get(query);
  assert.equal(response.status,200);
  assert.equal((await response.json()).subject.nickname,"After restore");
});

function prepareArena(db) {
  db.exec(`
    CREATE TABLE arena_mode_stats(aid INTEGER NOT NULL,arena_mode TEXT NOT NULL,upstream_version INTEGER,
      parser_version INTEGER,fetched_at INTEGER,gameplay_activity_at INTEGER,games_count INTEGER,kills INTEGER,
      deaths INTEGER,hours REAL,best_arp REAL,current_arp REAL,raw_json TEXT,PRIMARY KEY(aid,arena_mode));
    CREATE TABLE arena_mode_stats_history AS SELECT * FROM arena_mode_stats WHERE 0;
  `);
  const current = db.prepare("INSERT INTO arena_mode_stats VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
  const history = db.prepare("INSERT INTO arena_mode_stats_history VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)");
  const [reference] = storeArenaHistoryPayloadGroup(db,[JSON.stringify({
    sourceCounters:{Counters:{Items:[{Key:["BestArp"],Value:1900}]}},padding:"test".repeat(900),
  })]);
  for (let aid=1;aid<=9;aid++) {
    db.prepare("INSERT INTO mode_players (mode,aid,nickname) VALUES('arena',?,?)").run(aid,"Arena "+aid);
    for (const mode of ["overall",...ARENA_MODES]) {
      const row = [aid,mode,2,5,CUTOFF+1000,150,30,110+aid,aid===5?0:8,50,1000+aid,1000+aid,"{}"];
      current.run(...row);
      if (aid===9 || (aid===8 && mode==="overall")) continue;
      const previous = [aid,mode,1,4,CUTOFF-100,150,20,90+aid,aid===5?0:6,40,
        aid===1?null:1200+aid,aid===1?null:1200+aid,aid===1?reference:"{}"];
      history.run(...previous);
      // A newer fetch of an older upstream version must not replace the real historical winner.
      if (aid===1) history.run(...previous.map((value,i)=>i===2?0:i===4?CUTOFF-2:i===7?30:value));
    }
  }
}

test("both Arena eras return exactly the previous route's ranks, metadata and archive-derived ARP", async t => {
  const f = await setup(t,true);
  for (const mode of ARENA_MODES) {
    for (const period of ARENA_PERIODS) {
      for (const aid of [1,2,3,5,7,8,9,10]) {
        const asked="mode=arena&arenaMode="+mode+"&arenaPeriod="+period+"&aid="+aid;
        const expected = aid===10 || period==="before-pve" && aid>=8 ?404:200;
        const row = await f.compare(asked,expected);
        if (row.subject && aid===1) {
          assert.equal(row.subject.stats.arp,period==="before-pve"?1900:1001);
          assert.equal(row.subject.stats.arpSource,period==="before-pve"?"best":"current");
          assert.equal(row.subject.stats.kills,period==="before-pve"?91:111);
        }
      }
    }
  }
  f.players.exec("INSERT INTO excluded_players(aid) VALUES (2),(5)");
  for (const period of ARENA_PERIODS) {
    const query="mode=arena&arenaMode=blastGang&arenaPeriod="+period;
    const excluded=await f.compare(query+"&aid=2");
    assert.equal(excluded.subject.status,"excluded");
    assert.equal(excluded.subject.nickname,"");
    const visible=await f.compare(query+"&aid=1");
    assert.ok(visible.meta.arenaTabs.every(tab=>tab.knownMatchProfiles===6));
  }
});

test("Arena scores and ARP tie-breakers can move independently of the frozen before-PvE snapshot", async t => {
  const f = await setup(t,true);
  const query = "mode=arena&arenaMode=blastGang&aid=1";
  f.players.exec("UPDATE arena_mode_stats SET current_arp=1006 WHERE aid=1 AND arena_mode='overall'");
  f.players.exec("UPDATE arena_mode_stats SET games_count=60 WHERE aid=1 AND arena_mode='blastGang'");
  const after = await f.get(query+"&arenaPeriod=after-pve");
  const before = await f.get(query+"&arenaPeriod=before-pve");
  assert.equal(after.status,200);
  assert.equal(before.status,200);
  const [live,covered]=await Promise.all([after.json(),before.json()]);
  assert.equal(live.subject.score,1006);
  assert.equal(live.subject.position,4); // 1009, 1008, 1007, then wins the tie at 1006 by match count.
  assert.equal(covered.subject.score,1900);
  assert.equal(covered.subject.stats.raidsOrMatches,20);
  if (canCompareFresh) await f.compare(query+"&arenaPeriod=after-pve");
  await f.compare(query+"&arenaPeriod=before-pve");
  f.players.exec("UPDATE arena_mode_stats SET deaths=NULL,kills=999 WHERE aid=1 AND arena_mode='lastHero'");
  const last = await f.get("mode=arena&arenaMode=lastHero&aid=1");
  assert.equal(last.status,200);
  const hero=await last.json();
  assert.equal(hero.subject.status,"ranked");
  assert.equal(hero.subject.score,999/30);
  assert.equal(hero.subject.stats.performanceScore,null);
  if (canCompareFresh) await f.compare("mode=arena&arenaMode=lastHero&aid=1");
  // A damaged history reference loses only its unverifiable ARP evidence.
  f.players.exec("UPDATE arena_history_payload_chunks SET payload=x'0102'");
  const broken=await f.get(query+"&arenaPeriod=before-pve");
  assert.equal(broken.status,200);
  assert.equal((await broken.json()).subject.status,"missing_metrics");
  if (canCompareFresh) await f.compare(query+"&arenaPeriod=before-pve");
});

const sorts = ["primary","score","kd","killsPerMatch","kills","hours"];
const directions = ["desc","asc"];
test("native personalized lists match old top, subject and around for all modes, sorts and directions", async t => {
  const f=await setup(t,true,150);
  const scopes=[
    ...modes.map(mode=>"mode="+mode),
    ...ARENA_PERIODS.flatMap(period=>ARENA_MODES.map(mode=>"mode=arena&arenaMode="+mode+"&arenaPeriod="+period)),
  ];
  f.players.exec("INSERT INTO excluded_players(aid) VALUES (2),(149)");
  f.progression.exec("INSERT INTO excluded_players(aid) VALUES (3),(148)");
  for (const scope of scopes) {
    for (const sort of sorts) {
      for (const direction of directions) {
        const base=scope+"&sort="+sort+"&dir="+direction+"&limit=7";
        const row=await f.comparePage(base+"&aid="+(scope.includes("mode=arena")?5:70));
        assert.equal(row.subject.selected,true);
        assert.equal(row.top.length,scope.includes("before-pve")?6:7);
        if (!scope.includes("mode=arena")) assert.equal(row.around.length,100);
        const banned=await f.comparePage(base+"&aid=2");
        assert.equal(banned.subject.status,"excluded");
        assert.equal(banned.around,null);
        assert.ok(banned.top.every(row=>row.aid!==2));
      }
    }
  }
  await f.comparePage("mode=regular&aid=9999",404);
  assert.equal((await f.comparePage("mode=arena&arenaPeriod=after-pve&aid=9999")).subject,null);
  await f.comparePage("mode=arena&aid=9999",404);
  await f.comparePage("mode=regular&aid=0",400);
  const defaultLimit=await f.comparePage("mode=regular&aid=1&sort=hours");
  assert.equal(defaultLimit.top.length,100);
  await f.comparePage("mode=regular&a%69d=70&aid=2&limit=1");
});

test("Axum replaces, removes and adds fresh rows to each personalized sort without touching publication", async t => {
  const f=await setup(t,true,150);
  const queries = [
    "mode=regular&aid=70","mode=pve&aid=70","mode=pvp-season&aid=70",
    "mode=arena&arenaMode=blastGang&arenaPeriod=before-pve&aid=5",
    "mode=arena&arenaMode=blastGang&arenaPeriod=after-pve&aid=5","mode=regular&aid=151",
  ];
  f.players.exec("UPDATE players SET pmc_killed_pmc=999,hours=800 WHERE aid=70");
  f.players.exec("UPDATE mode_players SET pmc_raids=2 WHERE aid=70 AND mode='pve'");
  f.progression.exec("UPDATE player_profiles SET pmc_deaths=0,pmc_killed_pmc=700 WHERE aid=70");
  f.players.exec("UPDATE arena_mode_stats_history SET current_arp=2500 WHERE aid=5 AND arena_mode='overall'");
  f.players.exec("UPDATE arena_mode_stats SET games_count=1,deaths=0 WHERE aid=5 AND arena_mode='blastGang'");
  f.players.exec("INSERT INTO players SELECT 151,'New player',profile_updated_at,pmc_killed_pmc,pmc_deaths,pmc_raids,hours,last_played_at,pvp_stats_known,pvp_stats_version,prestige FROM players WHERE aid=100");
  const generationBefore=f.board.prepare("SELECT scope,generation FROM leaderboard_current ORDER BY scope").all();
  for (const query of queries) {
    for (const sort of sorts) {
      for (const direction of directions) {
        const key=query+"&sort="+sort+"&dir="+direction+"&limit=8";
        const response=await f.getPage(key);
        assert.equal(response.status,200,key);
        const result=await response.json();
        assert.equal(result.subject.selected,true,key);
        assert.ok(result.top.filter(row=>row.selected).length<=1,key);
        if (result.around) assert.equal(result.around.filter(row=>row.selected).length,1,key);
        if (canCompareFresh) assert.deepEqual(result,await f.comparePage(key));
      }
    }
  }
  assert.deepEqual(f.board.prepare("SELECT scope,generation FROM leaderboard_current ORDER BY scope").all(),generationBefore);
  f.board.exec("UPDATE leaderboard_generations SET params_json=json_remove(params_json,'$.nativeScoreVersion') WHERE scope='regular'");
  await f.comparePage("mode=regular&aid=70",503);
  await f.comparePage("mode=regular&aid=100");
});
