import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync, existsSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { promisify } from "node:util";
import test from "node:test";
import { rustBackendBinary, startRustBackend } from "./fixtures/rust-seasonal-http.mjs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec = promisify(execFile);

test("native nickname history survives real index rotations without visits, separates scopes, and reads old snapshots", { timeout: 60000 }, async t => {
  const dir = mkdtempSync(join(tmpdir(), "nickname-history-"));
  const playersPath = join(dir,"players.db"), historyPath=join(dir,"progression.db");
  const db=new DatabaseSync(playersPath), progression=new DatabaseSync(historyPath);
  let backend, archivedBackend;
  const data = Object.create(null);
  const upstream = createServer((req,res) => {
    const path = new URL(req.url,"http://127.0.0.1").pathname;
    if (!(path in data)) return res.writeHead(404).end();
    res.setHeader("content-type","application/json");
    res.end(JSON.stringify(data[path]));
  });
  t.after(async()=>{
    await backend?.stop(); await archivedBackend?.stop(); db.close(); progression.close();
    await new Promise(resolve=>{upstream.close(resolve);upstream.closeAllConnections();});
    removeClosedFixture(t,dir);
  });
  await new Promise(resolve=>upstream.listen(0,"127.0.0.1",resolve));
  const origin=`http://127.0.0.1:${upstream.address().port}`;
  db.exec(`PRAGMA journal_mode=WAL;
     CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
     CREATE TABLE players(aid INTEGER PRIMARY KEY,nickname TEXT,fetched_at INTEGER,profile_updated_at INTEGER);
     CREATE TABLE mode_players(mode TEXT,aid INTEGER,nickname TEXT,fetched_at INTEGER,profile_updated_at INTEGER,PRIMARY KEY(mode,aid));`);
  progression.exec(`PRAGMA journal_mode=WAL;
     CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
     CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,nickname TEXT,last_seen_at INTEGER,profile_updated_at INTEGER,PRIMARY KEY(mode,cycle_id,aid));
     CREATE TABLE season_cycles(mode TEXT,cycle_id TEXT,starts_at INTEGER,PRIMARY KEY(mode,cycle_id));
     INSERT INTO season_cycles VALUES ('seasonal','current-season',1),('seasonal','other-season',1),('seasonal','kord-breach-s1',1);
     CREATE TABLE progression_snapshots(mode TEXT,cycle_id TEXT,aid INTEGER,nickname TEXT,captured_at INTEGER,profile_updated_at INTEGER);
     CREATE INDEX snapshot_identity ON progression_snapshots(mode,cycle_id,aid,captured_at);
     CREATE TABLE seasonal_profile_observations(cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,observed_at INTEGER,nickname TEXT,personal_perk_ids TEXT,PRIMARY KEY(cycle_id,aid,profile_updated_at));
     INSERT INTO seasonal_profile_observations VALUES ('current-season',1,1,6,'ArchiveOnly','[]'), ('current-season',1,2,7,'SeasonSnapshot','[]'), ('current-season',1,3,8,'ArchiveOnly','[]'), ('other-season',1,4,50,'OtherArchive','[]'), ('current-season',2,5,50,'AnotherPlayer','[]');
     INSERT INTO progression_snapshots VALUES ('regular','persistent',1,'Исторический',10,10), ('regular','persistent',1,'Исторический',11,11), ('regular','persistent',1,'Unknown',20,20), ('pve','persistent',1,'PveSnapshot',10,10), ('seasonal','current-season',1,'SeasonSnapshot',10,10),('seasonal','other-season',1,'OtherSecret',10,10),('seasonal','kord-breach-s1',1,'PublishedArchiveName',12,12);
     INSERT INTO player_profiles VALUES ('seasonal','other-season',1,'OtherOnly',50,50);`);
  const env={PATH:"",SQLITE_PATH:playersPath,PROGRESSION_SQLITE_PATH:historyPath, NODE_ENV:"test",ADMIN_ANALYTICS_SQLITE_PATH:join(dir,"analytics.db"),
    PLAYER_INDEX_URL:origin+"/regular",PVE_PLAYER_INDEX_URL:origin+"/pve",ARENA_PLAYER_INDEX_URL:origin+"/arena",NIGHT_RANGES_ENABLED:"false",
    SEASONAL_CYCLE_ID:"current-season",SEASONAL_STARTS_AT:"2020-01-01",SEASONAL_ENDS_AT:"",SEASONAL_ENABLED:"true",SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json"};
  const modes=["regular","pve","arena","seasonal"];
  // Five observations, including the first nickname coming back. None of
  // these were a profile request. Only the normal CLI index sync ran.
  for (const suffix of ["First","Second","Third","Fourth","First"]) {
    for (const mode of modes) {
      const prefix={regular:"Pvp",pve:"Pve",arena:"Arena",seasonal:"S"}[mode];
      data["/"+mode]={1:prefix+suffix,2:"Unchanged"};
      const flags=mode==="seasonal"?["--url",origin+"/seasonal"]:[];
      const {stdout}=await exec(rustBackendBinary(),["sync-nickname-index",mode,"--force",...flags],{env,timeout:10000});
      assert.equal(JSON.parse(stdout).inserted,2,mode);
    }
  }
  for (const connection of [db,progression]) {
    assert.equal(connection.prepare("SELECT COUNT(*) AS n FROM nickname_history WHERE aid=2").get().n,0,"do not store every unchanged name");
  }
  // Collector-only prewarm is allowed, but must never publish hidden names.
  data["/seasonal"]={1:"NotPublic",2:"HiddenSecond"};
  await exec(rustBackendBinary(),["sync-nickname-index","seasonal","--force","--url",origin+"/seasonal"],{env:{...env,SEASONAL_ENABLED:"false",SEASONAL_CYCLE_ID:"other-season"},timeout:10000});
  assert.deepEqual(progression.prepare("SELECT cycle_id FROM nickname_history_public_cycles ORDER BY cycle_id").all().map(row=>row.cycle_id),["current-season"]);
  backend=await startRustBackend(env);
  const url=(mode,aid=1,cycle=mode==="seasonal"?"current-season":null)=>`${backend.base}/api/player/nickname-history?mode=${mode}&aid=${aid}${cycle?`&cycle=${cycle}`:""}`;
  const read=async(mode,aid=1,cycle=undefined)=>{
    const response=await fetch(url(mode,aid,cycle)); assert.equal(response.status,200,mode);
    assert.equal(response.headers.get("cache-control"),"no-store"); return await response.json();
  };
  const global = await read("regular");
  assert.deepEqual(await read("pve"),global);
  assert.deepEqual(await read("seasonal"),global);
  assert.deepEqual(await read("arena"),global);
  const expected = ["Исторический","PveSnapshot","SeasonSnapshot","ArchiveOnly","PublishedArchiveName"];
  for(const prefix of ["Pvp","Pve","S","Arena"]) for(const suffix of ["First","Second","Third","Fourth"]) expected.push(prefix+suffix);
  assert.deepEqual([...global.names].sort(),expected.sort(),"one account across all four modes, no hidden seasons or foreign AID aliases");
  assert.deepEqual(await read("arena",2),{names:["Unchanged","AnotherPlayer"],truncated:false});
  assert.deepEqual(await read("regular",999),{names:[],truncated:false});
  // A later download of a directory whose source version is known to be
  // older must not create a false newest observation. No global current
  // name is claimed; each mode's own saved nickname is untouched.
  db.exec(`INSERT INTO players VALUES(3,'OldShared',1700000000000,1700000000000);
    INSERT INTO mode_players VALUES('pve',3,'NewShared',1710000000000,1710000000000);
    INSERT INTO player_index VALUES(3,'OldShared','oldshared',1999999999999);
    INSERT OR REPLACE INTO player_index_meta(key,value) VALUES('synced_at','1999999999999'),('last_modified','2023-01-01T00:00:00Z');`);
  const newer = await read("regular",3);
  assert.deepEqual(newer.names,["NewShared","OldShared"],"known source version wins over a later download of older data");
  assert.deepEqual(await read("pve",3),newer);assert.deepEqual(await read("seasonal",3),newer);assert.deepEqual(await read("arena",3),newer);
  assert.equal((await fetch(url("seasonal",1,"other-season"))).status,404,"unpublished cycle is not public");
  assert.equal((await fetch(url("arena",1,"current-season"))).status,400,"no cross-scope data");
  assert.equal((await fetch(url("seasonal",1,null))).status,400);
  assert.equal((await fetch(url("unknown"))).status,400);
  assert.equal((await fetch(url("pve"),{method:"POST"})).status,405);
  db.exec("INSERT INTO excluded_players VALUES (1)");
  for (const mode of modes) assert.deepEqual(await read(mode),{names:[],truncated:false});
  db.exec("DELETE FROM excluded_players WHERE aid=1");
  db.exec("ALTER TABLE excluded_players RENAME TO fixture_missing_moderation");
  assert.equal((await fetch(url("arena"))).status,503,"missing moderation schema must not disclose names");
  db.exec("ALTER TABLE fixture_missing_moderation RENAME TO excluded_players");
  progression.exec("ALTER TABLE excluded_players RENAME TO fixture_missing_moderation");
  assert.equal((await fetch(url("seasonal"))).status,503);
  progression.exec("ALTER TABLE fixture_missing_moderation RENAME TO excluded_players");
  archivedBackend=await startRustBackend({...env,SEASONAL_ENABLED:"false"});
  assert.equal((await fetch(url("seasonal").replace(backend.base,archivedBackend.base))).status,404);
  progression.exec("ALTER TABLE seasonal_profile_observations RENAME TO fixture_full_observations; CREATE TABLE seasonal_profile_observations(cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,personal_perk_ids TEXT,PRIMARY KEY(cycle_id,aid,profile_updated_at))");
  const withoutArchive = await read("seasonal");
  assert.ok(!withoutArchive.names.includes("ArchiveOnly") && withoutArchive.names.includes("SeasonSnapshot"),"old perks-only archive is optional");
  const archivedGlobal=await fetch(url("regular").replace(backend.base,archivedBackend.base)).then(r=>r.json());
  assert.ok(archivedGlobal.names.includes("SFirst") && archivedGlobal.names.includes("PublishedArchiveName") && !archivedGlobal.names.includes("OtherSecret"),"previously published cycles remain part of the shared EFT history but private ones stay excluded");
  assert.ok(existsSync(historyPath));
});
