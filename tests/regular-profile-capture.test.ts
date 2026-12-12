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

test("Regular persistence is resilient publicly, strict operationally, and captures cache hits", async () => {
  const first = snapshot(1_700_000_000_000, 10);
  const originalError = console.error;
  console.error = () => {};
  try {
    assert.equal(await persistRegularProfileSnapshot(first), null);
  } finally {
    console.error = originalError;
  }
  const players = new DatabaseSync(playersPath);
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

test("native player publication updates real search/index and regular owners without crossing modes", async () => {
  const { existsSync, rmSync } = await import("node:fs");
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
    await parity("regular",{...row("next",version+1000),achievements:{z:12}},version+1010);
    assert.deepEqual(native.prepare("SELECT ach_id FROM regular_risk_achievement_owners WHERE aid=?").all(aid).map(row=>row.ach_id),["z"]);
    assert.equal(result(call("regular",row("excluded",version,true,tombstone))).state,"excluded");
    assert.deepEqual(Object.values(inspect(native,tombstone)).map(rows=>rows.length),[0,0,0,0,0]);
    assert.equal(result(call("regular",row("cap",version,true,blocked),version,"false",file,"1")).state,"population_limit");
    const unchanged=inspect(native);
    native.exec("CREATE TRIGGER reject_native_index BEFORE UPDATE ON player_index WHEN NEW.nickname='blocked rename' BEGIN SELECT RAISE(ABORT,'index failure'); END");
    const failure=call("regular",row("blocked rename",version+2000));
    assert.equal(failure.status,1);
    assert.match(failure.stderr,/index failure/);
    assert.deepEqual(inspect(native),unchanged,"player, search and owner changes roll back together");
    assert.equal(call("regular",row("missing schema"),version,"false",missing).status,1);
    assert.equal(existsSync(missing),false);
  } finally {Date.now=now;native?.close();reference.close();rmSync(dir,{recursive:true,force:true});}
});
