/* eslint-disable @typescript-eslint/ban-ts-comment */
// @ts-nocheck -- Node's direct TypeScript test runner requires explicit .ts imports.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import type { PlayerProfile } from "../types/tarkov.ts";
import * as tested from "../lib/tarkov-api.ts";

const profileRouteSource = await readFile(new URL("../app/api/player/profile/route.ts", import.meta.url), "utf8");
const {
  getPublicProfile,
  needsPvpStatsParserRefresh,
  lastSkillAccessSeconds,
  parseArenaProfileStats,
  parseProfileStats,
  PVE_SKILL_CUTOFF_SECONDS,
  pveProfileDecision,
} = tested;

const base = { aid: 1, info: { nickname: "Test", side: "Savage", experience: 0 } };

test("Arena parser aggregates canonical mode counters and handles zero deaths", () => {
  const profile = {
    ...base,
    stat: { totalInGameTime: 5_400, arenaOverAllCounters: {
      UnrankedOverall: { Counters: {
        KillsWithoutDeaths: 2, MaxKillsWithoutDeaths: 9, LongestWinStreak: 4,
        BestArp: 1750, LoseStreak: 1, LongestLoseStreak: 3,
      } },
      UnrankedTeamFight: { Counters: {
        Kills: 10, Deaths: 4, MaxKillsWithoutDeaths: 5,
        RoundMvpCount: 2, MatchMvpCount: 1, LongestWinStreak: 3,
      } },
      UnrankedLastHero: { Counters: { Kills: 6, Deaths: 0 } },
    } },
  } satisfies PlayerProfile;
  const stats = parseArenaProfileStats(profile);
  assert.equal(stats.arena?.totalKills, 16);
  assert.equal(stats.arena?.totalDeaths, 4);
  assert.equal(stats.arena?.kdRatio, 4);
  assert.equal(stats.arena?.modes[0].kdRatio, 2.5);
  assert.equal(stats.arena?.modes[1].kdRatio, 6);
  assert.equal(stats.arena?.bestArp, 1750);
  assert.equal(stats.hoursPlayed, 1.5);
});

test("PVE cutoff includes the boundary and uses the latest progressed skill", () => {
  const profile = (values: Array<[number, number]>): PlayerProfile => ({
    ...base,
    skills: { Common: values.map(([Progress, LastAccess], index) => ({
      Id: String(index), Progress, LastAccess, PointsEarnedDuringSession: 0,
    })) },
  });
  assert.equal(pveProfileDecision(profile([[1, PVE_SKILL_CUTOFF_SECONDS]])).state, "store");
  assert.equal(pveProfileDecision(profile([[1, PVE_SKILL_CUTOFF_SECONDS - 1]])).state, "skipped_before_cutoff");
  assert.equal(pveProfileDecision(profile([[0, PVE_SKILL_CUTOFF_SECONDS + 1], [1, 0]])).state, "skipped_missing_skill_date");
  assert.equal(lastSkillAccessSeconds(profile([[1, 10], [2, 20], [0, 30]])), 20);
});

test("public profile fetch uses the mode-specific static cache path", async () => {
  const originalFetch = globalThis.fetch;
  const urls: string[] = [];
  const userAgents: Array<string | null> = [];
  globalThis.fetch = async (input, init) => {
    const url = String(input);
    urls.push(url);
    userAgents.push(new Headers(init?.headers).get("User-Agent"));
    const modeShape = url.includes("/arena/")
      ? { stat: { arenaOverAllCounters: {} } }
      : { pmcStats: { eft: { overAllCounters: { Items: [] }, totalInGameTime: 0 } }, skills: { Common: [] } };
    return new Response(JSON.stringify({ ...base, aid: 5869253, ...modeShape }), { status: 200 });
  };
  try {
    await getPublicProfile(5869253, { force: true, mode: "pve" });
    await getPublicProfile(5869253, { force: true, mode: "arena" });
  } finally {
    globalThis.fetch = originalFetch;
  }
  assert.match(urls[0] ?? "", /^https:\/\/players\.tarkov\.dev\/pve\/5869253\.json\?v=\d+$/);
  assert.match(urls[1] ?? "", /^https:\/\/players\.tarkov\.dev\/arena\/5869253\.json\?v=\d+$/);
  assert.deepEqual(userAgents, ["tarkovstats.ru", "tarkovstats.ru"]);
});

test("public profile cache is isolated by mode and aid while force stays fresh", async () => {
  const originalFetch = globalThis.fetch;
  const aid = 5869267;
  const urls: string[] = [];
  globalThis.fetch = async (input) => {
    const url = String(input);
    urls.push(url);
    const modeShape = url.includes("/pve/")
      ? { pmcStats: { eft: { overAllCounters: { Items: [] }, totalInGameTime: 0 } }, skills: { Common: [] } }
      : {};
    const requestedAid = Number(url.match(/(?:profile|pve)\/(\d+)\.json/)?.[1]);
    return new Response(JSON.stringify({ ...base, aid: requestedAid, ...modeShape }), { status: 200 });
  };
  try {
    const first = await getPublicProfile(aid, { mode: "regular" });
    const cached = await getPublicProfile(aid, { mode: "regular" });
    const otherMode = await getPublicProfile(aid, { mode: "pve" });
    const otherAid = await getPublicProfile(aid + 1, { mode: "regular" });
    const forced = await getPublicProfile(aid, { mode: "regular", force: true });

    assert.equal(first.fromCache, false);
    assert.equal(cached.fromCache, true);
    assert.equal(otherMode.fromCache, false);
    assert.equal(otherAid.fromCache, false);
    assert.equal(forced.fromCache, false);
    assert.equal(first.profile?.aid, aid);
    assert.equal(otherMode.profile?.aid, aid);
    assert.equal(otherAid.profile?.aid, aid + 1);
  } finally {
    globalThis.fetch = originalFetch;
  }
  assert.equal(urls.length, 4);
  assert.deepEqual(urls.slice(0, 3), [
    `https://players.tarkov.dev/profile/${aid}.json`,
    `https://players.tarkov.dev/pve/${aid}.json`,
    `https://players.tarkov.dev/profile/${aid + 1}.json`,
  ]);
  assert.match(urls[3], new RegExp(`^https://players\\.tarkov\\.dev/profile/${aid}\\.json\\?v=\\d+$`));
});

test("public profile fetch falls back to an expired cached profile when upstream fails", async () => {
  const originalFetch = globalThis.fetch;
  const originalNow = Date.now;
  const aid = 5869269;
  let now = 1_800_000_000_000;
  Date.now = () => now;
  globalThis.fetch = async () => new Response(JSON.stringify({ ...base, aid }), { status: 200 });
  try {
    const first = await getPublicProfile(aid);
    assert.equal(first.fromCache, false);

    now += 6 * 60 * 1000;
    globalThis.fetch = async () => { throw new Error("upstream unavailable"); };
    const stale = await getPublicProfile(aid);
    assert.equal(stale.fromCache, true);
    assert.equal(stale.profile?.aid, aid);
  } finally {
    globalThis.fetch = originalFetch;
    Date.now = originalNow;
  }
});

test("regular forced fetch cache-busts upstream and rejects an older profile version", async () => {
  const originalFetch = globalThis.fetch;
  const before = Date.now();
  let requestedUrl = "";
  globalThis.fetch = async (input) => {
    requestedUrl = String(input);
    return new Response(JSON.stringify({ ...base, aid: 5869254, updated: 1_700_000_000_000 }), { status: 200 });
  };
  try {
    await assert.rejects(
      getPublicProfile(5869254, {
        force: true,
        mode: "regular",
        expectedUpdatedAt: 1_800_000_000_000,
      }),
      /older than/,
    );
  } finally {
    globalThis.fetch = originalFetch;
  }
  const url = new URL(requestedUrl);
  assert.equal(url.pathname, "/profile/5869254.json");
  assert.ok(Number(url.searchParams.get("v")) >= before);
  assert.ok(Number(url.searchParams.get("v")) <= Date.now());
});

test("all forced mode captures fetch a newer JSON even when the feed cache key is old", async () => {
  const originalFetch = globalThis.fetch;
  const originalNow = Date.now;
  const now = 1_800_000_000_000;
  const delayedVersion = now - 3 * 86_400_000;
  const latestVersion = now - 60_000;
  Date.now = () => now;
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input));
    assert.equal(url.searchParams.get("v"), String(now));
    assert.equal(init?.cache, "no-store");
    return Response.json({ ...base, aid: 7978003, updated: latestVersion,
      pmcStats: { eft: {} }, skills: { Common: [] }, stat: { arenaOverAllCounters: {} } });
  };
  try {
    for (const mode of ["regular", "pve", "arena"] as const) {
      const result = await getPublicProfile(7978003, { mode, force: true, expectedUpdatedAt: delayedVersion });
      assert.equal(result.profile?.updated, latestVersion);
      assert.equal(result.fromCache, false);
    }
  } finally {
    globalThis.fetch = originalFetch;
    Date.now = originalNow;
  }
});

test("regular profile version accepts one-second feed skew but rejects anything older", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async (input) => {
    const aid = Number(String(input).match(/profile\/(\d+)\.json/)?.[1]);
    const updated = aid === 5869255 ? 1_800_000_000_000 - 1000 : 1_800_000_000_000 - 1001;
    return new Response(JSON.stringify({ ...base, aid, updated }), { status: 200 });
  };
  try {
    const accepted = await getPublicProfile(5869255, {
      force: true,
      expectedUpdatedAt: 1_800_000_000_000,
    });
    assert.equal(accepted.profile.updated, 1_800_000_000_000);
    await assert.rejects(
      getPublicProfile(5869256, {
        force: true,
        expectedUpdatedAt: 1_800_000_000_000,
      }),
      /older than/,
    );
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("PVE profile version accepts the same one-second feed skew", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async () => new Response(JSON.stringify({
    ...base,
    aid: 5869257,
    updated: 1_800_000_000_000 - 1000,
    pmcStats: { eft: { totalInGameTime: 0, overAllCounters: { Items: [] } } },
    skills: { Common: [] },
  }), { status: 200 });
  try {
    const accepted = await getPublicProfile(5869257, {
      force: true,
      mode: "pve",
      expectedUpdatedAt: 1_800_000_000_000,
    });
    assert.equal(accepted.profile.updated, 1_800_000_000_000);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("explicit zero PMC kills is known while a missing counter remains unknown", () => {
  const profile = (items) => ({
    ...base,
    pmcStats: { eft: { totalInGameTime: 0, overAllCounters: { Items: items } } },
  });
  const complete = (killedPmc) => [
    { Key: ["Sessions", "Pmc"], Value: 0 },
    { Key: ["Deaths"], Value: 0 },
    { Key: ["KilledPmc"], Value: killedPmc },
  ];
  assert.equal(parseProfileStats(profile(complete(0))).pvpStatsKnown, true);
  assert.equal(parseProfileStats(profile(complete(0))).pvpStatsVersion, 1);
  assert.equal(parseProfileStats(profile(complete(7))).pmcKilledPmc, 7);
  assert.equal(parseProfileStats(profile(complete(0))).pmcKilledPmc, 0);
  const freshMissing = parseProfileStats(profile([]));
  assert.equal(freshMissing.pvpStatsKnown, false);
  assert.equal(freshMissing.pvpStatsVersion, 0);
  assert.equal(freshMissing.pvpStatsParserVersion, 2);
  assert.equal(needsPvpStatsParserRefresh({}), true);
  assert.equal(needsPvpStatsParserRefresh(freshMissing), false);
  assert.equal(needsPvpStatsParserRefresh(freshMissing), false);
  assert.equal(parseProfileStats(profile([])).pmcKilledPmc, null);
  for (const invalid of ["bad", null, -1, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
    assert.equal(parseProfileStats(profile(complete(invalid))).pvpStatsKnown, false);
    assert.equal(parseProfileStats(profile(complete(invalid))).pmcKilledPmc, null);
    const invalidRaids = parseProfileStats(profile([
      { Key: ["Sessions", "Pmc"], Value: invalid },
      { Key: ["Deaths"], Value: 0 },
      { Key: ["KilledPmc"], Value: 0 },
    ]));
    assert.equal(invalidRaids.pvpStatsKnown, true);
    assert.equal(invalidRaids.pvpStatsVersion, 0);
    const invalidDeaths = parseProfileStats(profile([
      { Key: ["Sessions", "Pmc"], Value: 0 },
      { Key: ["Deaths"], Value: invalid },
      { Key: ["KilledPmc"], Value: 0 },
    ]));
    assert.equal(invalidDeaths.pvpStatsKnown, true);
    assert.equal(invalidDeaths.pvpStatsVersion, 0);
  }
});

test("mode profile refresh falls back to the last stored snapshot", () => {
  assert.match(profileRouteSource, /catch \(error\) \{\s*if \(stored\) return await storedResponse\(stored\)/);
  assert.match(profileRouteSource, /if \(!profile\) \{\s*if \(stored\) return await storedResponse\(stored\)/);
});


test("concurrent profile cache misses share one upstream read and remain cached afterwards", async (t) => {
  const aid = 98600001;
  let calls = 0;
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  t.mock.method(globalThis, "fetch", async () => {
    calls++;
    await gate;
    return Response.json({ ...base, aid });
  });
  const pending = Array.from({ length: 8 }, () => getPublicProfile(aid));
  release();
  const results = await Promise.all(pending);
  assert.equal(calls, 1);
  for (const result of results) assert.equal(result.profile.aid, aid);
  assert.equal((await getPublicProfile(aid)).fromCache, true);
  assert.equal(calls, 1);
});

test("profile coalescing isolates mode, refresh policy and expected version", async (t) => {
  const aid = 98600002;
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url) => {
    calls.push(String(url));
    await new Promise(setImmediate);
    return Response.json({ ...base, aid, updated: 1800000000000,
      pmcStats: { eft: {} }, skills: { Common: [] }, stat: { arenaOverAllCounters: {} } });
  });
  await Promise.all([
    getPublicProfile(aid), getPublicProfile(aid),
    getPublicProfile(aid, { force: true }), getPublicProfile(aid, { force: true }),
    getPublicProfile(aid, { mode: "pve" }), getPublicProfile(aid, { mode: "arena" }),
    getPublicProfile(aid, { force: true, expectedUpdatedAt: 1700000000000 }),
  ]);
  assert.equal(calls.length, 5);
  assert.equal(calls.filter((url) => url.includes("?v=")).length, 2);
  assert.ok(calls.some((url) => url.includes("/pve/")));
  assert.ok(calls.some((url) => url.includes("/arena/")));
});

test("failed shared profile requests are discarded so a retry can recover", async (t) => {
  const aid = 98600003;
  let calls = 0;
  t.mock.method(globalThis, "fetch", async () => {
    const call = ++calls;
    await new Promise(setImmediate);
    return call === 1 ? new Response(null, { status: 503 }) : Response.json({ ...base, aid });
  });
  const failed = await Promise.allSettled(Array.from({ length: 8 }, () => getPublicProfile(aid, { force: true })));
  assert.ok(failed.every((result) => result.status === "rejected"));
  assert.equal(calls, 1);
  assert.equal((await getPublicProfile(aid, { force: true })).profile.aid, aid);
  assert.equal(calls, 2);
});

test("independently cancellable profile reads do not cancel another caller", async (t) => {
  const aid = 98600004;
  const controller = new AbortController();
  const requests = [];
  t.mock.method(globalThis, "fetch", (url, init) => new Promise((resolve, reject) => {
    requests.push({ resolve, signal: init.signal });
    init.signal.addEventListener("abort", () => reject(init.signal.reason), { once: true });
  }));
  const cancellable = getPublicProfile(aid, { force: true, signal: controller.signal });
  const independent = getPublicProfile(aid, { force: true });
  controller.abort();
  await assert.rejects(cancellable, { name: "AbortError" });
  assert.equal(requests.length, 2);
  assert.equal(requests[1].signal.aborted, false);
  requests[1].resolve(Response.json({ ...base, aid }));
  assert.equal((await independent).profile.aid, aid);
});

test("native raw persistent profile parser matches the full normalized TypeScript DTO", async () => {
  const { existsSync } = await import("node:fs");
  const { spawnSync } = await import("node:child_process");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const bin=rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test raw profiles");
  const run = input => spawnSync(bin,["parse-persistent-profile"],{
    input:JSON.stringify(input),encoding:"utf8",timeout:4000,env:{...process.env,PATH:""},stdio:"pipe",
  });
  const fixtures = [];
  const counter=(Key,Value)=>({Key,Value});
  const branch=(Items,totalInGameTime=null)=>({eft:{overAllCounters:{Items},totalInGameTime}});
  const levels=[{level:3,exp:80},{level:1,exp:0},{level:2,exp:20}];
  fixtures.push({}, {...base,updated:1_700_000_000}, {...base,updated:"1700000000000",skills:{Common:[]}});
  for(let i=0;i<64;i++){
    const testCutoff=[PVE_SKILL_CUTOFF_SECONDS-1,PVE_SKILL_CUTOFF_SECONDS,PVE_SKILL_CUTOFF_SECONDS+1][i%3];
    const raids=i%12, hits=i%7, deaths=i%5, survives=i%8;
    const profile={ ...base, info:{ ...base.info, experience:i*35,prestigeLevel:i%5,registrationDate:1,lastActiveDate:2 },
      updated:i%2?1_700_000_000+i:`${1_700_000_000_000+i}`,
      pmcStats:branch([
        counter(["Sessions","Pmc"],i%5===0?String(raids):raids),
        counter(["Sessions","Pmc"],9999),
        counter(["Deaths"],i%9===1?String(deaths):deaths),
        counter(["KilledPmc"],i%7===1?null:i%7===2?hits/2:i%7===3?-1:hits),
        counter(["KilledPmc","head"],777),
        counter(["Kills"],i%12===1?2_000_000_001:i%6===0?"6":hits+3),
        counter(["ExitStatus","Survived","Pmc"],survives),
        counter(["ExitStatus","Runner","Pmc"],1),
        counter(["ExitStatus","Killed","Pmc"],3),
        counter(["ExitStatus","Left","Pmc"],2),
        counter(["ExitStatus","Transit","Pmc"],"4"),
        counter(["ExitStatus","MissingInAction","Pmc"],0),
        counter(["LongestWinStreak","Pmc"],i%10),
      ],i%4===0?null:i%4===1?0:4567+i),
      scavStats:branch([
        counter(["Sessions","Scav"],"6"),counter(["ExitStatus","Survived","Scav"],"4"),
        counter(["Kills"],2),counter(["Deaths"],1),counter(["KilledPmc"],1),
      ],21_631),
      skills:{ Common:[{Id:"one",Progress:i%9===0?0:"2",LastAccess:String(testCutoff)},
        {Id:"ignored",Progress:0,LastAccess:9_999_999_996},{Id:"invalid",Progress:"1",LastAccess:"not-a-date"}],
        Mastering:[{Id:" hello ",Progress:"12.5"},{id:"hello",progress:5},{id:"empty",progress:0},
          {id:"bad",progress:-1},{Id:"null",progress:null}] },
      achievements:{"good":testCutoff,"bad":-1,"unknown":"string"," ":2,"goodStr":String(testCutoff),"bool":true},
    };
    fixtures.push(profile);
  }
  for(const [index,profile] of fixtures.entries()){
    const table=index%3===0?[]:index%3===1?levels:[...tested.PLAYER_LEVELS_V2026_07_22].reverse();
    const expected={stats:parseProfileStats(profile,table),pveDecision:pveProfileDecision(profile)};
    const reply=run({profile,levels:table});
    assert.equal(reply.status,0,reply.stderr);
    assert.deepEqual(JSON.parse(reply.stdout),JSON.parse(JSON.stringify(expected)),`raw fixture ${index}`);
  }
  for(const profile of [null,[],{skills:{Common:{}}},{pmcStats:{eft:{overAllCounters:{Items:[{Value:1}]}}}}]){
    assert.equal(run({profile}).status,1);
  }
});

test("native XP reference is identical to the existing fallback and validates new publications", async () => {
  const { existsSync } = await import("node:fs");
  const { spawnSync } = await import("node:child_process");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const bin=rustBackendBinary();
  assert.ok(existsSync(bin), "build the native backend to test XP references");
  const run=(mode,input="")=>spawnSync(bin,["profile-levels",mode],{
    input,encoding:"utf8",timeout:4000,env:{...process.env,PATH:""},stdio:"pipe",
  });
  const offline=run("--offline");
  assert.equal(offline.status,0,offline.stderr);
  assert.deepEqual(JSON.parse(offline.stdout),tested.PLAYER_LEVELS_V2026_07_22);
  const versions=[
    {data:{playerLevels:[{level:90,exp:0},{level:1,exp:0},{level:3,exp:1000.75}]}},
    {data:{playerLevels:[...tested.PLAYER_LEVELS_V2026_07_22].reverse()}},
  ];
  for (const payload of versions) {
    const fresh=run("--from-stdin",JSON.stringify(payload));
    assert.equal(fresh.status,0,fresh.stderr);
    assert.deepEqual(JSON.parse(fresh.stdout),tested.parsePlayerLevels(payload));
  }
  const exact=run("--from-stdin",'{"data":{"playerLevels":[{"level":2.0,"exp":0}]}}');
  assert.equal(exact.status,0,exact.stderr);
  for (const rows of [[],[{level:1,exp:0},{level:1,exp:10}],[{level:1,exp:-10}],
    [{level:0,exp:0}],[{level:2.1,exp:0}],[{level:2,exp:"20"}]]) {
    assert.equal(run("--from-stdin",JSON.stringify({data:{playerLevels:rows}})).status,1);
  }
  assert.equal(run("--from-stdin","bad upstream JSON").status,1);
  assert.equal(run("--other").status,2);
});

test("native Arena raw parser preserves whole public and legacy DTOs plus per-mode raw groups", async () => {
  const { existsSync } = await import("node:fs");
  const { spawnSync } = await import("node:child_process");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { ARENA_RAW_COUNTERS } = await import("../types/arena.ts");
  const binary=rustBackendBinary();
  assert.ok(existsSync(binary),"build the native backend to test Arena raw profiles");
  const modes=["UnrankedTeamFight","UnrankedLastHero","UnrankedCheckPoint","UnrankedBlastGang","UnrankedShootOutDuo"];
  const complete=(n=1)=>({
    GamesCount:n,ArenaWins:n,ArenaLoses:0,Kills:n*5,Deaths:n*3,Assists:n,Headshots:n*2,
    DamageDealt:n*15+.75,RoundMvpCount:n,MatchMvpCount:n,MaxKillsWithoutDeaths:3,
    LongestWinStreak:2,LongestLoseStreak:1,KillsWithoutDeaths:1,LoseStreak:0,WinStreak:1,BestArp:1234,
  });
  const fixtures=[
    {aid:1,updated:"1720000000",nickname:"Legacy",stat:{arenaOverAllCounters:{}}},
    {aid:2,updated:1720000000000,info:{nickname:"Unknown time",side:"Usec"},stat:{totalInGameTime:-1,
      arenaOverAllCounters:{UnrankedLastHero:{Counters:{Items:[{Key:["Kills"],Value:4},{Key:"Deaths",Value:0},{Key:"Kills",Value:99}]}}}}},
    {aid:3,updated:1720000000000,info:{nickname:"Sparse overall",side:"Usec",experience:1600},stat:{totalInGameTime:1,
      arenaOverAllCounters:{UnrankedOverall:{Counters:{GamesCount:1}},
        UnrankedTeamFight:{Counters:complete(5)},UnrankedLastHero:{Counters:complete(3)}}}},
    {aid:4,info:{nickname:"Bad values"},stat:{totalInGameTime:"42",arenaOverAllCounters:{UnrankedTeamFight:{
      Counters:{GamesCount:3,ArenaWins:2,ArenaLoses:"0",Kills:3.3,DamageDealt:17.5,Deaths:-1,LongestWinStreak:Number.MAX_SAFE_INTEGER+1}}}}},
    {aid:5,info:{nickname:"No played modes"},stat:{totalInGameTime:0,arenaOverAllCounters:{
      UnrankedTeamFight:{Counters:{DamageDealt:0}}, UnrankedOverall:{Counters:{BestArp:0}}}}},
  ];
  for (let seed=1;seed<=45;seed++) {
    const groups={};
    for (const [i,key] of modes.entries()) {
      if ((seed+i)%8===0) continue;
      const stats=complete(1+(seed+i)%7);
      if ((seed+i)%4===0) delete stats.ArenaLoses;
      if ((seed+i)%5===0) stats.Headshots=stats.Kills+1;
      if ((seed+i)%9===0) stats.GamesCount=-1;
      const items=Object.entries(stats).map(([key,value],item)=>({Key:item%2?[key]:key,Value:value}));
      groups[key]={Counters:i%3===0?stats:i%3===1?items:{Items:items}};
    }
    if (seed%2===0) groups.UnrankedOverall={Counters:seed%4===0?complete(seed):{GamesCount:seed,Kills:seed+1,BestArp:2000}};
    fixtures.push({aid:20+seed,updated:1720000000000+seed,info:{nickname:"Arena "+seed,side:"Bear",prestigeLevel:1,
      experience:seed*230,registrationDate:1600000000,lastActiveDate:1700000000},
      stat:{totalInGameTime:seed*379,arenaOverAllCounters:groups}});
  }
  for(const sample of fixtures) {
    const actual=spawnSync(binary,["parse-arena-profile"],{input:JSON.stringify(sample),encoding:"utf8",env:{...process.env,PATH:""},timeout:8000});
    assert.equal(actual.status,0,actual.stderr);
    const ts=parseArenaProfileStats(sample);
    const observed=JSON.parse(actual.stdout);
    assert.deepEqual(observed.stats,JSON.parse(JSON.stringify(ts)),"Arena DTO "+sample.aid);
    assert.deepEqual(observed.rawCounters,ts.arenaProfile[ARENA_RAW_COUNTERS],"Arena raw groups "+sample.aid);
  }
  const rejected=spawnSync(binary,["parse-arena-profile"],{input:"[]",encoding:"utf8",env:{...process.env,PATH:""},timeout:8000});
  assert.equal(rejected.status,1);
  assert.equal(rejected.stdout,"");
  assert.match(rejected.stderr,/Arena profile must be an object/);
});

test("normalized Arena Rust writer matches SQLite history, version ordering and lease fencing", async t => {
  const { existsSync, mkdtempSync } = await import("node:fs");
  const { spawnSync } = await import("node:child_process");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { DatabaseSync } = await import("node:sqlite");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const { initializeArenaSchema, upsertArenaSqlite } = await import("../lib/arena/storage.ts");
  const { decodeStorageJson } = await import("../lib/storage-json.ts");
  const binary=rustBackendBinary();
  assert.ok(existsSync(binary),"build the native backend to test Arena storage");
  const dir=mkdtempSync(join(tmpdir(),"native-arena-writer-"));
  const file=join(dir,"rust.db"), missing=join(dir,"missing.db"), live=new DatabaseSync(file);
  const old=new DatabaseSync(":memory:");
  const version=Date.parse("2026-07-14T11:00:00Z");
  const raw=(aid,updated,kills)=>({aid,updated,info:{nickname:"Arena Example",side:"Usec"},
    stat:{totalInGameTime:42000,arenaOverAllCounters:{
      UnrankedOverall:{Counters:{GamesCount:13,Deaths:11,BestArp:2100,LongestWinStreak:3}},
      UnrankedTeamFight:{Counters:{GamesCount:9,ArenaWins:6,Kills:kills,Deaths:11,DamageDealt:413.2},
        sampleExtra:"long source attribute persisted in raw counters ".repeat(120)},
      UnrankedLastHero:{Counters:{Items:[{Key:["GamesCount"],Value:4},{Key:"Kills",Value:12},
        {Key:"Deaths",Value:0},{Key:"Headshots",Value:4},{Key:"RoundMvpCount",Value:2}]}},
    }}});
  const exec=(profile,at,extras=[],dbPath=file)=>spawnSync(binary,
    ["store-arena-normalized",dbPath,"--captured-at",String(at),...extras],{
      input:JSON.stringify(profile),encoding:"utf8",timeout:8000,env:{...process.env,PATH:"",STORAGE_JSON_COMPRESSION:"true"},
    });
  const image=db=>Object.fromEntries(["arena_mode_stats","arena_mode_stats_history"].map(table=>[table,db.prepare(
    "SELECT * FROM "+table+" ORDER BY aid,arena_mode,upstream_version,parser_version").all()
    .map(row=>({...row,raw_json:decodeStorageJson(row.raw_json)}))]));
  try {
    for(const db of [old,live]) {
      db.exec("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
      db.exec("CREATE TABLE arena_profile_sync_lease(id INTEGER PRIMARY KEY,owner TEXT NOT NULL,heartbeat_at INTEGER NOT NULL)");
      initializeArenaSchema(db);
    }
    const compare=(profile,at,expected)=>{
      const result=exec(profile,at);
      assert.equal(result.status,0,result.stderr);
      const output=JSON.parse(result.stdout);
      assert.deepEqual([output.currentRows,output.historyRows,output.excluded],expected);
      upsertArenaSqlite(old,parseArenaProfileStats(profile).arenaProfile,at);
      assert.deepEqual(image(live),image(old));
    };
    compare(raw(171,version+2000,44),version+5000,[6,6,false]);
    compare(raw(171,version,35),version+10000,[0,6,false]);
    compare(raw(171,version+2000,51),version+20000,[6,0,false]);
    assert.equal(live.prepare("SELECT kills FROM arena_mode_stats WHERE aid=171 AND arena_mode='teamFight'").get().kills,51);
    assert.equal(live.prepare("SELECT kills FROM arena_mode_stats_history WHERE aid=171 AND arena_mode='teamFight' AND upstream_version=?").get(version+2000).kills,44);
    const rawStorage=live.prepare("SELECT raw_json FROM arena_mode_stats WHERE aid=171 AND arena_mode='teamFight'").get().raw_json;
    assert.ok(Object.hasOwn(JSON.parse(rawStorage),"__tarkovstats_storage"));
    const renamed=raw(171,version+3000,52);renamed.info.nickname="Arena Renamed";
    compare(renamed,version+21000,[6,6,false]);
    assert.deepEqual(live.prepare("SELECT nickname FROM nickname_history WHERE aid=171 AND mode='arena' ORDER BY observed_at DESC").all().map(row=>row.nickname),["Arena Renamed","Arena Example"],"one observed name per account, not per Arena statistic row");
    for(const db of [old,live]) db.exec("INSERT INTO excluded_players(aid) VALUES(172)");
    compare(raw(172,version,42),version+5000,[0,0,true]);

    const before=image(live);
    live.prepare("INSERT INTO arena_profile_sync_lease VALUES(1,'current-run',?)").run(Date.now());
    const bad=exec(raw(173,version,40),version+5000,["--lease-owner","old-run"]);
    assert.equal(bad.status,1);
    assert.match(bad.stderr,/Arena profile sync lease was lost/);
    assert.deepEqual(image(live),before);
    live.exec("CREATE TRIGGER reject_arena_history BEFORE INSERT ON arena_mode_stats_history WHEN NEW.arena_mode='checkpoint' BEGIN SELECT RAISE(ABORT,'forced normalized rollback'); END");
    const error=exec(raw(173,version,40),version+5000,["--lease-owner","current-run"]);
    assert.equal(error.status,1);
    assert.match(error.stderr,/forced normalized rollback/);
    assert.deepEqual(image(live),before);
    assert.equal(live.prepare("SELECT COUNT(*) AS n FROM nickname_history WHERE aid=173").get().n,0,"failed capture does not retain names");
    live.exec("DROP TRIGGER reject_arena_history");
    assert.equal(exec(raw(173,version,40),version+5000,["--lease-owner","current-run"]).status,0);
    const none=exec(raw(174,version,40),version+5000,[],missing);
    assert.equal(none.status,1);
    assert.equal(existsSync(missing),false);
  } finally { old.close();live.close();removeClosedFixture(t, dir); }
});
