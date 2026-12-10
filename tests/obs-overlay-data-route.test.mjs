import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";

const state = { calls: [], limited: false, unavailable: false, rank: null, board: null };
globalThis.obsOverlayRouteTest = state;
const stubs = {
  "@/lib/leaderboard/config": `export function leaderboardScope(mode, arenaMode) {
    return { mode, arenaMode, cycleId: mode === "pvp-season" ? "current-season" : null };
  }`,
  "@/lib/leaderboard/runtime": `export async function leaderboardRuntime() {
    const s = globalThis.obsOverlayRouteTest;
    if (s.unavailable) return null;
    return { reader: { readRank: (scope, aid, ...rest) => {
      if (rest.length) throw new Error("must not insert a new candidate");
      s.calls.push([scope.mode, scope.arenaMode, aid]);
      return s.board;
    }, readPublishedMetricRank: (scope, aid, sort, generation, generatedAt) => {
      s.calls.push([sort, generation, generatedAt]);
      return s.rank;
    } } };
  }`,
  "@/lib/rate-limiter": `export function checkRateLimit() {
    return { allowed: !globalThis.obsOverlayRouteTest.limited };
  }`,
};
registerHooks({ resolve(specifier, context, nextResolve) {
  if (stubs[specifier]) return { shortCircuit: true, url: `data:text/javascript,${encodeURIComponent(stubs[specifier])}` };
  if (specifier === "next/server") return nextResolve("next/server.js", context);
  if (specifier.startsWith("@/")) return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
  return nextResolve(specifier, context);
} });

const { GET } = await import("../app/api/obs-overlay/data/route.ts");
const { GET: DEV } = await import("../app/profile/overlay-preview/leaderboard/route.ts");
const { NextRequest } = await import("next/server");
const drive = (query) => GET(new NextRequest(`http://localhost/api/obs-overlay/data?${query}`));
const dev = (query) => DEV(new NextRequest(`http://localhost/profile/overlay-preview/leaderboard?${query}`));

function reset(overrides = {}) {
  Object.assign(state, { calls: [], limited: false, unavailable: false, rank: null, board: null, ...overrides });
}

function publication(stats = {}, overrides = {}) {
  return { meta: { rankedCount: 500, generation: 1, generatedAt: 12345 },
    subject: { nickname: "Namsr", status: "ranked", primaryRank: 126, score: 76, stats, ...overrides } };
}

test("validate identity, allowed board pills, and quota before storage", async () => {
  reset();
  for (const bad of ["aid=-1&mode=regular", "aid=9999999999999999&mode=pve", "aid=2&mode=evil",
    "aid=2&mode=regular&cycleId=season", "aid=2&aid=3&mode=regular", "aid=2&mode=seasonal&cycleId=%2fhi",
    "aid=2&mode=regular&sort=survival", "aid=2&mode=pve&sort=score", "aid=2&mode=regular&sort=primary&sort=hours",
    "aid=2&mode=arena&arenaMode=overall", "aid=2&mode=arena&arenaMode=blastGang&arenaMode=lastHero",
    "aid=2&mode=regular&arenaMode=teamFight"]) {
    assert.equal((await drive(bad)).status, 400);
  }
  state.limited = true;
  const limited = await drive("aid=42&mode=regular");
  assert.equal(limited.status, 429);
  assert.equal(limited.headers.get("cache-control"), "no-store");
  assert.deepEqual(state.calls, []);
});

test("primary response is publication-only and cacheable; noncurrent seasons are never substituted", async () => {
  reset({ board: publication({ kd: 2.3 }) });
  const primary = await drive("aid=42&mode=regular");
  assert.equal(primary.status, 200);
  assert.equal(primary.headers.get("cache-control"), "public, max-age=60, s-maxage=60");
  assert.deepEqual(await primary.json(), {
    nickname: "Namsr", ranks: { primary: { place: 126, population: 500 } }, rankValues: { primary: 76 },
  });
  assert.equal((await drive("aid=42&mode=seasonal&cycleId=archive")).status, 404);
  assert.deepEqual(state.calls, [["regular", null, 42]]);
  assert.equal((await drive("aid=42&mode=seasonal")).status, 200);
  assert.deepEqual(state.calls.at(-1), ["pvp-season", null, 42]);
});

test("one requested alternative metric uses its publication token and own denominator", async () => {
  reset({ board: publication({ kd: 2.3, hours: 920, kills: 870 }), rank: { place: 180, population: 9800 } });
  const body = await (await drive("aid=42&mode=pve&sort=kills")).json();
  assert.deepEqual(body, { nickname: "Namsr", ranks: { kills: { place: 180, population: 9800 } }, rankValues: { kills: 870 } });
  assert.deepEqual(state.calls, [["pve", null, 42], ["kills", 1, 12345]]);
});

test("missing, excluded, and insufficient sample subjects cannot leak a rank", async () => {
  reset();
  assert.equal((await drive("aid=42&mode=regular")).status, 404);
  state.board = publication({ hours: 920 }, { primaryRank: null, status: "excluded" });
  assert.equal((await drive("aid=42&mode=regular&sort=hours")).status, 404);
  state.board = publication({ hours: 920 }, { primaryRank: null, status: "insufficient_sample" });
  const group = await drive("aid=42&mode=regular&sort=hours");
  assert.equal(group.status, 404);
  assert.equal(group.headers.get("cache-control"), "no-store");
  state.unavailable = true;
  assert.equal((await drive("aid=42&mode=regular")).status, 503);
});

test("Arena mode picks the same publication and BlastGang distinguishes actual ARP order key", async () => {
  reset({ board: publication({ currentArp: 1200, bestArp: 1500, arpSource: "current", killsPerMatch: 2.75 }, { score: 1200 }),
    rank: { place: 145, population: 730 } });
  const blast = await (await drive("aid=42&mode=arena")).json();
  assert.equal(blast.rankValues.primary, 1200);
  assert.equal(blast.bestArp, 1500);
  assert.equal(blast.arpRankSource, "current");
  const hero = await (await drive("aid=42&mode=arena&arenaMode=lastHero")).json();
  assert.deepEqual(hero.ranks, { killsPerMatch: { place: 145, population: 730 } });
  assert.equal(hero.rankValues.killsPerMatch, 2.75);
  assert.deepEqual(state.calls, [["arena", "blastGang", 42], ["arena", "lastHero", 42], ["killsPerMatch", 1, 12345]]);
});

test("deathless K/D rank is real but never returns the kill count as a ratio", async () => {
  reset({ board: publication({ kd: 55, deathless: true, kills: 55, deaths: 0 }), rank: { place: 45, population: 8000 } });
  const body = await (await drive("aid=42&mode=regular&sort=kd")).json();
  assert.equal(body.rankValues.kd, undefined);
  assert.equal(body.kdDeathlessKills, 55);
  assert.deepEqual(body.ranks.kd, { place: 45, population: 8000 });
});

test("metric place and denominator honor bans, sort, and generation boundaries", async () => {
  const { createLeaderboardReader } = await import("../lib/leaderboard/service.ts");
  const { initializeLeaderboardSchema } = await import("../lib/leaderboard/publication.ts");
  const db = new DatabaseSync(":memory:");
  try {
    initializeLeaderboardSchema(db);
    db.exec("CREATE TABLE excluded_players (aid INTEGER PRIMARY KEY); INSERT INTO excluded_players VALUES (10), (40)");
    db.exec("INSERT INTO leaderboard_current VALUES ('regular', 8, 1000)");
    const add = db.prepare("INSERT INTO leaderboard_order VALUES ('regular', 8, ?, ?, ?, 0, 0, 0, 0, 0, ?)");
    for (const [aid, place] of [[10, 1], [20, 2], [30, 3], [40, 4], [50, 5]]) add.run("kd", aid, place, aid);
    add.run("primary", 99, 1, 99);
    add.run("kills", 20, 1, 20);
    add.run("kills", 50, 2, 50);
    const reader = createLeaderboardReader(db, "excluded_players");
    const scope = { mode: "regular", scope: "regular", cycleId: null };
    assert.deepEqual(reader.readPublishedMetricRank(scope, 20, "kd", 8, 1000), { place: 1, population: 3 });
    assert.deepEqual(reader.readPublishedMetricRank(scope, 50, "kd", 8, 1000), { place: 3, population: 3 });
    assert.deepEqual(reader.readPublishedMetricRank(scope, 50, "kills", 8, 1000), { place: 2, population: 2 });
    assert.equal(reader.readPublishedMetricRank(scope, 10, "kd", 8, 1000), null);
    assert.equal(reader.readPublishedMetricRank(scope, 99, "kd", 8, 1000), null);
    assert.equal(reader.readPublishedMetricRank(scope, 20, "kd", 8, 1001), null);
  } finally { db.close(); }
});

test("development reference refuses production, and alternative preview never borrows primary denominator", async (t) => {
  const env = process.env.NODE_ENV;
  t.after(() => { if (env === undefined) delete process.env.NODE_ENV; else process.env.NODE_ENV = env; });
  let calls = 0;
  t.mock.method(globalThis, "fetch", async (url) => {
    calls++;
    const query = new URL(url).searchParams;
    assert.equal(query.has("aid"), false);
    if (query.get("sort") === "primary") {
      return Response.json({ meta: { rankedCount: 50 }, top: [
        { ...publication({ currentArp: 1200, bestArp: 1500, arpSource: "current" }, { score: 1200, primaryRank: 3 }).subject, position: 3 },
      ] });
    }
    return Response.json({ meta: { rankedCount: 1 }, top: [
      { ...publication({ kd: 2.3 }, { primaryRank: null, status: "missing_metrics" }).subject, position: 3 },
    ] });
  });
  process.env.NODE_ENV = "production";
  assert.equal((await dev("mode=regular&sort=kd")).status, 404);
  assert.equal(calls, 0);
  process.env.NODE_ENV = "development";
  const alternate = await (await dev("mode=regular&sort=kd")).json();
  assert.deepEqual(alternate.observedPlaces, { kd: 3 });
  assert.equal(alternate.ranks, undefined);
  assert.deepEqual(alternate.rankValues, { kd: 2.3 });
  const primary = await (await dev("mode=arena&sort=primary")).json();
  assert.deepEqual(primary.ranks, { primary: { place: 3, population: 50 } });
  assert.equal(primary.rankValues.primary, 1200);
  assert.equal(primary.bestArp, 1500);
  assert.equal(primary.arpRankSource, "current");
  assert.equal(calls, 2);
});
