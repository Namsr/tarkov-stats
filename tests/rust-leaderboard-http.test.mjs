import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "next/server") return next("next/server.js", context);
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(specifier.slice(2) + ".ts")).href };
    }
    try {
      return next(specifier, context);
    } catch (error) {
      if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return next(specifier + ".ts", context);
      throw error;
    }
  },
});

const { NextRequest } = await import("next/server.js");
const { GET } = await import("../app/api/leaderboard/route.ts");
const { leaderboardScopeConfigs } = await import("../lib/leaderboard/config.ts");
const { initializeLeaderboardSchema, publishLeaderboardScope } = await import("../lib/leaderboard/publication.ts");
const { materializeCandidate } = await import("../lib/leaderboard/materialize.ts");

// TS-only is for local oracle checks when a native compiler is unavailable.
// npm test and Linux CI run the actual differential test by default.
const tsOnly = process.env.LEADERBOARD_TS_ONLY === "1";
const name = tsOnly ? "TypeScript leaderboard HTTP oracle smoke" : "native published pages match the real TypeScript route";
test(name, { timeout: 90_000 }, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "native-leaderboard-"));
  const env = {
    SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"),
    LEADERBOARD_SQLITE_PATH: join(dir, "leaderboards.db"),
    LEADERBOARD_ENABLED: "true",
    LEADERBOARD_ACTIVITY_CUTOFF_MS: "0x64",
    LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "100",
    LEADERBOARD_ARP_SEASON_ID: " fixture-season ",
    LEADERBOARD_ARP_SEASON_CONFIRMED: "true",
    SEASONAL_ENABLED: "true",
    SEASONAL_CYCLE_ID: "cycle-1",
    SEASONAL_STARTS_AT: "0.101",
    SEASONAL_ENDS_AT: "",
    SEASONAL_COLLECTION_SOURCE: "operator",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    ARENA_UI_UPSTREAM: "web:3000",
  };
  const previous = Object.fromEntries(Object.keys(env).map((key) => [key, process.env[key]]));
  Object.assign(process.env, env);
  const handles = [];
  const servers = [];
  t.after(async () => {
    for (const server of servers.reverse()) await server.stop();
    for (const handle of handles.reverse()) handle.close();
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    try { rmSync(dir, { recursive: true, force: true }); }
    catch { /* The cached TypeScript SQLite handle can retain a Windows file lock. */ }
  });

  const players = new DatabaseSync(env.SQLITE_PATH);
  handles.push(players);
  players.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
  const progression = new DatabaseSync(env.PROGRESSION_SQLITE_PATH);
  handles.push(progression);
  progression.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,confirmed_banned INTEGER)");
  progression.exec(`CREATE TABLE season_cycles(mode TEXT,cycle_id TEXT,starts_at INTEGER,ends_at INTEGER,enabled INTEGER);
    INSERT INTO season_cycles VALUES('seasonal','other-cycle',50,99,1),('seasonal','hidden',25,NULL,0),('seasonal','future',150,NULL,1)`);
  const publication = new DatabaseSync(env.LEADERBOARD_SQLITE_PATH);
  handles.push(publication);
  initializeLeaderboardSchema(publication);
  const formula = {
    killsWeight: 0.4, kdWeight: 0.3, killsPerMatchWeight: 0.3,
    smoothing: 20, referenceTotalKills: 500, referenceKillsPerMatch: 1, referenceDeathsPerMatch: 0.5,
  };
  const configs = leaderboardScopeConfigs();
  const arenaTabs = configs.filter((config) => config.arenaPeriod === "after-pve")
    .map((config) => ({ mode: config.arenaMode, knownMatchProfiles: 12 }));
  const archive = { ...configs.find(c => c.mode === "pvp-season"), scope: "seasonal:other-cycle", cycleId: "other-cycle", activityCutoffMs: 100 };
  for (const config of [...configs, archive]) {
    const candidates = Array.from({ length: 12 }, (_, i) => materializeCandidate({
      aid: i + 1, nickname: "Player " + (i + 1), sourceUpdatedAt: 1, parserVersion: 0,
      activityAt: 101, activitySource: "skill", matches: i === 11 ? 2 : 20,
      kills: 120 - i * 3, deaths: 10 + i, hours: 500 + i, currentArp: 1000 - i, bestArp: 1500 - i,
      prestige: i % 3,
    }, { config, formula }));
    publishLeaderboardScope(publication, config.scope, {
      formulaVersion: 2, params: { ...config, formula }, meta: { arenaTabs: config.mode === "arena" ? arenaTabs : null },
    }, candidates.map((candidate) => candidate.member), candidates.flatMap((candidate) => candidate.orders), Date.now() - 100, Date.now() - 50);
  }
  publication.exec("UPDATE leaderboard_members SET stats_json=json_remove(stats_json,'$.prestige') WHERE scope='pve' AND aid=1");
  publication.exec("UPDATE leaderboard_members SET stats_json=json_set(stats_json,'$.prestige',CAST(3 AS REAL)) WHERE scope='pve' AND aid=3");
  players.exec("INSERT INTO excluded_players VALUES (2)");
  progression.exec("INSERT INTO excluded_players VALUES (2), (3); INSERT INTO player_profiles VALUES ('seasonal','cycle-1',4,1), ('seasonal','other-cycle',5,1)");

  const typescript = await startTsGetAdapter(GET, NextRequest);
  servers.push(typescript);
  const native = tsOnly ? typescript : await startRustBackend(env);
  if (!tsOnly) servers.push(native);

  async function compare(query, expected = 200, instance = native) {
    const path = "/api/leaderboard" + (query ? "?" + query : "");
    const reference = await fetch(typescript.base + path, { signal: AbortSignal.timeout(10000) });
    assert.equal(reference.status, expected, query);
    const data = await reference.json();
    if (!tsOnly) {
      const actual = await fetch(instance.base + path, { signal: AbortSignal.timeout(10000) });
      assert.equal(actual.status, expected, query);
      assert.deepEqual(await actual.json(), data, query);
      for (const header of ["content-type", "cache-control", "retry-after"]) {
        assert.equal(actual.headers.get(header), reference.headers.get(header), query + " " + header);
      }
    }
    return data;
  }

  for (const config of configs) {
    const scope = "mode=" + config.mode + (config.arenaMode
      ? "&arenaMode=" + config.arenaMode + "&arenaPeriod=" + config.arenaPeriod : "");
    for (const sort of ["primary", "score", "kd", "killsPerMatch", "kills", "hours"]) {
      for (const direction of ["asc", "desc"]) await compare(scope + "&sort=" + sort + "&dir=" + direction + "&limit=5");
    }
  }
  for (const query of ["mode=regular&mode=pve", "m%6fde=pve&sort=k%64&limit=2", "arenaMode=ignored", "mode=pvp-season&cycle=cycle-1"]) {
    await compare(query);
  }
  for (const query of ["mode=wat", "mode=arena&arenaMode=bad", "mode=pvp-season&cycle=old", "mode=pve&cycle=x",
    "mode=arena&arenaPeriod=unknown", "mode=regular&arenaPeriod=after-pve", "mode=arena&arenaPeriod=",
    "mode=pvp-season&cycle=%20cycle-1", "sort=bad", "dir=bad", "limit=0", "limit=01", "limit=501"]) {
    await compare(query, 400);
  }
  const regular = await compare("");
  assert.equal(regular.meta.rankedCount, 10);
  assert.equal(regular.meta.groupCount, 1);
  assert.equal(regular.subject, null);
  assert.equal(regular.around, null);
  assert.deepEqual(regular.top.map((row) => row.position), Array.from({ length: 10 }, (_, i) => i + 1));
  const arena = await compare("mode=arena");
  assert.equal(arena.meta.arenaPeriod, "after-pve");
  assert.deepEqual(arena, await compare("mode=arena&arenaPeriod=after-pve"));
  assert.equal((await compare("mode=arena&arenaPeriod=before-pve")).meta.arenaPeriod, "before-pve");
  assert.ok(arena.meta.arenaTabs.every((tab) => tab.knownMatchProfiles === 11));
  const pve = await compare("mode=pve&sort=hours");
  assert.equal(pve.top.find((row) => row.aid === 1).stats.prestige, null);
  assert.equal(pve.top.find((row) => row.aid === 3).stats.prestige, 3);
  assert.equal(pve.top.find((row) => row.aid === 12).groupStart, pve.meta.rankedCount + 1);
  assert.ok(regular.top.every((row) => row.primaryRank === row.position));
  // An alternate sort can still contain a member without a published primary ordinal.
  publication.exec("DELETE FROM leaderboard_order WHERE scope='pve' AND sort='primary' AND aid=1");
  const alternate = await compare("mode=pve&sort=hours");
  assert.equal(alternate.top.find((row) => row.aid === 1).primaryRank, null);
  assert.ok((await compare("mode=pve")).top.every((row) => row.aid !== 1));
  // The default top page may now be cached. An external write on the same
  // generation/timestamp must invalidate a reused SQLite reader too.
  const hot = await compare("mode=regular");
  const first = hot.top[0];
  publication.prepare("UPDATE leaderboard_members SET nickname=? WHERE scope='regular' AND aid=?").run("changed without republish", first.aid);
  assert.equal((await compare("mode=regular")).top[0].nickname,"changed without republish");
  publication.prepare("UPDATE leaderboard_members SET nickname=? WHERE scope='regular' AND aid=?").run(first.nickname, first.aid);
  assert.equal((await compare("mode=regular")).top[0].nickname,first.nickname);
  const archived = await compare("mode=pvp-season&cycle=other-cycle&sort=hours");
  assert.equal(archived.meta.cycleId, "other-cycle");
  assert.ok(archived.top.some(row => row.aid === 4));
  assert.ok(archived.top.every(row => ![2, 3, 5].includes(row.aid)));
  await compare("mode=pvp-season&cycle=hidden", 400);
  await compare("mode=pvp-season&cycle=future", 400);
  const seasonal = await compare("mode=pvp-season");
  assert.equal(seasonal.meta.cycleId, "cycle-1");
  assert.ok(seasonal.top.some((row) => row.aid === 5));
  assert.ok(seasonal.top.every((row) => ![2, 3, 4].includes(row.aid)));

  players.exec("DELETE FROM excluded_players WHERE aid=2; INSERT INTO excluded_players VALUES (5)");
  assert.ok((await compare("mode=regular")).top.every((row) => row.aid !== 5));
  progression.exec("DELETE FROM excluded_players WHERE aid=3; INSERT INTO excluded_players VALUES (6)");
  assert.ok((await compare("mode=pvp-season")).top.every((row) => ![2, 4, 5, 6].includes(row.aid)));
  // Give Next a fresh publication handle for each attachment attempt. The
  // native request runs first so the oracle cannot create a file for it.
  const missingAttachments = [
    { mode: "regular", key: "SQLITE_PATH", path: join(dir, "missing-players.db"), nextCreates: true },
    { mode: "pvp-season", key: "PROGRESSION_SQLITE_PATH", path: join(dir, "missing-progression.db"), nextCreates: true },
    { mode: "pvp-season", key: "PROGRESSION_SQLITE_PATH", path: join(dir, "missing", "progression.db"), nextCreates: false },
  ];
  for (const [i, { mode, key, path, nextCreates }] of missingAttachments.entries()) {
    const caseEnv = { ...env, [key]: path, LEADERBOARD_SQLITE_PATH: join(dir, "attachment-case-" + i + ".db") };
    publication.prepare("VACUUM INTO ?").run(caseEnv.LEADERBOARD_SQLITE_PATH);
    Object.assign(process.env, caseEnv);
    const route = "/api/leaderboard?mode=" + mode;
    if (!tsOnly) {
      const instance = await startRustBackend(caseEnv);
      servers.push(instance);
      const actual = await fetch(instance.base + route, { signal: AbortSignal.timeout(10000) });
      assert.equal(actual.status, 503);
      assert.equal((await actual.json()).error, "Leaderboard has not been published");
      assert.equal(existsSync(path), false, "the Rust reader must leave a missing attachment absent");
      await instance.stop();
    }
    const reference = await fetch(typescript.base + route, { signal: AbortSignal.timeout(10000) });
    assert.equal(reference.status, 503);
    assert.equal((await reference.json()).error, nextCreates
      ? "Leaderboard is temporarily unavailable" : "Leaderboard has not been published");
    assert.equal(existsSync(path), nextCreates);
  }
  Object.assign(process.env, env);

  publication.prepare("UPDATE leaderboard_current SET generated_at=? WHERE scope='regular'").run(Date.now() - 27 * 60 * 60_000);
  assert.equal((await compare("mode=regular")).meta.publicationStatus, "stale");
  publication.prepare("UPDATE leaderboard_state SET last_started_at=? WHERE scope='regular'").run(Date.now());
  assert.equal((await compare("mode=regular")).meta.publicationStatus, "publishing");
  publication.exec("UPDATE leaderboard_state SET last_error='failed' WHERE scope='regular'");
  assert.equal((await compare("mode=regular")).meta.publicationStatus, "error");
  publication.exec("UPDATE leaderboard_generations SET params_json='{}' WHERE scope='regular'");
  assert.equal((await compare("mode=regular", 503)).error, "Leaderboard has not been published");
  publication.exec("UPDATE leaderboard_generations SET params_json='null' WHERE scope='regular'");
  assert.equal((await compare("mode=regular", 503)).error, "Leaderboard is temporarily unavailable");
  players.exec("DROP TABLE excluded_players");
  assert.equal((await compare("mode=pve", 503)).error, "Leaderboard is temporarily unavailable");

  const missing = { ...env, LEADERBOARD_SQLITE_PATH: join(dir, "missing", "leaderboards.db") };
  process.env.LEADERBOARD_SQLITE_PATH = missing.LEADERBOARD_SQLITE_PATH;
  const missingNative = tsOnly ? typescript : await startRustBackend(missing);
  if (!tsOnly) servers.push(missingNative);
  assert.equal((await compare("mode=regular", 503, missingNative)).error, "Leaderboard has not been published");
});
