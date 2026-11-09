import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";
registerHooks({ resolve(specifier, context, next) {
  if (specifier === "next/server") return next("next/server.js", context);
  if (specifier.startsWith("@/")) return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
  try { return next(specifier, context); } catch (error) { if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return next(`${specifier}.ts`, context); throw error; }
} });
const { NextRequest } = await import("next/server.js");
const { GET } = await import("../app/api/leaderboard/route.ts");
const { leaderboardScopeConfigs } = await import("../lib/leaderboard/config.ts");
const { initializeLeaderboardSchema, publishLeaderboardScope } = await import("../lib/leaderboard/publication.ts");
const { materializeCandidate } = await import("../lib/leaderboard/materialize.ts");

test(process.env.LEADERBOARD_TS_ONLY === "1" ? "TypeScript leaderboard HTTP oracle smoke" : "native no-subject pages match the real TypeScript route and publication writer", { timeout: 60000 }, async t => {
  const dir = mkdtempSync(join(tmpdir(), "native-leaderboard-"));
  const env = { SQLITE_PATH: join(dir,"players.db"), PROGRESSION_SQLITE_PATH: join(dir,"progression.db"), LEADERBOARD_SQLITE_PATH: join(dir,"leaderboards.db"), LEADERBOARD_ENABLED:"true", LEADERBOARD_ACTIVITY_CUTOFF_MS:"100", LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS:"100", SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:"cycle-1", SEASONAL_STARTS_AT:"0.001", SEASONAL_ENDS_AT:"", SEASONAL_COLLECTION_SOURCE:"operator", SEASONAL_UPSTREAM_CONTRACT:"direct_profile", ARENA_UI_UPSTREAM:"web:3000" };
  const previous = Object.fromEntries(Object.keys(env).map(key => [key, process.env[key]])); Object.assign(process.env,env);
  const handles = [], servers = [];
  t.after(async () => { for (const s of servers.reverse()) await s.stop(); for (const h of handles.reverse()) h.close(); for (const [k,v] of Object.entries(previous)) { if (v === undefined) delete process.env[k]; else process.env[k]=v; } try { rmSync(dir,{recursive:true,force:true}); } catch {} });
  const players = new DatabaseSync(env.SQLITE_PATH); handles.push(players); players.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
  const progression = new DatabaseSync(env.PROGRESSION_SQLITE_PATH); handles.push(progression); progression.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,confirmed_banned INTEGER)");
  const publication = new DatabaseSync(env.LEADERBOARD_SQLITE_PATH); handles.push(publication); initializeLeaderboardSchema(publication);
  const formula = { killsWeight:.4,kdWeight:.3,killsPerMatchWeight:.3,smoothing:20,referenceTotalKills:500,referenceKillsPerMatch:1,referenceDeathsPerMatch:.5 };
  const configs = leaderboardScopeConfigs();
  for (const config of configs) {
    const candidates = Array.from({length:12}, (_, i) => materializeCandidate({ aid:i+1,nickname:`Player ${i+1}`,sourceUpdatedAt:1,parserVersion:0,activityAt:101,activitySource:"skill",matches:i===11?2:20,kills:120-i*3,deaths:10+i,hours:500+i,currentArp:1000-i,bestArp:1500-i }, {config,formula}));
    const tabs = configs.filter(c => c.mode === "arena").map(c => ({mode:c.arenaMode,knownMatchProfiles:12}));
    publishLeaderboardScope(publication,config.scope,{formulaVersion:2,params:{...config,formula},meta:{arenaTabs:tabs}},candidates.map(c=>c.member),candidates.flatMap(c=>c.orders),Date.now()-100,Date.now()-50);
  }
  players.exec("INSERT INTO excluded_players VALUES (2)"); progression.exec("INSERT INTO excluded_players VALUES (3); INSERT INTO player_profiles VALUES ('seasonal','cycle-1',4,1)");
  const typescript = await startTsGetAdapter(GET,NextRequest); servers.push(typescript);
  // A TS-only smoke run exercises the oracle when a native toolchain is unavailable.
  const native = process.env.LEADERBOARD_TS_ONLY === "1" ? typescript : await startRustBackend(env);
  if (native !== typescript) servers.push(native);
  async function pair(q, expected=200, instance=native) {
    const path = `/api/leaderboard${q?`?${q}`:""}`;
    const b = await fetch(typescript.base+path), bv = await b.json();
    assert.equal(b.status,expected,q);
    if (instance !== typescript) {
      const a = await fetch(instance.base+path), av = await a.json();
      assert.equal(a.status,expected,q); assert.deepEqual(av,bv,q);
      for (const h of ["cache-control","retry-after"]) assert.equal(a.headers.get(h),b.headers.get(h),`${q} ${h}`);
    }
    return bv;
  }
  for (const mode of ["regular","pve","pvp-season",...configs.filter(c=>c.mode==="arena").map(c=>`arena&arenaMode=${c.arenaMode}`)]) {
    for (const sort of ["primary","score","kd","killsPerMatch","kills","hours"]) for (const dir of ["asc","desc"]) await pair(`mode=${mode}&sort=${sort}&dir=${dir}&limit=5`);
  }
  for (const q of ["", "mode=regular&mode=pve", "m%6fde=pve&sort=k%64&limit=2", "arenaMode=ignored", "mode=wat", "mode=arena&arenaMode=bad", "mode=pvp-season&cycle=old", "mode=pve&cycle=x", "sort=bad", "dir=bad", "limit=0", "limit=01", "limit=501"]) await pair(q, /mode=wat|arenaMode=bad|cycle=old|cycle=x|sort=bad|dir=bad|limit=0|limit=501/.test(q)?400:200);
  players.exec("DELETE FROM excluded_players WHERE aid=2; INSERT INTO excluded_players VALUES (5)"); await pair("mode=regular&sort=primary");
  progression.exec("DELETE FROM excluded_players WHERE aid=3; INSERT INTO excluded_players VALUES (6)"); await pair("mode=pvp-season&sort=primary");
  publication.exec(`UPDATE leaderboard_current SET generated_at=${Date.now()-27*60*60_000} WHERE scope='regular'`); await pair("mode=regular");
  publication.exec("UPDATE leaderboard_state SET last_error='failed' WHERE scope='regular'"); await pair("mode=regular");
  publication.exec("UPDATE leaderboard_generations SET params_json='{}' WHERE scope='regular'"); await pair("mode=regular",503);
  players.exec("DROP TABLE excluded_players");
  assert.equal((await pair("mode=pve",503)).error, "Leaderboard is temporarily unavailable");
  const missing = {...env, LEADERBOARD_SQLITE_PATH:join(dir,"missing","leaderboards.db")};
  process.env.LEADERBOARD_SQLITE_PATH = missing.LEADERBOARD_SQLITE_PATH;
  const missingNative = process.env.LEADERBOARD_TS_ONLY === "1" ? typescript : await startRustBackend(missing);
  if (missingNative !== typescript) servers.push(missingNative);
  assert.equal((await pair("mode=regular",503,missingNative)).error, "Leaderboard has not been published");
  process.env.LEADERBOARD_SQLITE_PATH = env.LEADERBOARD_SQLITE_PATH;
});
