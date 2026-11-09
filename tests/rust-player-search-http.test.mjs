import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { startRustBackend, waitForCondition } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({ resolve(specifier, context, next) {
  if (specifier === "next/server") return next("next/server.js", context);
  if (specifier.startsWith("@/")) return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
  try { return next(specifier, context); } catch (error) {
    if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return next(`${specifier}.ts`, context);
    throw error;
  }
}});

test("TS grouping oracle keeps exact ties, Unicode stored names and bounded order", async () => {
  const { groupPlayerSearchResults } = await import("../lib/player-search.ts");
  const names = ["ab_", "ab-", "ab0", "aba", "abé", "abe\u0301", "abЯ", "ab😀", "ab𐐀", "AB", "ab"];
  const matches = names.map((name, index) => ({ aid: index + 1, name, mode: "regular", cycleId: "persistent" }));
  const all = groupPlayerSearchResults(matches, "ab", 20);
  assert.deepEqual(all.slice(0,2).map(row => row.aid), [10,11]);
  assert.equal(all.length, names.length);
  assert.deepEqual(groupPlayerSearchResults(matches, "ab", 4), all.slice(0,4));
  const accent = all.find(row => row.name === "abé");
  const combining = all.find(row => row.name === "abe\u0301");
  assert.ok(accent && combining);
  assert.ok(all.some(row => row.name === "abЯ"));
  assert.ok(all.some(row => row.name === "ab😀"));
  assert.ok(all.some(row => row.name === "ab𐐀"));
});

test("native player search matches the actual TS handler across modes, grouping, validation and failure", { timeout: 60000 }, async t => {
  const directory = mkdtempSync(join(tmpdir(), "rust-player-search-"));
  const env = { NODE_ENV:"test", SQLITE_PATH:join(directory,"players.db"), PROGRESSION_SQLITE_PATH:join(directory,"seasonal.db"), ADMIN_ANALYTICS_SQLITE_PATH:join(directory,"analytics.db"), OBSERVABILITY_SAMPLE_RATE:"0", TRUSTED_IP_HEADER:"x-real-ip", SEASONAL_ENABLED:"true", SEASONAL_CYCLE_ID:"search-cycle", SEASONAL_STARTS_AT:"2020-01-01", SEASONAL_ENDS_AT:"", SEASONAL_COLLECTION_SOURCE:"operator", SEASONAL_UPSTREAM_CONTRACT:"direct_profile", SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json" };
  const saved = Object.fromEntries(Object.keys(env).map(key => [key, process.env[key]]));
  Object.assign(process.env,env);
  const { GET } = await import("../app/api/player/search/route.ts");
  const { getPlayerIndexStore } = await import("../lib/db.ts");
  const { NextRequest } = await import("next/server");
  for (const mode of ["regular","pve","arena"]) await getPlayerIndexStore(mode);
  const db = new DatabaseSync(env.SQLITE_PATH);
  const season = new DatabaseSync(env.PROGRESSION_SQLITE_PATH);
  season.exec(`CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE seasonal_player_index(cycle_id TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT,synced_at INTEGER,PRIMARY KEY(cycle_id,aid)); CREATE TABLE seasonal_player_index_meta(cycle_id TEXT,key TEXT,value TEXT,PRIMARY KEY(cycle_id,key)); CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,PRIMARY KEY(mode,cycle_id,aid));`);
  const regular = db.prepare("INSERT INTO player_index(aid,nickname,nickname_lower,synced_at)VALUES(?,?,?,1)");
  const pve = db.prepare("INSERT INTO pve_player_index(mode,aid,nickname,nickname_lower,synced_at)VALUES('pve',?,?,?,1)");
  const arena = db.prepare("INSERT INTO arena_player_index(mode,aid,nickname,nickname_lower,synced_at)VALUES('arena',?,?,?,1)");
  const seasonal = season.prepare("INSERT INTO seasonal_player_index(cycle_id,aid,nickname,nickname_lower,synced_at)VALUES('search-cycle',?,?,?,1)");
  const varied = ["ab", "Ab", "ab_", "ab-", "ab0", "aba", "abz", "abé", "abe\u0301", "abЯ", "ab😀", "ab𐐀", "abZed", "abZZ"];
  varied.forEach((name,index) => { regular.run(index+1, `ab${String(index).padStart(2,"0")}`, `ab${String(index).padStart(2,"0")}`); pve.run(index+1,name,name.trim().toLowerCase()); });
  regular.run(30,"Ab","ab"); arena.run(30,"other","other"); seasonal.run(30,"сезон","сезон");
  seasonal.run(31,"AbSeason","abseason");
  regular.run(40,"abneedle","abneedle"); pve.run(40,"e\u0301clair","e\u0301clair"); arena.run(40,"яблоко","яблоко"); seasonal.run(40,"😀","😀");
  regular.run(41,"absupplement","absupplement"); pve.run(41,"𐐀","𐐨"); arena.run(41,"éclair","éclair"); seasonal.run(41,"абв","абв");
  db.exec("INSERT INTO excluded_players VALUES(2,'fixture',1)");
  const { getAnalyticsStore } = await import("../lib/admin/analytics-db.ts");
  await getAnalyticsStore();
  const instances = []; let server;
  t.after(async () => { for (const instance of instances) await instance.stop(); db.close(); season.close(); for (const [key,value] of Object.entries(saved)) value === undefined ? delete process.env[key] : process.env[key]=value; try { rmSync(directory,{recursive:true,force:true}); } catch {} });
  server = await startRustBackend(env); instances.push(server);
  let request = 0;
  async function parity(query) {
    const headers = {"x-real-ip":`fixture-${++request}`};
    const ts = await GET(new NextRequest(`http://localhost/api/player/search?${query}`,{headers}));
    const native = await fetch(`${server.base}/api/player/search?${query}`,{headers,signal:AbortSignal.timeout(10000)});
    assert.equal(native.status,ts.status,query);
    assert.equal(native.headers.get("cache-control"),ts.headers.get("cache-control"),query);
    assert.deepEqual(await native.json(),await ts.json(),query);
  }
  for (const query of ["name=ab", "name=ab&mode=all", "name=ab&mode=regular", "name=ab&mode=pve", "name=ab&mode=arena", "name=ab&mode=seasonal", "name=abneedle&mode=all", "name=absupplement&mode=all", "name=%20Ab%20", "name=", "name=ab&name=ab", "name=ab&mode=pve&mode=arena", "name=ab&mode=PVE", "name=1234567890123456", "name=%C3%A9"]) await parity(query);
  await waitForCondition(() => {
    const analytics = new DatabaseSync(env.ADMIN_ANALYTICS_SQLITE_PATH, {readOnly:true});
    try {
      analytics.exec("PRAGMA busy_timeout = 100");
      return analytics.prepare("SELECT COUNT(*) AS n FROM request_events WHERE operation='player_search' AND aid=40 AND nickname='abneedle' AND outcome='success'").get().n >= 2;
    } catch (error) {
      if (error.errcode === 5) return false;
      throw error;
    } finally { analytics.close(); }
  }, "TS and native analytics preserve the exact matching identity");
  const missingPath = join(directory,"never-created.db");
  const missing = await startRustBackend({...env, SQLITE_PATH:missingPath}); instances.push(missing);
  const unavailable = await fetch(`${missing.base}/api/player/search?name=ab&mode=regular`,{headers:{"x-real-ip":"fresh"},signal:AbortSignal.timeout(10000)});
  assert.equal(unavailable.status,503);
  assert.equal(existsSync(missingPath),false,"read-only search must not create the database");
  db.exec("ALTER TABLE arena_player_index RENAME TO unavailable_arena_player_index");
  try {
    await parity("name=ab&mode=all"); await parity("name=ab&mode=arena");
    db.exec("CREATE TABLE arena_player_index_previous AS SELECT * FROM unavailable_arena_player_index");
    await parity("name=ab&mode=arena");
    await parity("name=ab&mode=all");
  } finally { db.exec("DROP TABLE IF EXISTS arena_player_index_previous; ALTER TABLE unavailable_arena_player_index RENAME TO arena_player_index"); }
  db.exec("ALTER TABLE excluded_players RENAME TO temporarily_missing_tombstones");
  try { await parity("name=ab&mode=regular"); } finally { db.exec("ALTER TABLE temporarily_missing_tombstones RENAME TO excluded_players"); }
});
