/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- Node's direct TypeScript runner requires explicit .ts imports.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { registerHooks } from "node:module";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { DatabaseSync } from "node:sqlite";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const directory = mkdtempSync(join(tmpdir(), "tarkov-profile-capture-"));
const playersPath = join(directory, "players.db");
const progressionPath = join(directory, "progression.db");
process.env.SQLITE_PATH = playersPath;
process.env.BANS_SQLITE_PATH = join(directory, "bans.db");
process.env.PROGRESSION_SQLITE_PATH = directory;

const { makePlayerSnapshot } = await import("../lib/ban-db.ts");
const { snapshotFromOperatorProfile } = await import("../lib/operator-profile.ts");
const { persistRegularProfileSnapshot } = await import("../lib/regular-profile-capture.ts");
const { needsPvpStatsParserRefresh, parseProfileStats } = await import("../lib/tarkov-api.ts");
const { getProgressionStore } = await import("../lib/progression-db.ts");

function snapshot(updated, raids) {
  const profile = {
    aid: 6657203,
    updated,
    info: { nickname: "Capture", side: "Usec", experience: raids * 1000 },
    pmcStats: {
      eft: {
        totalInGameTime: raids * 3600,
        overAllCounters: { Items: [{ Key: ["Sessions", "Pmc"], Value: raids }] },
      },
    },
    achievements: {},
  };
  return makePlayerSnapshot(profile.aid, parseProfileStats(profile), [], updated);
}

test("Regular persistence is resilient publicly, strict operationally, and captures cache hits", async (t) => {
  const first = snapshot(1_700_000_000_000, 10);
  const originalError = console.error;
  console.error = () => {};
  try {
    assert.equal(await persistRegularProfileSnapshot(first), null);
  } finally {
    console.error = originalError;
  }
  const players = new DatabaseSync(playersPath);
  t.after(() => players.close());
  assert.equal(players.prepare("SELECT profile_updated_at FROM players WHERE aid = ?").get(first.aid).profile_updated_at, first.upstreamUpdatedAt);
  await assert.rejects(
    persistRegularProfileSnapshot(snapshot(first.upstreamUpdatedAt + 500, 11), { strict: true }),
  );

  process.env.PROGRESSION_SQLITE_PATH = progressionPath;
  assert.equal((await persistRegularProfileSnapshot(first, { strict: true }))?.status, "baseline");

  const cached = snapshot(first.upstreamUpdatedAt + 1_000, 11);
  assert.equal((await persistRegularProfileSnapshot(cached, {
    strict: true,
    upsertPlayer: false,
  }))?.status, "progression");
  assert.equal((await persistRegularProfileSnapshot(cached, {
    strict: true,
    upsertPlayer: false,
  }))?.status, "duplicate");

  const progression = new DatabaseSync(progressionPath);
  t.after(() => progression.close());
  assert.equal(players.prepare("SELECT profile_updated_at FROM players WHERE aid = ?").get(first.aid).profile_updated_at, first.upstreamUpdatedAt);
  assert.equal(progression.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid = ?").get(first.aid).n, 2);

  progression.prepare(`UPDATE progression_snapshots SET
    stats_json = json_remove(stats_json, '$.pvpStatsParserVersion')
    WHERE aid = ? AND upstream_updated_at = ?`).run(cached.aid, cached.upstreamUpdatedAt);
  cached.capturedAt += 1_000;
  assert.equal((await persistRegularProfileSnapshot(cached, {
    strict: true,
    upsertPlayer: false,
  }))?.status, "duplicate");
  const refreshed = JSON.parse(progression.prepare(`SELECT stats_json FROM progression_snapshots
    WHERE aid = ? AND upstream_updated_at = ?`).get(cached.aid, cached.upstreamUpdatedAt).stats_json);
  assert.equal(refreshed.pvpStatsVersion, 0);
  assert.equal(refreshed.pvpStatsParserVersion, 2);
  assert.equal(progression.prepare(`SELECT captured_at FROM progression_snapshots
    WHERE aid = ? AND upstream_updated_at = ?`).get(cached.aid, cached.upstreamUpdatedAt).captured_at, cached.capturedAt);
  const storedAfterUpgrade = await (await getProgressionStore("regular"))?.latest(cached.aid);
  assert.equal(storedAfterUpgrade?.stats.pvpStatsVersion, 0);
  assert.equal(needsPvpStatsParserRefresh(storedAfterUpgrade?.stats), false);
});

test("cold player store opens a current schema without waiting for migration writes", async () => {
  const { currentSqlitePlayerSchema, getStore } = await import("../lib/db.ts");
  assert.ok(await getStore());
  const db = new DatabaseSync(playersPath);
  assert.equal(currentSqlitePlayerSchema({ prepare: db.prepare.bind(db) }), true);
  const empty = new DatabaseSync(":memory:");
  try {
    assert.equal(currentSqlitePlayerSchema({ prepare: empty.prepare.bind(empty) }), false);
  } finally {
    empty.close();
  }
  db.exec("BEGIN IMMEDIATE");
  try {
    const output = execFileSync(process.execPath, [
      "--experimental-strip-types",
      "--experimental-sqlite",
      "--input-type=module",
      "-e",
      `import { registerHooks } from 'node:module';
       import { resolve } from 'node:path';
       import { pathToFileURL } from 'node:url';
       registerHooks({ resolve(specifier, context, nextResolve) {
         if (specifier.startsWith('@/')) return { shortCircuit: true, url: pathToFileURL(resolve(specifier.slice(2) + '.ts')).href };
         return nextResolve(specifier, context);
       }});
       const { getStore } = await import('./lib/db.ts');
       console.log(Boolean(await getStore()));`,
    ], {
      cwd: process.cwd(),
      encoding: "utf8",
      env: {
        ...process.env,
        NODE_NO_WARNINGS: "1",
        SQLITE_PATH: playersPath,
        PROGRESSION_SQLITE_PATH: progressionPath,
      },
      timeout: 2_000,
    });
    assert.equal(output.trim(), "true");
  } finally {
    db.exec("ROLLBACK");
    db.close();
  }
});

test("embedded Regular profiles without an upstream version fail closed every time", async () => {
  const payload = {
    aid: 6657203,
    mode: "regular",
    profile: {
      aid: 6657203,
      info: { nickname: "NoVersion", side: "Usec", experience: 1000 },
    },
  };
  for (let attempt = 0; attempt < 2; attempt += 1) {
    await assert.rejects(
      snapshotFromOperatorProfile(payload, { upsertPlayer: false }),
      /profile\.updated must be a positive timestamp/,
    );
  }
});

test("every branch of the per-account favorites stats route stays no-store", () => {
  const source = readFileSync(resolve("app/api/favorites/stats/route.ts"), "utf8");

  // The payload is scoped to `user.sub`, so a shared cache must never be free to
  // keep a response. `getRateLimitHeaders` returns an empty header bag, so the
  // 401/429/empty paths have to opt in explicitly like the 200 path does.
  assert.equal((source.match(/"Cache-Control": "no-store"/g) ?? []).length, 1);
  assert.equal((source.match(/headers: noStore/g) ?? []).length, 5);
  assert.doesNotMatch(source, /status: (?:401|429), headers \}/);
  assert.doesNotMatch(source, /\{ favorites: \[\] \}, \{ headers \}/);
});

// The favorites route's synchronous snapshot-construction failure is exercised
// behaviorally by tests/favorites-stats.test.mjs, including the actual response.

test("native player publication updates real search/index and regular owners without crossing modes", async (t) => {
  const { existsSync } = await import("node:fs");
  const { backup } = await import("node:sqlite");
  const { spawnSync } = await import("node:child_process");
  const { getStore } = await import("../lib/db.ts");
  const { PVE_SKILL_CUTOFF_SECONDS, PLAYER_LEVELS_V2026_07_22 } = await import("../lib/tarkov-api.ts");
  const { decodeStorageJson } = await import("../lib/storage-json.ts");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const bin=rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test player publication");
  const dir=mkdtempSync(join(tmpdir(),"rust-publish-player-"));
  const file=join(dir,"players.db"),missing=join(dir,"missing.db");
  const reference=new DatabaseSync(playersPath);
  const aid=98231, reservedAid=98232, tombstone=98233, blocked=98234;
  const version=1_800_000_000_000;
  const levels=[...PLAYER_LEVELS_V2026_07_22];
  const row=(nickname,updated=version,withExact=true,id=aid)=>({
    aid:id,updated,
    info:{nickname,side:"Usec",experience:100896,prestigeLevel:2},
    pmcStats:{eft:{totalInGameTime:7_290_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:20},{Key:["Deaths"],Value:8},{Key:["Kills"],Value:35},
      {Key:["ExitStatus","Survived","Pmc"],Value:12},...(withExact?[{Key:["KilledPmc"],Value:14}]:[]),
    ]}}},
    skills:{Common:[{Id:"skill",Progress:1,LastAccess:PVE_SKILL_CUTOFF_SECONDS}]},
    achievements:{z:12,a:15,first:18},
  });
  const call=(mode,profile,at=version+50,flag="false",path=file,cap="0")=>spawnSync(bin,
    ["publish-public-profile",path,mode,String(profile.aid),String(profile.updated)],{
    input:JSON.stringify({profile,levels,capturedAt:at}),encoding:"utf8",timeout:5000,
    env:{...process.env,PATH:"",STORAGE_JSON_COMPRESSION:flag,MAX_PLAYERS:cap},stdio:"pipe",
  });
  const result=reply=>{
    assert.equal(reply.status,0,reply.stderr);
    return JSON.parse(reply.stdout);
  };
  const views=["players","mode_players","player_index","pve_player_index","regular_risk_achievement_owners"];
  const inspect=(db,exampleAid=aid)=>Object.fromEntries(views.map(view=>[view,db.prepare(`SELECT * FROM ${view} WHERE aid=?`).all(exampleAid)
    .map(row=>{if(row.stats_json) row.stats_json=decodeStorageJson(row.stats_json);return row;}).sort((a,b)=>JSON.stringify(a).localeCompare(JSON.stringify(b))) ]));
  const now=Date.now;
  let native;
  try {
    const regular=await getStore("regular");
    const pve=await getStore("pve");
    assert.ok(regular&&pve);
    // Construct an authentic complete reserve on both copies, then exercise recovery.
    reference.exec("CREATE TABLE IF NOT EXISTS player_index_previous AS SELECT * FROM player_index WHERE 0");
    reference.exec("CREATE TABLE IF NOT EXISTS pve_player_index_previous AS SELECT * FROM pve_player_index WHERE 0");
    reference.prepare("INSERT INTO player_index_previous(aid,nickname,nickname_lower,synced_at) VALUES(?,'Reserve','reserve',?)").run(reservedAid,version);
    reference.prepare(`INSERT INTO pve_player_index_previous(mode,aid,nickname,nickname_lower,synced_at)
      VALUES('pve',?,'Reserve PvE','reserve pve',?)`).run(reservedAid,version);
    reference.exec("DELETE FROM player_index; DELETE FROM pve_player_index WHERE mode='pve'");
    await backup(reference,file);
    native=new DatabaseSync(file);
    native.prepare("INSERT INTO excluded_players(aid,reason,created_at) VALUES (?,'fixture',?)").run(tombstone,version);
    native.prepare("INSERT INTO player_index_previous(aid,nickname,nickname_lower,synced_at) VALUES(?,'Excluded','excluded',?)").run(tombstone,version);
    const parity=async(mode,profile,at,flag="false")=>{
      try {
        Date.now=()=>at;
        await (mode==="pve"?pve:regular).upsert(profile.aid,parseProfileStats(profile,levels),Object.keys(profile.achievements));
      } finally {Date.now=now;}
      assert.deepEqual(result(call(mode,profile,at,flag)),{state:"updated",profileUpdatedAt:profile.updated});
      assert.deepEqual(inspect(native),inspect(reference));
      assert.deepEqual(inspect(native,reservedAid),inspect(reference,reservedAid));
    };
    await parity("regular",row("  Резервный ИГРОК  "),version+10);
    const pveFixture=row("PvE identity");
    pveFixture.skills.Common[0].fixturePadding="A".repeat(8500);
    await parity("pve",pveFixture,version+20,"true");
    assert.ok(JSON.parse(native.prepare("SELECT stats_json FROM mode_players WHERE mode='pve' AND aid=?").get(aid).stats_json).__tarkovstats_storage);
    assert.deepEqual(Object.values(inspect(native,tombstone)).map(rows=>rows.length),[0,0,0,0,0],"the full reserve must not restore an excluded AID");
    assert.equal(native.prepare("SELECT COUNT(*) AS n FROM regular_risk_achievement_owners WHERE aid=?").get(aid).n,3);
    const storedNickname=native.prepare("SELECT nickname_lower FROM player_index WHERE aid=?").get(aid).nickname_lower;
    assert.equal(storedNickname,"резервный игрок");
    assert.ok(JSON.parse(native.prepare("SELECT stats_json FROM mode_players WHERE mode='pve' AND aid=?").get(aid).stats_json));
    const prior=inspect(native);
    assert.deepEqual(result(call("regular",row("retired",version-10))),{state:"stale",profileUpdatedAt:version-10});
    assert.deepEqual(result(call("regular",row("less precise",version,false))),{state:"stale",profileUpdatedAt:version});
    assert.deepEqual(inspect(native),prior,"an older or lower-confidence profile does not rename the search entry");
    const oldRegularName=native.prepare("SELECT nickname FROM players WHERE aid=?").get(aid).nickname;
    const oldPveName=native.prepare("SELECT nickname FROM mode_players WHERE mode='pve' AND aid=?").get(aid).nickname;
    await parity("regular",{...row("next",version+1000),achievements:{z:12}},version+1010);
    await parity("pve",row("NewPve",version+1000),version+1020);
    assert.deepEqual(native.prepare("SELECT mode,nickname FROM nickname_history WHERE aid=? ORDER BY mode").all(aid).map(row=>[row.mode,row.nickname]),[["pve",oldPveName],["regular",oldRegularName]]);
    assert.deepEqual(native.prepare("SELECT ach_id FROM regular_risk_achievement_owners WHERE aid=?").all(aid).map(row=>row.ach_id),["z"]);
    assert.equal(result(call("regular",row("excluded",version,true,tombstone))).state,"excluded");
    assert.deepEqual(Object.values(inspect(native,tombstone)).map(rows=>rows.length),[0,0,0,0,0]);
    assert.equal(result(call("regular",row("cap",version,true,blocked),version,"false",file,"1")).state,"population_limit");
    const unchanged=inspect(native);
    const aliasBefore=native.prepare("SELECT * FROM nickname_history WHERE aid=? ORDER BY mode,nickname").all(aid);
    native.exec("CREATE TRIGGER reject_native_index BEFORE UPDATE ON player_index WHEN NEW.nickname='blocked rename' BEGIN SELECT RAISE(ABORT,'index failure'); END");
    const failure=call("regular",row("blocked rename",version+2000));
    assert.equal(failure.status,1);
    assert.match(failure.stderr,/index failure/);
    assert.deepEqual(inspect(native),unchanged,"player, search and owner changes roll back together");
    assert.deepEqual(native.prepare("SELECT * FROM nickname_history WHERE aid=? ORDER BY mode,nickname").all(aid),aliasBefore,"aliases roll back with failed publication");
    assert.equal(call("regular",row("missing schema"),version,"false",missing).status,1);
    assert.equal(existsSync(missing),false);
  } finally {Date.now=now;native?.close();reference.close();removeClosedFixture(t, dir);}
});

test("native tracked profile sync connects both databases, level reference and monotonic dirty state", async (t) => {
  const { existsSync } = await import("node:fs");
  const { spawnSync } = await import("node:child_process");
  const { backup } = await import("node:sqlite");
  const { createSqliteProgressionStore } = await import("../lib/progression-db.ts");
  const { PVE_SKILL_CUTOFF_SECONDS, PLAYER_LEVELS_V2026_07_22 } = await import("../lib/tarkov-api.ts");
  const { decodeStorageJson } = await import("../lib/storage-json.ts");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const bin=rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test tracked profile sync");
  const dir=mkdtempSync(join(tmpdir(),"rust-tracked-sync-"));
  const history=join(dir,"history.db"),players=join(dir,"players.db"),average=join(dir,"average.db"),missing=join(dir,"absent.db");
  const db=new DatabaseSync(history),source=new DatabaseSync(playersPath),published=new DatabaseSync(average);
  const a=42916;
  const version=1_800_000_000_000;
  const profile=(version)=>({aid:a,updated:version,info:{nickname:"Sync",side:"Usec",experience:30400},
    pmcStats:{eft:{ totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:6},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:9},{Key:["KilledPmc"],Value:3},
      {Key:["ExitStatus","Survived","Pmc"],Value:4},
    ]}}},
    skills:{Common:[{Id:"skill",Progress:1,LastAccess:PVE_SKILL_CUTOFF_SECONDS}]},achievements:{z:12,a:15}});
  const job=(mode,raw,captured=version+50,target=players,levels=undefined)=>spawnSync(bin,
    ["sync-persistent-profile",history,target,mode,String(a),String(raw.updated),"--from-stdin"],{
      input:JSON.stringify({profile:raw,capturedAt:captured,...(levels===undefined?{}:{levels})}),
      encoding:"utf8",timeout:5000,env:{...process.env,PATH:"",AVERAGE_PUBLICATIONS_ENABLED:"true",
        AVERAGE_PUBLICATION_SQLITE_PATH:average, MAX_PLAYERS:"0"},stdio:"pipe",
    });
  const result=reply=>{
    assert.equal(reply.status,0,reply.stderr);
    return JSON.parse(reply.stdout);
  };
  let playerDb;
  try {
    createSqliteProgressionStore(db);
    await backup(source,players);
    playerDb=new DatabaseSync(players);
    published.exec(`CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER,last_completed_at INTEGER);
      INSERT INTO average_publication_state VALUES('regular',1799999000000,1799999000001);
      CREATE TABLE average_publication_current(scope TEXT PRIMARY KEY,generation INTEGER,generated_at INTEGER);
      INSERT INTO average_publication_current VALUES('regular',3,1799999000001)`);
    const invalid=job("regular",profile(version),version+50,missing);
    assert.equal(invalid.status,1);
    assert.equal(existsSync(missing),false);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE aid=?").get(a).n,0);
    const same=job("regular",profile(version),version+50,history);
    assert.equal(same.status,1);
    assert.match(same.stderr,/separate databases/);

    const written=job("regular",profile(version));
    assert.deepEqual(result(written),{state:"updated",profileUpdatedAt:version,playersState:"updated"});
    const statsRow=db.prepare("SELECT stats_json FROM progression_snapshots WHERE aid=? AND mode='regular'").get(a);
    const modeled=parseProfileStats(profile(version),[...PLAYER_LEVELS_V2026_07_22]);
    assert.deepEqual(decodeStorageJson(statsRow.stats_json),modeled);
    assert.equal(playerDb.prepare("SELECT level FROM players WHERE aid=?").get(a).level,modeled.level);
    assert.equal(published.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='regular'").get().dirty_at,version+50);
    assert.equal(published.prepare("SELECT generation FROM average_publication_current WHERE scope='regular'").get().generation,3);
    assert.deepEqual(result(job("regular",profile(version),version+60)),{state:"duplicate",profileUpdatedAt:version,playersState:"updated"});
    assert.equal(published.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='regular'").get().dirty_at,version+50);
    assert.deepEqual(result(job("pve",profile(version+10),version+80,players,[{level:1,exp:0}])),
      {state:"updated",profileUpdatedAt:version+10,playersState:"updated"});
    assert.equal(playerDb.prepare("SELECT level FROM mode_players WHERE mode='pve' AND aid=?").get(a).level,1);
    assert.equal(published.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='pve'").get().dirty_at,version+80);
    const savedPveName=playerDb.prepare("SELECT nickname FROM mode_players WHERE mode='pve' AND aid=?").get(a).nickname;
    assert.equal(db.prepare("SELECT nickname FROM progression_snapshots WHERE aid=? AND mode='pve'").get(a).nickname,savedPveName);
    db.prepare("UPDATE progression_snapshots SET nickname=NULL WHERE aid=? AND mode='pve'").run(a);
    assert.deepEqual(result(job("pve",profile(version+10),version+90,players,[{level:1,exp:0}])),{state:"duplicate",profileUpdatedAt:version+10,playersState:"updated"});
    assert.equal(db.prepare("SELECT nickname FROM progression_snapshots WHERE aid=? AND mode='pve'").get(a).nickname,savedPveName);

    playerDb.exec("CREATE TRIGGER reject_native_tracked_sync BEFORE UPDATE ON players WHEN NEW.nickname='Refused' BEGIN SELECT RAISE(ABORT,'public row fixture failure'); END");
    const updated=profile(version+1200);
    updated.info.nickname="Refused";
    const failed=job("regular",updated,version+1250);
    assert.equal(failed.status,1);
    assert.match(failed.stderr,/public row fixture failure/);
    assert.equal(db.prepare("SELECT MAX(upstream_updated_at) AS at FROM progression_snapshots WHERE aid=? AND mode='regular'").get(a).at,version+1200);
    assert.equal(playerDb.prepare("SELECT profile_updated_at FROM players WHERE aid=?").get(a).profile_updated_at,version);
    assert.equal(published.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='regular'").get().dirty_at,version+1250);
    playerDb.exec("DROP TRIGGER reject_native_tracked_sync");
    assert.deepEqual(result(job("regular",updated,version+1300)),{state:"duplicate",profileUpdatedAt:version+1200,playersState:"updated"});
    assert.equal(playerDb.prepare("SELECT profile_updated_at FROM players WHERE aid=?").get(a).profile_updated_at,version+1200);
    assert.equal(published.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='regular'").get().dirty_at,version+1250);
  } finally {playerDb?.close();db.close();source.close();published.close();removeClosedFixture(t, dir);}
});

test("native PvE operator HTTP validates Bearer and feeds the actual SQLite pipeline", async (t) => {
  const { rmSync } = await import("node:fs");
  const { createServer } = await import("node:http");
  const { backup } = await import("node:sqlite");
  const { createSqliteProgressionStore } = await import("../lib/progression-db.ts");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { PVE_SKILL_CUTOFF_SECONDS } = await import("../lib/tarkov-api.ts");
  const dir=mkdtempSync(join(tmpdir(),"rust-pve-sync-http-"));
  const history=join(dir,"history.db"),players=join(dir,"players.db");
  const secret="test-real-operator-profile-refresh-secret-00000";
  const expected=1_800_000_000_000;
  const sourceDb=new DatabaseSync(playersPath),db=new DatabaseSync(history);
  let current, runtime; const events=[];
  const requestMap=new Map();
  const origin=createServer((req,res)=>{
    const request=new URL(req.url ?? "/", "http://127.0.0.1");
    events.push({url:request.pathname,nonce:request.searchParams.get("v"),auth:req.headers.authorization ?? null,method:req.method,
      cacheControl:req.headers["cache-control"]});
    const result=requestMap.get(request.pathname) ?? {status:404};
    res.writeHead(result.status ?? 200,{"content-type":"application/json"});
    res.end(result.body === undefined ? "" : JSON.stringify(result.body));
  });
  const raw=(aid,version,progress=1)=>({aid,updated:version,info:{nickname:"PvE fixture",side:"Usec",experience:30400},
    pmcStats:{eft:{ totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},
    skills:{Common:[{Id:"skill",Progress:progress,LastAccess:PVE_SKILL_CUTOFF_SECONDS}]},achievements:{z:12,a:15}});
  try {
    createSqliteProgressionStore(db);
    await backup(sourceDb,players);
    current=new DatabaseSync(players);
    await new Promise(resolve=>origin.listen(0,"127.0.0.1",resolve));
    runtime=await startRustBackend({
      NODE_ENV:"test",PROFILE_REFRESH_SECRET:secret,SQLITE_PATH:players,PROGRESSION_SQLITE_PATH:history,
      AVERAGE_PUBLICATIONS_ENABLED:"false",RUST_PVE_SYNC_TEST_ORIGIN:`http://127.0.0.1:${origin.address().port}`,
    });
    const target=runtime.base + "/api/operator/pve/profile-sync";
    const send=(body,auth="Bearer "+secret,tail="")=>fetch(target+tail,{
      method:"POST",body:typeof(body)==="string"?body:JSON.stringify(body),redirect:"manual",
      headers:{authorization:auth,"content-type":"application/json"},
    });
    const check=async(res,code)=>{
      assert.equal(res.status,code);
      assert.equal(res.headers.get("cache-control"),"no-store");
      assert.equal(res.headers.get("referrer-policy"),"no-referrer");
      return res.json();
    };
    assert.deepEqual(await check(await send({},""),401),{error:"Unauthorized"});
    assert.deepEqual(await check(await send({},"bearer "+secret),401),{error:"Unauthorized"});
    assert.deepEqual(await check(await send({},"Bearer wrong"),401),{error:"Unauthorized"});
    for(const input of [{},{aid:81},{aid:-81,expectedUpdatedAt:expected},null,"bad JSON"," ".repeat(8193)]){
      assert.deepEqual(await check(await send(input),400),{error:"Invalid PvE capture"});
    }
    const redirect=await send({},"Bearer "+secret,"/");
    assert.equal(redirect.status,308);
    assert.equal(redirect.headers.get("location"),"/api/operator/pve/profile-sync");
    assert.equal(events.length,0,"invalid/unauthorized input never reaches upstream");
    assert.equal(await (await fetch(target,{method:"OPTIONS"})).headers.get("allow"),"OPTIONS, POST");
    // Debug fixtures opt in to the local source; release binaries recognize
    // neither the flag nor the loopback override and never call it.
    if(process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return;
    requestMap.set("/pve/82.json",{status:404});
    requestMap.set("/pve/83.json",{body:raw(999,expected)});
    requestMap.set("/pve/84.json",{body:raw(84,expected-1001)});
    requestMap.set("/pve/85.json",{body:raw(85,expected,0)});
    requestMap.set("/pve/86.json",{body:raw(86,expected-900)});
    requestMap.set("/pve/87.json",{status:429});
    const job=aid=>send({aid:String(aid),expectedUpdatedAt:String(expected)});
    assert.deepEqual(await check(await job(82),404),{state:"not_found"});
    assert.deepEqual(await check(await job(83),503),{error:"PvE profile capture failed"});
    assert.deepEqual(await check(await job(84),409),{state:"stale",actualUpdatedAt:expected-1001});
    assert.deepEqual(await check(await job(85),200),{state:"skipped_missing_skill_date",profileUpdatedAt:expected,lastSkillAccess:null});
    assert.deepEqual(await check(await job(87),503),{error:"PvE profile capture failed"});
    const written=await check(await job(86),200);
    assert.deepEqual(written,{state:"updated",profileUpdatedAt:expected,capture:{
      inserted:true,status:"baseline",previousUpdatedAt:null,currentUpdatedAt:expected,delta:null,resetFields:[],
    }});
    const duplicate=await check(await job(86),200);
    assert.deepEqual(duplicate,{state:"duplicate",profileUpdatedAt:expected,capture:{
      inserted:false,status:"duplicate",previousUpdatedAt:expected,currentUpdatedAt:expected,delta:null,resetFields:[],
    }});
    assert.deepEqual(db.prepare("SELECT aid,upstream_updated_at AS version FROM progression_snapshots WHERE mode='pve'").all()
      .map(row=>({...row})),[{aid:86,version:expected}]);
    assert.deepEqual(current.prepare("SELECT aid,profile_updated_at AS version FROM mode_players WHERE mode='pve' AND aid BETWEEN 82 AND 87").all()
      .map(row=>({...row})),[{aid:86,version:expected}]);
    assert.ok(events.every(e=>e.auth===null && e.method==="GET"),"operator credential remains private");
    assert.ok(events.every(e=>/^\d+$/.test(e.nonce ?? "") && e.cacheControl.includes("no-store")));
    assert.equal(new Set(events.map(e=>e.nonce)).size,events.length);
  } finally {await runtime?.stop();origin.close();current?.close();db.close();sourceDb.close();removeClosedFixture(t, dir);}
});

test("native PvE queue drains through fixed-source Rust profile capture without Node or operator HTTP", async (t) => {
  const binary = process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE !== "1") {
    return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  }
  const { execFile, execFileSync } = await import("node:child_process");
  const { rmSync } = await import("node:fs");
  const { createServer } = await import("node:http");
  const { backup } = await import("node:sqlite");
  const { promisify } = await import("node:util");
  const { createSqliteProgressionStore } = await import("../lib/progression-db.ts");
  const { PVE_SKILL_CUTOFF_SECONDS } = await import("../lib/tarkov-api.ts");
  const dir = mkdtempSync(join(tmpdir(), "rust-pve-drain-"));
  const history = join(dir, "history.db"), players = join(dir, "players.db");
  const expected = Date.now() - 180_000;
  const { getStore } = await import("../lib/db.ts");
  assert.ok(await getStore("pve"));
  const sourceDb = new DatabaseSync(playersPath), old = new DatabaseSync(history);
  let current: DatabaseSync | undefined;
  const attempts: Array<{aid: number; auth?: string; at: number}> = [];
  const statuses = new Map<number, number>();
  const raw = (aid: number, version: number, progress = 1) => ({
    aid, updated: version, info: { nickname: "collector fixture", side: "Usec", experience: 30400 },
    pmcStats: { eft: { totalInGameTime: 82_000, overAllCounters: { Items: [
      { Key: ["Sessions","Pmc"], Value: 9 }, { Key: ["Deaths"], Value: 2 },
      { Key: ["Kills"], Value: 10 }, { Key: ["KilledPmc"], Value: 1 },
      { Key: ["ExitStatus","Survived","Pmc"], Value: 7 },
    ] } } },
    skills: { Common: [{ Id: "skill", Progress: progress, LastAccess: PVE_SKILL_CUTOFF_SECONDS }] },
    achievements: { x: 12 },
  });
  const srv = createServer((req, res) => {
    const aid = Number(/^\/pve\/(\d+)\.json$/.exec((req.url ?? "").split("?")[0])?.[1]);
    attempts.push({ aid, auth: req.headers.authorization, at: performance.now() });
    const status = statuses.get(aid) ?? 200;
    if (status !== 200) { res.writeHead(status).end(); return; }
    res.setHeader("content-type","application/json");
    if (aid === 97) {
      current?.prepare("UPDATE pve_profile_sync_queue SET status='skipped' WHERE aid=?").run(aid);
    }
    const version = aid === 84 ? expected - 3_000 : expected + 10_000;
    const output = JSON.stringify(raw(aid, version, aid === 85 ? 0 : 1));
    if (aid === 98) {
      setTimeout(() => { if (!res.destroyed) res.end(output); }, 800).unref();
    } else res.end(output);
  });
  try {
    createSqliteProgressionStore(old);
    await backup(sourceDb, players);
    current = new DatabaseSync(players);
    // Keep the copied schema, not profiles seeded by other tests in this file.
    current.exec("DELETE FROM mode_players WHERE mode='pve'");
    const load = (input: Record<number, number>) => JSON.parse(execFileSync(binary, [
      "reconcile-pve-profile-feed", players, history, "--from-stdin",
    ], { env: { ...process.env, PATH: "" }, input: JSON.stringify(input) }).toString());
    load({81:expected+5000,82:expected+4000,83:expected+3000,84:expected+2000,85:expected+1000,86:expected});
    current.exec("UPDATE pve_profile_sync_queue SET status='error',updated_at=1 WHERE aid=86");
    statuses.set(82,404);
    statuses.set(83,429);
    await new Promise<void>(resolve => srv.listen(0,"127.0.0.1",resolve));
    const drain = async (overrides = {}) => {
      const { stdout } = await promisify(execFile)(binary, ["drain-pve-profile-queue",players,history], {
        env: {
          ...process.env, PATH:"", NODE_ENV:"test", AVERAGE_PUBLICATIONS_ENABLED:"false",
          RUST_PVE_SYNC_TEST_ORIGIN: "http://127.0.0.1:" + (srv.address() as {port:number}).port,
          PROFILE_REFRESH_SECRET:"do-not-forward-test-secret", PVE_PROFILE_SYNC_RPS:"20",
          PVE_PROFILE_SYNC_MAX_RETRIES:"0", ...overrides,
        },
      });
      return JSON.parse(stdout);
    };
    const summary = await drain();
    assert.deepEqual(Object.fromEntries(["attempted","completed","notFound","stale","skipped","errors","superseded","stopReason"]
      .map(key => [key,summary[key]])), {
      attempted:6,completed:2,notFound:1,stale:1,skipped:1,errors:1,superseded:0,stopReason:null,
    });
    assert.deepEqual(attempts.map(({ aid }) => aid), [81,82,83,84,86,85]);
    assert.ok(attempts.every(({auth}) => auth === undefined));
    assert.ok((attempts.at(-1)?.at ?? 0) - (attempts[0]?.at ?? 0) > 180,"all upstream requests are paced, including errors");
    assert.deepEqual(current.prepare("SELECT aid,status,attempts,http_status FROM pve_profile_sync_queue ORDER BY aid").all()
      .map(row=>Object.values(row)),[[81,"completed",1,200],[82,"not_found",1,404],[83,"error",1,503],
      [84,"stale",1,409],[85,"skipped",1,200],[86,"completed",1,200]]);
    const aids = (db: DatabaseSync, table: string) => db.prepare("SELECT aid FROM " + table + " WHERE mode='pve' AND aid BETWEEN 81 AND 98 ORDER BY aid").all()
      .map(row=>Number(row.aid));
    assert.deepEqual(aids(old,"progression_snapshots"),[81,86]);
    assert.deepEqual(aids(current,"mode_players"),[81,86]);

    assert.equal((await drain({ PROFILE_QUEUE_DEADLINE_MS: "1" })).attempted,0);
    assert.equal(attempts.length,6);
    statuses.delete(83);
    load({97:expected+6000});
    const second = await drain();
    assert.equal(second.superseded,1);
    assert.equal(second.completed,1);
    assert.deepEqual(aids(old,"progression_snapshots"),[81,83,86]);
    assert.deepEqual(aids(current,"mode_players"),[81,83,86]);
    assert.deepEqual(Object.values(current.prepare("SELECT status,attempts FROM pve_profile_sync_queue WHERE aid=97").get() ?? {}),["skipped",0]);

    load({98:expected+7000});
    const cut = await drain({ PROFILE_QUEUE_DEADLINE_MS: String(Date.now()+350), PVE_PROFILE_SYNC_MAX_RETRIES:"5" });
    assert.equal(cut.stopReason,"max_run_ms");
    assert.equal(attempts.filter(({aid})=>aid===98).length,1);
    assert.deepEqual(Object.values(current.prepare("SELECT status,attempts FROM pve_profile_sync_queue WHERE aid=98").get() ?? {}),["pending",0]);
    assert.equal(current.prepare("SELECT COUNT(*) AS n FROM pve_profile_sync_lease").get().n,0);
  } finally {
    srv.closeAllConnections(); srv.close(); current?.close(); sourceDb.close(); old.close();
    removeClosedFixture(t, dir);
  }
});

test("native PvE collector bootstraps and drains an entire scheduled run without Node", async (t) => {
  const binary = process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE !== "1") {
    return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  }
  const { execFile } = await import("node:child_process");
  const { rmSync } = await import("node:fs");
  const { createServer } = await import("node:http");
  const { backup } = await import("node:sqlite");
  const { promisify } = await import("node:util");
  const { getStore } = await import("../lib/db.ts");
  const { createSqliteProgressionStore } = await import("../lib/progression-db.ts");
  const { PVE_SKILL_CUTOFF_SECONDS } = await import("../lib/tarkov-api.ts");
  const dir = mkdtempSync(join(tmpdir(), "rust-pve-collector-"));
  const history=join(dir,"history.db"), players=join(dir,"players.db");
  const version=Date.now()-60_000;
  assert.ok(await getStore("pve"));
  const sourceDb=new DatabaseSync(playersPath), old=new DatabaseSync(history);
  let current;
  let feedState="retry";
  const requests=[];
  const raw = aid => ({
    aid, updated:version, info:{nickname:"PvE collector",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},
    skills:{Common:[{Id:"skill",Progress:1,LastAccess:PVE_SKILL_CUTOFF_SECONDS}]},achievements:{x:12},
  });
  const srv=createServer((req,res)=>{
    const aid=Number(/^\/pve\/(\d+)\.json$/.exec((req.url ?? "").split("?")[0])?.[1]);
    requests.push({aid:aid||null,etag:req.headers["if-none-match"]??null,auth:req.headers.authorization??null});
    if (aid) { res.end(JSON.stringify(raw(aid))); return; }
    assert.match(req.url ?? "",/^\/pve\/updated\.json\?v=\d+$/);
    if (feedState==="retry") { feedState="ok"; res.writeHead(429).end(); return; }
    if (feedState==="not-modified") { res.writeHead(304).end(); return; }
    if (feedState==="broken") { res.end('{"108":'); return; }
    res.setHeader("ETag",'"first"');
    res.end(JSON.stringify({101:version,102:version}));
  });
  try {
    createSqliteProgressionStore(old);
    await backup(sourceDb,players);
    current=new DatabaseSync(players);
    current.exec("DELETE FROM mode_players WHERE mode='pve'");
    const cached=current.prepare("INSERT INTO mode_players(mode,aid,nickname,side,profile_updated_at,fetched_at,stats_json,achievements) VALUES('pve',?,'cached','USEC',?,?,?, '[]')");
    const stats=JSON.stringify({nickname:"cached",side:"USEC",experience:100,pmcRaids:4,scavRaids:0,pmcSurvived:4,pmcDeaths:0,pmcKills:3,killedPmc:0});
    cached.run(106,version,version+1,stats);
    await new Promise(resolve=>srv.listen(0,"127.0.0.1",resolve));
    const invoke = async (extra={}) => {
      const {stdout}=await promisify(execFile)(binary,["sync-pve-profiles",players,history],{env:{
        ...process.env,PATH:"",NODE_ENV:"test",AVERAGE_PUBLICATIONS_ENABLED:"false",
        RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+srv.address().port,
        PVE_PROFILE_SYNC_RPS:"20",PVE_PROFILE_SYNC_MAX_RETRIES:"1",...extra,
      }});
      return JSON.parse(stdout);
    };
    const meta=key=>current.prepare("SELECT value FROM pve_profile_sync_meta WHERE key=?").get(key)?.value;
    const ini=await invoke();
    assert.equal(ini.bootstrapping,true);
    assert.equal(ini.inserted,1);
    assert.equal(ini.completed,2);
    assert.equal(ini.snapshotCurrent,3);
    assert.equal(ini.coveragePercent,100);
    assert.deepEqual(requests.map(({aid})=>aid),[null,null,101,102]);
    assert.deepEqual(JSON.parse(meta("last_summary")),ini);
    assert.equal(meta("feed_etag"),'"first"');
    assert.equal(meta("last_seeded_baselines"),"1");

    cached.run(107,version,version+1,stats);
    feedState="not-modified";
    const next=await invoke();
    assert.equal(next.bootstrapping,false);
    assert.equal(next.inserted,0);
    assert.equal(next.feedHttpStatus,304);
    assert.equal(next.completed,1);
    assert.equal(next.snapshotCurrent,4);
    assert.deepEqual(requests.slice(4),[{aid:null,etag:'"first"',auth:null},{aid:107,etag:null,auth:null}]);
    assert.deepEqual(old.prepare("SELECT aid FROM progression_snapshots WHERE mode='pve' ORDER BY aid").all()
      .map(row=>row.aid),[101,102,106,107]);
    assert.equal(meta("feed_etag"),'"first"');

    const before=meta("last_summary");
    feedState="broken";
    await assert.rejects(invoke({PVE_PROFILE_SYNC_MAX_RETRIES:"0"}),/invalid PvE feed/);
    assert.equal(meta("last_summary"),before);
    assert.equal(meta("feed_etag"),'"first"');
    assert.equal(current.prepare("SELECT COUNT(*) AS n FROM pve_profile_sync_lease").get().n,0);
    const stopped=await invoke({PROFILE_QUEUE_DEADLINE_MS:"1"});
    assert.deepEqual(stopped,{stopped:true,stopReason:"max_run_ms"});
    assert.ok(requests.every(({auth})=>auth===null));
  } finally { srv.closeAllConnections(); srv.close(); current?.close(); sourceDb.close(); old.close(); removeClosedFixture(t, dir); }
});

test("native Regular queue preserves expired stale versions and loads XP once without Node", async (t) => {
  const binary = process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE !== "1") {
    return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  }
  const {execFile}=await import("node:child_process");
  const {rmSync}=await import("node:fs");
  const {createServer}=await import("node:http");
  const {backup}=await import("node:sqlite");
  const {promisify}=await import("node:util");
  const {getStore}=await import("../lib/db.ts");
  const {createSqliteProgressionStore}=await import("../lib/progression-db.ts");
  assert.ok(await getStore("regular"));
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-queue-")), history=join(dir,"history.db"), players=join(dir,"players.db");
  const sourceDb=new DatabaseSync(playersPath), old=new DatabaseSync(history);
  let current;
  const expected=Date.now()-50_000, expired=expected-2*86_400_000;
  const levels=[{level:1,exp:0},{level:2,exp:10_000},{level:3,exp:25_000},{level:4,exp:80_000}];
  const events=[];
  const raw=(aid,version)=>
    ({aid,updated:version,info:{nickname:"Regular collector",side:"Usec",experience:30400},
      pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
        {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
        {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
      ]}}},
      achievements:{x:12}});
  const fixture = createServer((req,res)=>{
    const aid=Number(/^\/profile\/(\d+)\.json$/.exec((req.url ?? "").split("?")[0])?.[1]);
    events.push({ path:(req.url ?? "").split("?")[0], auth:req.headers.authorization ?? null });
    if (req.url==="/regular/items") return res.end(JSON.stringify({data:{playerLevels:levels}}));
    if (aid===722) {res.writeHead(404).end();return;}
    const source=aid===723?expected-10001:aid===724?expired-10001:expected;
    res.end(JSON.stringify(raw(aid,source)));
  });
  try {
    createSqliteProgressionStore(old);
    await backup(sourceDb,players);
    current=new DatabaseSync(players);
    current.exec("CREATE TABLE regular_profile_sync_queue(aid INTEGER PRIMARY KEY,feed_updated_at INTEGER NOT NULL,status TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,http_status INTEGER,error TEXT,last_run_id TEXT,updated_at INTEGER NOT NULL)");
    const add=current.prepare("INSERT INTO regular_profile_sync_queue(aid,feed_updated_at,status,updated_at) VALUES(?,?,'pending',?)");
    for(const aid of [721,722,723,724,725,726]) add.run(aid,aid===724?expired:expected,expected+1);
    current.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(725,'synthetic',1)");
    await new Promise(resolve=>fixture.listen(0,"127.0.0.1",resolve));
    const drain=async()=>{
      const {stdout}=await promisify(execFile)(binary,["drain-regular-profile-queue",players,history],{timeout:8000,env:{
        ...process.env,PATH:"",NODE_ENV:"test",AVERAGE_PUBLICATIONS_ENABLED:"false",
        RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+fixture.address().port,
        REGULAR_PROFILE_SYNC_RPS:"20",REGULAR_PROFILE_SYNC_MAX_RETRIES:"0",
      }});
      return JSON.parse(stdout);
    };
    const first=await drain();
    assert.deepEqual(Object.fromEntries(["attempted","completed","errors","notFound","stale","skipped","stopReason"].map(key=>[key,first[key]])),
      {attempted:5,completed:2,errors:1,notFound:1,stale:1,skipped:0,stopReason:null});
    assert.equal(events.filter(x=>x.path==="/regular/items").length,1);
    assert.ok(events.every(x=>x.auth===null));
    const rows=()=>current.prepare("SELECT aid,status,attempts,http_status,stale_version FROM regular_profile_sync_queue ORDER BY aid").all().map(row=>Object.values(row));
    assert.deepEqual(rows(),[[721,"completed",1,200,null],[722,"not_found",1,404,null],
      [723,"error",1,409,null],[724,"error",1,409,expired-10001],[725,"pending",0,null,null],[726,"completed",1,200,null]]);
    const expectedLevel=parseProfileStats(raw(721,expected),levels).level;
    for(const aid of [721,726]) {
      assert.equal(current.prepare("SELECT level FROM players WHERE aid=?").get(aid).level,expectedLevel);
      assert.equal(old.prepare("SELECT level FROM progression_snapshots WHERE mode='regular' AND aid=?").get(aid).level,expectedLevel);
      assert.equal(old.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode='pve' AND aid=?").get(aid).n,0);
    }
    const before=events.length, second=await drain();
    assert.equal(second.attempted,1);
    assert.equal(second.errors,1);
    assert.ok(events.slice(before).every(x=>x.path!=="/profile/724.json"));
    assert.deepEqual(rows().find(row=>row[0]===724),[724,"error",1,409,expired-10001]);
    assert.equal(current.prepare("SELECT COUNT(*) AS n FROM regular_profile_sync_lease").get().n,0);
  } finally { fixture.closeAllConnections();fixture.close(); current?.close(); sourceDb.close();old.close();removeClosedFixture(t, dir);}
});

test("native Regular collector composes the feed, queue and deferred coverage without Node", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  const {execFile}=await import("node:child_process");
  const {rmSync}=await import("node:fs");
  const {createServer}=await import("node:http");
  const {backup}=await import("node:sqlite");
  const {promisify}=await import("node:util");
  const {getStore}=await import("../lib/db.ts");
  const {createSqliteProgressionStore}=await import("../lib/progression-db.ts");
  assert.ok(await getStore("regular"));
  const dir=mkdtempSync(join(tmpdir(),"rust-regular-collector-")), history=join(dir,"history.db"), players=join(dir,"players.db");
  const input=new DatabaseSync(playersPath), prior=new DatabaseSync(history);
  const recent=Date.now()-50_000, aged=recent-2*86_400_000;
  let current;
  let notModified=false;
  const events=[];
  const raw = aid => ({
    aid,updated:aid===813?aged-2000:recent,info:{nickname:"Regular collector",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
      {Key:["KilledPmc"],Value:1},{Key:["ExitStatus","Survived","Pmc"],Value:7},
    ]}}},achievements:{x:12},
  });
  const server=createServer((req,res)=>{
    const path=req.url ?? "";
    events.push({path:path.startsWith("/profile/updated.json?")?path:path.split("?")[0],
      etag:req.headers["if-none-match"]??null,auth:req.headers.authorization??null});
    if (path==="/regular/items") return res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:1000}]}}));
    if (path.startsWith("/profile/updated.json?")) {
      if (notModified) return res.writeHead(304).end();
      res.setHeader("ETag",'"regular-feed"');
      return res.end(JSON.stringify({812:recent,813:aged}));
    }
    const aid=Number(/^\/profile\/(\d+)\.json$/.exec(path.split("?")[0])?.[1]);
    return res.end(JSON.stringify(raw(aid)));
  });
  try {
    createSqliteProgressionStore(prior);
    await backup(input,players);
    current=new DatabaseSync(players);
    current.exec("DELETE FROM players");
    const add=current.prepare("INSERT INTO players(aid,nickname,side,profile_updated_at,fetched_at) VALUES(?,'stored','USEC',?,?)");
    add.run(811,recent,recent+1); add.run(813,aged,aged+1);
    await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
    const sync=async()=>{
      const {stdout}=await promisify(execFile)(binary,["sync-regular-profiles",players,history],{timeout:8000,env:{
        ...process.env,PATH:"",NODE_ENV:"test",AVERAGE_PUBLICATIONS_ENABLED:"false",
        RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+server.address().port,
        REGULAR_PROFILE_SYNC_RPS:"20",REGULAR_PROFILE_SYNC_MAX_RETRIES:"0",
      }});
      return JSON.parse(stdout);
    };
    const meta=key=>current.prepare("SELECT value FROM regular_profile_sync_meta WHERE key=?").get(key)?.value;
    const run=await sync();
    assert.equal(run.bootstrapping,true);
    assert.equal(run.completed,2);
    assert.equal(run.stale,1);
    assert.equal(run.deferred,1);
    assert.equal(run.backlog,0);
    assert.equal(run.coverageTotal,3);
    assert.equal(run.coveragePercent,66.6667);
    assert.equal(run.snapshotMissing,1);
    assert.equal(run.missingFromFeed,2);
    assert.equal(run.inserted,undefined,"Regular has no PvE baseline seed");
    assert.deepEqual(run,JSON.parse(meta("last_summary")));
    assert.equal(meta("feed_etag"),'"regular-feed"');
    assert.equal(meta("last_seeded_baselines"),undefined);
    assert.equal(events.filter(x=>x.path==="/regular/items").length,1);

    notModified=true;
    const before=events.length;
    add.run(814,recent,recent+1);
    const next=await sync();
    assert.equal(next.feedHttpStatus,304);
    assert.equal(next.bootstrapping,false);
    assert.equal(next.completed,1);
    assert.equal(next.deferred,1);
    assert.equal(next.coverageTotal,4);
    assert.equal(next.coveragePercent,75);
    assert.equal(next.missingFromFeed,null);
    assert.match(events[before].path,/^\/profile\/updated\.json\?v=/);
    assert.equal(events[before].etag,'"regular-feed"');
    assert.ok(events.slice(before).every(x=>x.path!=="/profile/813.json"));
    assert.deepEqual(prior.prepare("SELECT aid FROM progression_snapshots WHERE mode='regular' ORDER BY aid").all()
      .map(row=>row.aid),[811,812,814]);
    assert.equal(current.prepare("SELECT COUNT(*) AS n FROM regular_profile_sync_lease").get().n,0);
    assert.ok(events.every(x=>x.auth===null));
  } finally {server.closeAllConnections();server.close();current?.close();input.close();prior.close();removeClosedFixture(t, dir);}
});

test("native Arena capture publishes current, search and normalized history in one fenced transaction", async (t) => {
  const { existsSync, rmSync }=await import("node:fs");
  const { spawnSync }=await import("node:child_process");
  const { backup }=await import("node:sqlite");
  const { rustBackendBinary }=await import("./fixtures/rust-seasonal-http.mjs");
  const { getStore }=await import("../lib/db.ts");
  const { parseArenaProfileStats }=await import("../lib/tarkov-api.ts");
  const { decodeStorageJson }=await import("../lib/storage-json.ts");
  const binary=rustBackendBinary();
  assert.ok(existsSync(binary),"build the native backend to test full Arena capture");
  const ts=await getStore("arena");
  assert.ok(ts);
  const dir=mkdtempSync(join(tmpdir(),"native-arena-capture-"));
  const file=join(dir,"players.db"), avgPath=join(dir,"average.db");
  const old=new DatabaseSync(playersPath), average=new DatabaseSync(avgPath);
  let live;
  const version=Date.parse("2026-07-14T11:00:00Z");
  const raw=(aid,updated,nickname)=>({
    aid,updated,info:{nickname,side:"Usec",experience:30400,prestigeLevel:2},
    stat:{totalInGameTime:4200,arenaOverAllCounters:{
      UnrankedOverall:{Counters:{GamesCount:12,BestArp:2030,LongestWinStreak:3}},
      UnrankedTeamFight:{Counters:{GamesCount:12,ArenaWins:6,Kills:30,Deaths:15,DamageDealt:100.5}},
    }},
    achievements:{z:12,"10":1,"2":3,a:20},
  });
  const call=(profile,aid,expected,captured=version+9000,flags=[],env={})=>spawnSync(binary,
    ["publish-arena-profile",file,String(aid),String(expected),"--captured-at",String(captured),...flags],{
      input:JSON.stringify(profile),encoding:"utf8",timeout:8000,env:{...process.env,PATH:"",
        AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:avgPath,STORAGE_JSON_COMPRESSION:"true",...env},
    });
  const image=(db,aid)=>{
    const tables=["mode_players","arena_player_index","arena_mode_stats","arena_mode_stats_history"];
    return Object.fromEntries(tables.map(table=>[table,db.prepare("SELECT * FROM "+table+
      " WHERE aid=?"+(table==="mode_players"||table==="arena_player_index"?" AND mode='arena'":" ORDER BY arena_mode,upstream_version")
      ).all(aid).map(row=>{
        const out={...row};
        for(const key of ["stats_json","raw_json"]) if(key in out)out[key]=decodeStorageJson(out[key]);
        return out;
      })]));
  };
  try {
    await backup(old,file);
    live=new DatabaseSync(file);
    average.exec("CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER)");
    const nickname="  Arena Fixture  ";
    const at=version+10000;
    const profile=raw(91231,version-500,nickname);
    const stored=call(profile,91231,version,at);
    assert.equal(stored.status,0,stored.stderr);
    assert.deepEqual(JSON.parse(stored.stdout),{state:"updated",profileUpdatedAt:version,schemaVersion:5,currentRows:6,historyRows:6});
    const adjusted={...profile,updated:version};
    const restore=t.mock.method(Date,"now",()=>at);
    try { await ts.upsert(adjusted.aid,parseArenaProfileStats(adjusted),Object.keys(adjusted.achievements)); }
    finally {restore.mock.restore();}
    assert.deepEqual(image(live,profile.aid),image(old,profile.aid));
    assert.deepEqual(JSON.parse(live.prepare("SELECT achievements FROM mode_players WHERE mode='arena' AND aid=?").get(profile.aid).achievements),["2","10","z","a"]);
    assert.equal(average.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='arena'").get().dirty_at,at);
    const stale=call(raw(91232,version-2000,"stale"),91232,version);
    assert.deepEqual(JSON.parse(stale.stdout),{state:"stale",actualUpdatedAt:version-2000});
    assert.notEqual(call(raw(91233,version,"wrong"),91232,version).status,0);
    const broken=call({...raw(91232,version,"bad counters"),stat:{}},91232,version);
    assert.notEqual(broken.status,0);
    assert.match(broken.stderr,/counters are missing/);

    assert.deepEqual(Object.values(image(live,91232)).map(rows=>rows.length),[0,0,0,0]);

    live.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_lease(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL)");
    live.prepare("INSERT OR REPLACE INTO arena_profile_sync_lease VALUES(1,'live-run',?)").run(Date.now());
    const bad=call(raw(91234,version,"bad lease"),91234,version,at+1,["--lease-owner","dead-run"]);
    assert.notEqual(bad.status,0);
    assert.match(bad.stderr,/Arena profile sync lease was lost/);
    const limit=call(raw(91234,version,"over cap"),91234,version,at+1,[],{MAX_PLAYERS:"1"});
    assert.equal(JSON.parse(limit.stdout).state,"population_limit");
    const previousArenaName=live.prepare("SELECT nickname FROM mode_players WHERE mode='arena' AND aid=?").get(profile.aid).nickname;
    const rename=call(raw(profile.aid,version+1000,"ArenaNew"),profile.aid,version+1000,at+1001);
    assert.equal(rename.status,0,rename.stderr);
    assert.deepEqual(live.prepare("SELECT nickname FROM nickname_history WHERE mode='arena' AND aid=?").all(profile.aid).map(row=>row.nickname),[previousArenaName]);
    live.exec("CREATE TRIGGER rollback_arena_capture BEFORE INSERT ON arena_mode_stats_history WHEN NEW.arena_mode='checkpoint' BEGIN SELECT RAISE(ABORT,'forced atomic capture rollback'); END");
    const oldAliases=live.prepare("SELECT * FROM nickname_history WHERE mode='arena' AND aid=?").all(profile.aid);
    const failedRename=call(raw(profile.aid,version+2000,"ArenaFailed"),profile.aid,version+2000,at+2001);
    assert.notEqual(failedRename.status,0);
    assert.deepEqual(live.prepare("SELECT * FROM nickname_history WHERE mode='arena' AND aid=?").all(profile.aid),oldAliases);
    assert.equal(live.prepare("SELECT nickname FROM mode_players WHERE mode='arena' AND aid=?").get(profile.aid).nickname,"ArenaNew");
    const abort=call(raw(91234,version,"rollback"),91234,version,at+1,["--lease-owner","live-run"]);
    assert.notEqual(abort.status,0);
    assert.match(abort.stderr,/forced atomic capture rollback/);
    assert.deepEqual(Object.values(image(live,91234)).map(rows=>rows.length),[0,0,0,0]);
    assert.equal(average.prepare("SELECT dirty_at FROM average_publication_state WHERE scope='arena'").get().dirty_at,at+1001);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM mode_players WHERE mode='pve' AND aid=?").get(profile.aid).n,0);
  } finally { live?.close();old.close();average.close();removeClosedFixture(t, dir);}
});

test("native Arena live capture uses the fixed profile source and rechecks the lease before writing", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  const {execFile}=await import("node:child_process");
  const {rmSync}=await import("node:fs");
  const {createServer}=await import("node:http");
  const {backup}=await import("node:sqlite");
  const {promisify}=await import("node:util");
  const {getStore}=await import("../lib/db.ts");
  assert.ok(await getStore("arena"));
  const dir=mkdtempSync(join(tmpdir(),"native-arena-live-")), file=join(dir,"players.db");
  const old=new DatabaseSync(playersPath);
  let live;
  const version=Date.now()-50_000;
  const requests=[];
  const profile=(aid,updated)=>({aid,updated,info:{nickname:"Arena source",side:"Usec"},
    stat:{totalInGameTime:1800,arenaOverAllCounters:{UnrankedOverall:{Counters:{GamesCount:10,BestArp:1800}},
      UnrankedBlastGang:{Counters:{GamesCount:10,Kills:30,Deaths:15}}}}});
  const fixture=createServer((req,res)=>{
    const url=new URL(req.url ?? "/", "http://127.0.0.1");
    const aid=Number(/^\/arena\/(\d+)\.json$/.exec(url.pathname)?.[1]);
    requests.push({aid,nonce:url.searchParams.get("v"),credential:req.headers.authorization ?? null,method:req.method,
      cacheControl:req.headers["cache-control"]});
    if (aid===92101) return res.writeHead(404).end();
    if (aid===92102) return res.end(JSON.stringify(profile(aid,version-1001)));
    if (aid===92103) return res.end(JSON.stringify(profile(aid+1,version)));
    if (aid===92104) {
      live.prepare("UPDATE arena_profile_sync_lease SET owner='replaced' WHERE id=1").run();
    }
    res.end(JSON.stringify(profile(aid,version-900)));
  });
  try {
    await backup(old,file);
    live=new DatabaseSync(file);
    live.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_lease(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL)");
    live.prepare("INSERT OR REPLACE INTO arena_profile_sync_lease VALUES(1,'arena-run',?)").run(Date.now());
    await new Promise(resolve=>fixture.listen(0,"127.0.0.1",resolve));
    const sync=async(aid,owner="arena-run")=>{
      const {stdout}=await promisify(execFile)(binary,["sync-arena-profile",file,String(aid),String(version),"--lease-owner",owner],{timeout:8000,env:{
        ...process.env,PATH:"",NODE_ENV:"test",AVERAGE_PUBLICATIONS_ENABLED:"false",
        RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+fixture.address().port,
        PROFILE_REFRESH_SECRET:"do-not-forward-test-secret",
      }});
      return JSON.parse(stdout);
    };
    await assert.rejects(sync(92100,"wrong-run"),/Arena profile sync lease was lost/);
    assert.equal(requests.length,0);
    assert.deepEqual(await sync(92101),{state:"not_found"});
    assert.deepEqual(await sync(92102),{state:"stale",actualUpdatedAt:version-1001});
    await assert.rejects(sync(92103),/identity is invalid/);
    await assert.rejects(sync(92104),/Arena profile sync lease was lost/);
    const notSaved=live.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid BETWEEN 92100 AND 92104").get().n;
    assert.equal(notSaved,0);
    live.prepare("UPDATE arena_profile_sync_lease SET owner='arena-run',heartbeat_at=? WHERE id=1").run(Date.now());
    const good=await sync(92105);
    assert.deepEqual(good,{state:"updated",profileUpdatedAt:version,schemaVersion:5,currentRows:6,historyRows:6});
    assert.equal(live.prepare("SELECT profile_updated_at FROM mode_players WHERE mode='arena' AND aid=92105").get().profile_updated_at,version);
    assert.equal(live.prepare("SELECT upstream_version FROM arena_mode_stats_history WHERE arena_mode='blastGang' AND aid=92105").get().upstream_version,version);
    assert.deepEqual(requests.map(({aid})=>aid),[92101,92102,92103,92104,92105]);
    assert.ok(requests.every(x=>x.credential===null && x.method==="GET" && /^\d+$/.test(x.nonce) && x.cacheControl.includes("no-store")));
  } finally {fixture.closeAllConnections();fixture.close();live?.close();old.close();removeClosedFixture(t, dir);}
});

test("native operator profile-sync HTTP supports Regular, PvE and Arena without a Next fallback", async (t) => {
  if(process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  const {rmSync}=await import("node:fs");
  const {createServer}=await import("node:http");
  const {backup}=await import("node:sqlite");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const {getStore}=await import("../lib/db.ts");
  const {createSqliteProgressionStore}=await import("../lib/progression-db.ts");
  const {PVE_SKILL_CUTOFF_SECONDS}=await import("../lib/tarkov-api.ts");
  assert.ok(await getStore("arena"));
  assert.ok(await getStore("pve"));
  const dir=mkdtempSync(join(tmpdir(),"native-mixed-operator-"));
  const players=join(dir,"players.db"), history=join(dir,"progression.db");
  const originDb=new DatabaseSync(playersPath), past=new DatabaseSync(history);
  let live,runtime;
  const expected=Date.now()-50_000, secret="native-operator-one-test-secret-more-than-32";
  const events=[];
  const raw=(aid,version,progress)=>({aid,updated:version,info:{nickname:"Operator Profile",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:82_000,overAllCounters:{Items:[
      {Key:["Sessions","Pmc"],Value:9},{Key:["Deaths"],Value:2},{Key:["Kills"],Value:10},
    ]}}},
    skills:{Common:[{Id:"skill",Progress:progress,LastAccess:PVE_SKILL_CUTOFF_SECONDS}]},
    stat:{totalInGameTime:1800,arenaOverAllCounters:{UnrankedOverall:{Counters:{GamesCount:10,BestArp:1800}},
      UnrankedBlastGang:{Counters:{GamesCount:10,Kills:30,Deaths:15}}}}});
  const fixture=createServer((req,res)=>{
    const url=new URL(req.url ?? "/", "http://127.0.0.1");
    events.push({path:url.pathname,auth:req.headers.authorization ?? null,lease:req.headers["x-profile-refresh-run-id"]??null});
    if (url.pathname==="/regular/items") return res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:2000}]}}));
    const aid=Number(/^\/(?:profile|pve|arena)\/(\d+)\.json$/.exec(url.pathname)?.[1]);
    if (aid===93100) return res.writeHead(404).end();
    if (aid===93109) return res.writeHead(503).end();
    if (aid===93105) live.prepare("UPDATE arena_profile_sync_lease SET owner='replaced' WHERE id=1").run();
    res.end(JSON.stringify(raw(aid,aid===93103?expected-2000:expected-500,aid===93102?0:1)));
  });
  try {
    createSqliteProgressionStore(past);
    await backup(originDb,players);
    live=new DatabaseSync(players);
    live.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_lease(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL)");
    live.prepare("INSERT OR REPLACE INTO arena_profile_sync_lease VALUES(1,'arena-run',?)").run(Date.now());
    await new Promise(resolve=>fixture.listen(0,"127.0.0.1",resolve));
    runtime=await startRustBackend({
      NODE_ENV:"test",AVERAGE_PUBLICATIONS_ENABLED:"false",SQLITE_PATH:players,PROGRESSION_SQLITE_PATH:history,
      PROFILE_REFRESH_SECRET:secret,RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+fixture.address().port,
    });
    const target=runtime.base+"/api/operator/profile-refresh/sync";
    const send=(input,overrides={},suffix="")=>fetch(target+suffix,{redirect:"manual",method:"POST",
      body:typeof input==="string"?input:JSON.stringify(input),
      headers:{authorization:"Bearer "+secret,"content-type":"application/json",...overrides},
    });
    const check=async(response,status)=>{
      assert.equal(response.status,status);
      assert.equal(response.headers.get("cache-control"),"no-store");
      assert.equal(response.headers.get("referrer-policy"),"no-referrer");
      return response.json();
    };
    assert.deepEqual(await check(await send("invalid",{authorization:"Bearer wrong"}),401),{error:"Unauthorized"});
    assert.deepEqual(await check(await send("invalid"),400),{error:"Invalid JSON"});
    assert.deepEqual(await check(await send({mode:"seasonal",aid:93100,expectedUpdatedAt:expected}),400),{error:"Invalid sync payload"});
    const options=await fetch(target,{method:"OPTIONS"});
    assert.equal(options.status,204);
    assert.equal(options.headers.get("allow"),"OPTIONS, POST");
    const trailing=await send({},{},"/");
    assert.equal(trailing.status,308);
    assert.equal(trailing.headers.get("location"),"/api/operator/profile-refresh/sync");
    const run=(aid,mode,lease)=>send({aid:String(aid),expectedUpdatedAt:String(expected),mode},lease?{"x-profile-refresh-run-id":lease}:{});
    assert.deepEqual(await check(await run(93104,"arena","wrong-run"),409),{state:"stale"});
    assert.equal(events.length,0);

    assert.deepEqual(await check(await run(93100),404),{state:"not_found"});
    assert.deepEqual(await check(await run(93101),200),{state:"updated",profileUpdatedAt:expected});
    assert.deepEqual(await check(await run(93102,"pve"),200),{state:"skipped_missing_skill_date",profileUpdatedAt:expected,lastSkillAccess:null});
    assert.deepEqual(await check(await run(93107,"pve"),200),{state:"updated",profileUpdatedAt:expected});
    assert.deepEqual(await check(await run(93103,"regular"),409),{state:"stale",actualUpdatedAt:expected-2000});
    assert.deepEqual(await check(await run(93105,"arena","arena-run"),409),{state:"stale"});
    live.prepare("UPDATE arena_profile_sync_lease SET owner='arena-run',heartbeat_at=? WHERE id=1").run(Date.now());
    assert.deepEqual(await check(await run(93106,"arena","arena-run"),200),{state:"updated",profileUpdatedAt:expected,schemaVersion:5});
    assert.deepEqual(await check(await run(93109,"arena"),503),{error:"Tracked profile sync failed"});
    assert.equal(events.filter(x=>x.path==="/regular/items").length,1);
    assert.ok(events.every(x=>x.auth===null && x.lease===null));
    assert.deepEqual(past.prepare("SELECT mode,aid FROM progression_snapshots WHERE aid BETWEEN 93100 AND 93109 ORDER BY aid").all()
      .map(row=>Object.values(row)),[["regular",93101],["pve",93107]]);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid=93105").get().n,0);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats WHERE aid=93106").get().n,6);
  } finally {await runtime?.stop();fixture.closeAllConnections();fixture.close();live?.close();originDb.close();past.close();removeClosedFixture(t, dir);}
});

test("native Arena queue enforces parallel claims, versioned outcomes, cap and deadline", async (t) => {
  const binary=process.env.RUST_BACKEND_TEST_BINARY;
  if (!binary || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("full debug Rust backend and PVE_SYNC_HTTP_FIXTURE=1 required");
  const {execFile}=await import("node:child_process");
  const {rmSync}=await import("node:fs");
  const {createServer}=await import("node:http");
  const {backup}=await import("node:sqlite");
  const {promisify}=await import("node:util");
  const {getStore}=await import("../lib/db.ts");
  assert.ok(await getStore("arena"));
  const dir=mkdtempSync(join(tmpdir(),"native-arena-queue-")), file=join(dir,"players.db");
  const old=new DatabaseSync(playersPath);
  let live,inFlight=0,peak=0;
  let delayTail=false;
  const byRequest=[];
  const base=Date.now()-50_000, expected=aid=>base+(94200-aid)*10;
  const profile=(aid,updated)=>({aid,updated,info:{nickname:"Arena queue",side:"Usec"},
    stat:{totalInGameTime:1800,arenaOverAllCounters:{UnrankedOverall:{Counters:{GamesCount:10,BestArp:1800}},
      UnrankedBlastGang:{Counters:{GamesCount:10,Kills:30,Deaths:15}}}}});
  const fixture=createServer((req,res)=>{
    const url=new URL(req.url ?? "/", "http://127.0.0.1");
    const aid=Number(/^\/arena\/(\d+)\.json$/.exec(url.pathname)?.[1]);
    byRequest.push({aid,at:performance.now(),auth:req.headers.authorization ?? null,nonce:url.searchParams.get("v")});
    inFlight+=1;peak=Math.max(peak,inFlight);
    res.once("close",()=>{inFlight-=1;});
    setTimeout(()=>{
      if(res.destroyed)return;
      if(aid===94102)return res.writeHead(404).end();
      const version=expected(aid)-(aid===94103?3000:100);
      res.end(JSON.stringify(profile(aid,version)));
    },delayTail&&aid===94105?850:160).unref();
  });
  try {
    await backup(old,file);
    live=new DatabaseSync(file);
    live.exec("CREATE TABLE arena_profile_sync_queue(aid INTEGER PRIMARY KEY,feed_updated_at INTEGER NOT NULL,schema_version INTEGER NOT NULL,status TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,http_status INTEGER,error TEXT,last_run_id TEXT,updated_at INTEGER NOT NULL)");
    live.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_lease(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL)");
    const add=live.prepare("INSERT INTO arena_profile_sync_queue(aid,feed_updated_at,schema_version,status,updated_at) VALUES(?,?,?,'pending',?)");
    for(const aid of [94101,94102,94103,94104,94105,94106,94107,94108]) add.run(aid,expected(aid),aid===94107?4:5,base);
    live.exec("INSERT INTO excluded_players(aid,reason,created_at) VALUES(94106,'synthetic',1)");
    const saved=live.prepare("INSERT INTO arena_mode_stats(aid,arena_mode,upstream_version,parser_version,raw_json,fetched_at) VALUES(94108,?, ?,5,'{}', ?)");
    for(const mode of ["overall","teamFight","lastHero","checkpoint","blastGang","shootOutDuo"]) saved.run(mode,expected(94108),base+1);
    live.prepare("INSERT OR REPLACE INTO arena_profile_sync_lease VALUES(1,'already-running',?)").run(Date.now());
    await new Promise(resolve=>fixture.listen(0,"127.0.0.1",resolve));
    const drain=async(overrides={})=>{
      const {stdout}=await promisify(execFile)(binary,["drain-arena-profile-queue",file],{timeout:8000,env:{
        ...process.env,PATH:"",NODE_ENV:"test",AVERAGE_PUBLICATIONS_ENABLED:"false",
        RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+fixture.address().port,
        ARENA_PROFILE_SYNC_CONCURRENCY:"2",ARENA_PROFILE_SYNC_RPS:"20",ARENA_PROFILE_SYNC_MAX_RETRIES:"0",
        ARENA_PROFILE_SYNC_MAX_COMPLETED:"2",...overrides,
      }});
      return JSON.parse(stdout);
    };
    await assert.rejects(drain(),/another Arena profile sync is active/);
    assert.deepEqual(byRequest,[]);
    live.exec("DELETE FROM arena_profile_sync_lease WHERE id=1 AND owner='already-running'");
    const first=await drain();
    assert.deepEqual(Object.fromEntries(["attempted","completed","notFound","stale","errors","superseded","stopReason"].map(key=>[key,first[key]])),
      {attempted:4,completed:2,notFound:1,stale:1,errors:0,superseded:0,stopReason:"max_completed"});
    assert.deepEqual(byRequest.map(x=>x.aid),[94101,94102,94103,94104]);
    assert.equal(peak,2,"source concurrency must use both allowed slots and no more");
    assert.ok(byRequest[3].at-byRequest[0].at>120);
    assert.ok(byRequest.every(x=>x.auth===null && /^\d+$/.test(x.nonce)));
    const status=()=>live.prepare("SELECT aid,status,attempts FROM arena_profile_sync_queue ORDER BY aid").all().map(row=>Object.values(row));
    assert.deepEqual(status(),[[94101,"completed",1],[94102,"not_found",1],[94103,"stale",1],[94104,"completed",1],
      [94105,"pending",0],[94106,"pending",0],[94107,"pending",0],[94108,"pending",0]]);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid IN (94101,94104)").get().n,12);
    delayTail=true;
    const second=await drain({PROFILE_QUEUE_DEADLINE_MS:String(Date.now()+350),ARENA_PROFILE_SYNC_MAX_COMPLETED:"1"});
    assert.equal(second.stopReason,"max_run_ms");
    assert.equal(second.attempted,1);
    assert.deepEqual(status().find(row=>row[0]===94105),[94105,"pending",0]);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM arena_mode_stats_history WHERE aid=94105").get().n,0);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM arena_profile_sync_lease").get().n,0);
  } finally {fixture.closeAllConnections();fixture.close();live?.close();old.close();removeClosedFixture(t, dir);}
});
