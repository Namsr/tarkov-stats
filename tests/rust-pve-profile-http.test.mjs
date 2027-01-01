import assert from "node:assert/strict";
import { existsSync, mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { once } from "node:events";
import { createServer } from "node:http";
import { createConnection } from "node:net";
import { registerHooks } from "node:module";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import { createCohortFixture, rustCohortBinary, seedRouteOwners } from "./fixtures/rust-cohort-data.mjs";
import { sendProfile, startRustBackend, startTsGetAdapter, waitForCondition } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({ resolve(specifier, context, nextResolve) {
  if (specifier === "next/server") return { shortCircuit: true,
    url: pathToFileURL(resolve("tests/fixtures/favorite-stats-next-shim.mjs")).href };
  return nextResolve(specifier, context);
} });

const route = "/api/player/profile";
async function request(app, aid, query = "", options = {}) {
  const response = await fetch(app.base + route + "?mode=pve&aid=" + aid + query,
    { signal: AbortSignal.timeout(6000), ...options });
  const text=await response.text();
  return { status: response.status, headers: response.headers, data: text ? JSON.parse(text) : null };
}

test("native PvE HTTP profile keeps its legacy DTO, mode isolation, capture rules and soft failures", { timeout: 45000 }, async (t) => {
  const f = await createCohortFixture("rust-pve-profile-http-");
  f.db.exec("PRAGMA busy_timeout=1000");
  await seedRouteOwners(2100, 1, "regular");
  await seedRouteOwners(2200, 1, "pve");
  process.env.ACHIEVEMENTS_CACHE_DIR = f.directory;
  const recent = Date.now(), old = recent - 1000;
  const stored = { nickname: "Saved PvE", hoursPlayed: 150, pmcRaids: 500, pmcSurvivalRate: 62,
    pmcKdRatio: 7.5, pmcKillsPerRaid: 6, longestWinStreak: 28, prestige: 2, profileUpdatedAt: old,
    pvpStatsKnown: true, pvpStatsVersion: 1, pvpStatsParserVersion: 2 };
  f.seed([{ aid: 414, nickname: stored.nickname, profile_updated_at: old, stats_json: JSON.stringify(stored) }], recent, "pve");
  f.seed([{ aid: 414, nickname: "Regular not PvE" }, { aid: 9101, nickname: "Only Regular" }], recent, "regular");
  f.db.prepare("UPDATE mode_players SET achievements=? WHERE aid=414 AND mode='pve'").run(JSON.stringify(["zed"]));
  const { getModerationStore } = await import("../lib/admin/moderation-db.ts");
  const moderation = await getModerationStore();
  moderation.saveRisk({ aid: 414, mode: "pve", cycleId: "persistent", score: 20, tier: "medium", scoreVersion: 2,
    profileUpdatedAt: old, evaluatedAt: recent, sampleN: 30, confidence: 1,
    factors: [{ key: "pmc_kd_ratio", value: 7.5, points: 2, z: 31, moderatorOnly: "do not leak" }] });
  moderation.saveRisk({ aid: 414, mode: "regular", cycleId: "persistent", score: 62, tier: "high", scoreVersion: 4,
    profileUpdatedAt: old, evaluatedAt: recent, factors: [] });
  const seed = { id: "zed", name: "Zed", nameEn: "Zed", nameRu: "Зед", rarity: "common", side: "pmc",
    playersCompletedPercent: 0, adjustedPlayersCompletedPercent: 0, descriptionEn: null, descriptionRu: null, imageUrl: null };
  writeFileSync(join(f.directory, "achievements-regular.json"),
    JSON.stringify({ version: 2, mode: "regular", savedAt: recent, entries: [seed] }));

  let restricted = "";
  if (process.platform !== "win32") {
    const nice = ["/usr/bin/nice", "/bin/nice"].find(existsSync);
    assert.ok(nice);
    restricted = join(f.directory, "only-nice");
    mkdirSync(restricted);
    symlinkSync(nice, join(restricted, "nice"));
  }
  const opts = { RUST_COHORT_BIN: rustCohortBinary(), PATH: restricted,
    RUST_REGULAR_PROFILE_API_ENABLED: "false", RUST_ARENA_PROFILE_API_ENABLED: "false",
    RUST_PVE_PROFILE_API_ENABLED: "true", AVERAGE_PUBLICATIONS_ENABLED: "false" };
  const servers = [];
  async function start(extra = {}) {
    const native = await startRustBackend({ ...opts, ...extra });
    servers.push(native);
    return native;
  }
  t.after(async () => {
    for (const app of servers) await app.stop();
    f.db.close();
    try { rmSync(f.directory, { recursive: true, force: true }); } catch { /* Windows TS handles */ }
  });
  const native = await start();
  const off = await start({ RUST_PVE_PROFILE_API_ENABLED: "false" });
  assert.equal((await request(off, 414)).status, 404);
  assert.equal((await request(native, "x")).status, 400);
  assert.equal((await request(native, 414, "&cycle=x")).status, 400);
  assert.equal((await fetch(native.base + route + "?aid=414&mode=regular")).status, 503);
  assert.equal((await fetch(native.base + route + "?aid=414&mode=arena")).status, 503);
  const actual = await request(native, 414);
  assert.equal(actual.status, 200, native.logs());
  assert.equal(actual.headers.get("cache-control"), "public, max-age=60, stale-while-revalidate=300");
  assert.match(actual.headers.get("server-timing"), /total;dur=\d+/);
  const { GET } = await import("../app/api/player/profile/route.ts");
  const { NextRequest } = await import("next/server");
  const fetchLoopback = globalThis.fetch;
  t.mock.method(globalThis, "fetch", (input, init) => {
    const target = new URL(input instanceof Request ? input.url : input);
    assert.equal(target.hostname, "127.0.0.1", "fixture must not call external sources");
    return fetchLoopback(input, init);
  });
  const legacy = await startTsGetAdapter(GET, NextRequest);
  servers.push(legacy);
  const expected = await request(legacy, 414);
  assert.equal(expected.status, 200);
  assert.equal(actual.data.capture.status, "stored");
  assert.equal(actual.data.risk.score, 20);
  assert.deepEqual(actual.data, expected.data);
  assert.ok(!JSON.stringify(actual.data).includes("moderatorOnly"));
  assert.equal(actual.data.freshness.capturedAt, null);

  await t.test("native PvE cold and refresh behavior, upstream-only old skill data, and existing Regular summary", {
    skip: process.env.PVE_SYNC_HTTP_FIXTURE !== "1" && "debug backend and controlled HTTP fixture required",
  }, async () => {
    const calls = [];
    let version = recent, name = "First PvE capture", paused, pending = null, status = "good";
    const source = createServer(async (req, res) => {
      const url = new URL(req.url, "http://127.0.0.1");
      calls.push({ path: url.pathname, search: url.search, auth: req.headers.authorization, cookie: req.headers.cookie });
      if (pending) await pending;
      await sleep(45);
      if (status === "missing") return res.writeHead(404).end();
      if (status === "error") return res.writeHead(503).end();
      const id = Number(url.pathname.split("/").at(-1).split(".")[0]);
      const access = status === "old-skill" ? 1500000000 : Math.floor(recent / 1000);
      res.setHeader("Content-Type","application/json");
      sendProfile(req, res, { aid:id, updated:version,
        info:{ nickname:name, side:"Usec", experience:30400 },
        skills:{Common:[{Id:"Endurance",Progress:5,LastAccess:access}]},
        achievements:{zed:1710000000},
        pmcStats:{eft:{totalInGameTime:540000,overAllCounters:{Items:[
          {Key:["Sessions","Pmc"],Value:500},{Key:["Deaths"],Value:100},
          {Key:["KilledPmc"],Value:80},{Key:["Kills"],Value:120},{Key:["ExitStatus","Survived","Pmc"],Value:350},
        ]}}},scavStats:{eft:{overAllCounters:{Items:[]}}} });
    });
    try {
      await new Promise(resolve => source.listen(0,"127.0.0.1",resolve));
      const pilot = await start({ NODE_ENV: "test", RUST_PVE_SYNC_TEST_ORIGIN: "http://127.0.0.1:" + source.address().port });
      const coldAid = 9900;
      const cold = await Promise.all(Array.from({ length: 5 }, () => request(pilot, coldAid, "", {
        headers:{authorization:"Bearer do-not-forward",cookie:"local=do-not-forward"},
      })));
      for (const reply of cold) {
        assert.equal(reply.status, 200, JSON.stringify(reply.data) + pilot.logs());
        assert.equal(reply.data.stats.nickname, name);
        assert.equal(reply.data.identity.mode, "pve");
        assert.equal(reply.data.capture.status, "queued");
        assert.deepEqual(reply.data.profile.achievements, {zed:1710000000});
        assert.equal(reply.data.profile.aid, coldAid);
        assert.equal(reply.data.profile.skills.Common[0].Id, "Endurance");
        assert.equal(reply.data.profileUpdatedAt, version);
        assert.ok(reply.data.freshness.capturedAt > 0);
      }
      assert.equal(calls.length, 1);
      assert.deepEqual(calls[0],{path:"/pve/9900.json",search:"",auth:undefined,cookie:undefined});
      const saved = () => f.db.prepare("SELECT nickname,profile_updated_at FROM mode_players WHERE mode='pve' AND aid=9900").get();
      await waitForCondition(() => saved()?.profile_updated_at === version, "fresh PvE materialized");
      const admin = new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH, { readOnly: true });
      try {
        admin.exec("PRAGMA busy_timeout=1000");
        await waitForCondition(() => admin.prepare("SELECT 1 FROM risk_evaluations WHERE aid=9900 AND mode='pve' AND profile_updated_at=?").get(version),
          "native PvE risk published");
      } finally { admin.close(); }

      const previous=name;
      name="Updated PvE"; version+=3000;
      pending=new Promise(resolve=>{paused=resolve;});
      const refresh=await request(pilot,coldAid,"&refresh=1");
      assert.equal(refresh.headers.get("cache-control"),"no-store");
      assert.equal(refresh.data.stats.nickname,previous);
      await waitForCondition(()=>calls.length>=2, "background request started");
      let replied=false;
      const waited=request(pilot,coldAid,"&refresh=1&wait=1").then(result=>{replied=true;return result;});
      await sleep(60);
      assert.equal(replied,false);
      paused();pending=null;
      assert.equal((await waited).data.stats.nickname,name);
      await waitForCondition(()=>saved()?.profile_updated_at===version,"latest captured");
      assert.match(calls[1].search,/^\?v=\d+$/);

      status="old-skill";
      const nonStored=await request(pilot,9901);
      assert.equal(nonStored.status,200);
      assert.equal(nonStored.data.capture.status,"skipped_before_cutoff");
      assert.equal(nonStored.data.freshness.capturedAt,null);
      assert.equal(f.db.prepare("SELECT 1 FROM mode_players WHERE mode='pve' AND aid=9901").get(),undefined);
      status="missing";
      const missing=await request(pilot,9101);
      assert.equal(missing.status,404);
      assert.equal(missing.data.code,"mode_profile_unavailable");
      assert.equal(missing.data.profileSummary.nickname,"Only Regular");
      const missingFallback = await request(pilot, coldAid, "&refresh=1&wait=1");
      assert.equal(missingFallback.data.stats.nickname, name);
      assert.equal(missingFallback.data.capture.status, "refresh_failed");
      assert.equal(missingFallback.headers.get("cache-control"), "no-store");
      status="error";
      assert.equal((await request(pilot,9903)).status,503);
      const errorFallback = await request(pilot, coldAid, "&refresh=1&wait=1");
      assert.equal(errorFallback.data.stats.nickname, name);
      assert.equal(errorFallback.data.capture.status, "refresh_failed");
      assert.equal(errorFallback.headers.get("cache-control"), "no-store");

      if (process.platform !== "win32") {
        status = "good";
        const runner = await start({
          NODE_ENV: "test", RUST_PVE_SYNC_TEST_ORIGIN: "http://127.0.0.1:" + source.address().port,
          RUST_SEASONAL_PROFILE_API_ENABLED: "false", RUST_REGULAR_PROFILE_API_ENABLED: "true",
        });
        const before = saved();
        version = before.profile_updated_at + 3000;
        name = "PvE refresh admitted before shutdown";
        pending = new Promise(resolve => { paused = resolve; });
        let forced = Promise.resolve([]);
        try {
          const callsBefore = calls.length;
          const stale = await request(runner, coldAid, "&refresh=1");
          assert.equal(stale.status, 200);
          assert.equal(stale.data.stats.nickname, before.nickname);
          await waitForCondition(
            () => calls.slice(callsBefore).some(call => call.path === "/pve/9900.json" && call.search),
            "the admitted refresh started using the held loopback origin",
          );
          // Unlike the detached refresh above, these requests cannot admit a capture
          // until their newer upstream replies arrive, after the drain has closed.
          const cases = [
            { mode: "regular", aid: 2100, path: "/profile/2100.json", savedName: "synthetic-owner" },
            { mode: "pve", aid: 414, path: "/pve/414.json", savedName: stored.nickname },
          ];
          forced = Promise.allSettled(cases.map(async ({ mode, aid, savedName }) => {
            const response = await fetch(runner.base + route + `?mode=${mode}&aid=${aid}&refresh=1&wait=1`,
              { signal: AbortSignal.timeout(6000) });
            const body = await response.json();
            assert.equal(response.status, 200);
            assert.equal(response.headers.get("cache-control"), "no-store");
            assert.equal(body.identity.mode, mode);
            assert.equal(body.stats.nickname, savedName);
            assert.equal(body.capture.status, "refresh_failed");
          }));
          await waitForCondition(() => cases.every(({ path }) =>
            calls.slice(callsBefore).some(call => call.path === path && call.search)),
          "both manual refreshes reached the held loopback origin");
          const exit = once(runner.child, "close");
          assert.equal(runner.child.kill("SIGTERM"), true);
          const port = Number(new URL(runner.base).port);
          const until = Date.now() + 1500;
          let closed = false;
          while (!closed && Date.now() < until) {
            closed = await new Promise(resolve => {
              const socket = createConnection({ host: "127.0.0.1", port });
              socket.once("connect", () => { socket.destroy(); resolve(false); });
              socket.once("error", error => resolve(error.code === "ECONNREFUSED"));
              socket.setTimeout(100, () => { socket.destroy(); resolve(false); });
            });
            if (!closed) await sleep(10);
          }
          assert.ok(closed, "listener closes while the profile response is still withheld");
          paused();
          pending = null;
          for (const result of await forced) {
            if (result.status === "rejected") throw result.reason;
          }
          assert.deepEqual(await Promise.race([exit, sleep(2500, null, { ref: false })]), [0, null], runner.logs());
          assert.equal(saved()?.profile_updated_at, version);
          assert.equal(saved()?.nickname, name);
          const scopeEvent = runner.logs().trim().split("\n").flatMap(line => {
            try { const event = JSON.parse(line); return event.event === "persistent_profile_capture_drain_v1" ? [event] : []; }
            catch { return []; }
          });
          assert.deepEqual(scopeEvent, [{ event: "persistent_profile_capture_drain_v1", drained: true, incomplete: 0 }]);
        } finally {
          if (pending) { paused(); pending = null; }
          await forced;
        }
      }
    } finally { source.closeAllConnections(); source.close(); }
  });
});
