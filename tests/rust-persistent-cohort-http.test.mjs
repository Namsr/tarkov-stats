import assert from "node:assert/strict";
import { existsSync, mkdirSync, rmSync, symlinkSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { assertCohortParity, createCohortFixture, rustCohortBinary, seedRouteOwners } from "./fixtures/rust-cohort-data.mjs";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

const route = "/api/average/cohort";
async function get(app, query) {
  const response = await fetch(app.base + route + "?" + query, { signal: AbortSignal.timeout(18000) });
  return { status: response.status, headers: response.headers, body: await response.json() };
}

test("Regular and PvE native HTTP cohort preserves the legacy contract", { timeout: 60000 }, async (t) => {
  const f = await createCohortFixture("rust-persistent-cohort-http-");
  const apps = [];
  process.env.PERSISTENT_COHORT_SNAPSHOT_BACKEND = "typescript";
  process.env.REGULAR_COHORT_BACKEND = "typescript";
  process.env.PVE_COHORT_BACKEND = "typescript";
  process.env.AVERAGE_PUBLICATIONS_ENABLED = "false";
  process.env.NODE_ENV = "production";
  const { GET } = await import("../app/api/average/cohort/route.ts");
  const { NextRequest } = await import("next/server");
  const { stopCohortWorkersForTests } = await import("../lib/cohort-worker.ts");
  const ts = await startTsGetAdapter(GET, NextRequest);
  t.after(async () => {
    for (const app of apps) await app.stop();
    stopCohortWorkersForTests();
    await ts.stop();
    f.db.close();
    try { rmSync(f.directory, { recursive: true, force: true }); } catch { /* Windows can keep reference DB handles open. */ }
  });
  const a = await seedRouteOwners(9000, 1, "regular");
  await seedRouteOwners(9000, 1, "pve");
  const participants = Array.from({ length: 60 }, (_, j) => ({
    aid: 10000 + j, hours: 920 + j * 2, pmc_raids: 465 + j, total_raids: 465 + j,
    kd_ratio: 1 + j / 20, pmc_kd_ratio: j / 50, pvp_stats_known: 1,
    pvp_stats_version: 1, pmc_killed_pmc: j * 10, level: j % 31, pmc_survival_rate: j + 15,
    profile_updated_at: Date.now() - (j % 4 === 0 ? 100 * 86400000 : 86400000),
  }));
  f.seed(participants, Date.now(), "regular");
  f.seed(participants, Date.now(), "pve");
  // For Regular mark an exact zero; for PvE preserve a legacy player with unknown PMC K/D.
  const progression = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  const recode = progression.prepare("UPDATE progression_snapshots SET stats_json=json_set(stats_json,?1,?2) WHERE mode=?3 AND aid=9000");
  recode.run("$.pmcKilledPmc", 0, "regular");
  progression.exec("UPDATE progression_snapshots SET stats_json=json_set(stats_json,'$.pvpStatsKnown',json('false'),'$.pvpStatsVersion',1,'$.pmcKilledPmc',10) WHERE mode='pve' AND aid=9000");
  progression.close();

  const noNodeEnv = {};
  if (process.platform !== "win32") {
    const nice = ["/usr/bin/nice", "/bin/nice"].find(existsSync);
    assert.ok(nice, "native worker uses the system nice utility on Unix");
    const bin = join(f.directory, "only-nice");
    mkdirSync(bin);
    symlinkSync(nice, join(bin, "nice"));
    noNodeEnv.PATH = bin;
  }
  const oldDatabase = process.env.AVERAGE_PUBLICATION_SQLITE_PATH;
  const database = join(f.directory, "axum-averages.db");
  async function start(extra = {}) {
    const app = await startRustBackend({ ...noNodeEnv, RUST_COHORT_BIN: rustCohortBinary(),
      ARENA_COHORT_API_UPSTREAM: "web:3000", RUST_PERSISTENT_COHORT_API_ENABLED:"true",
      AVERAGE_PUBLICATION_SQLITE_PATH: database, ...extra });
    apps.push(app);
    return app;
  }
  const native = await start();
  async function compare(query, expectedStatus = 200, app = native) {
    const rust = await get(app, query).catch((error) => { throw new Error(app.logs(), {cause:error}); });
    const old = await get(ts, query);
    assert.equal(rust.status, expectedStatus, JSON.stringify(rust.body)+" : "+app.logs());
    assert.equal(old.status, expectedStatus, JSON.stringify(old.body));
    if (expectedStatus === 200) {
      assertCohortParity(rust.body, old.body, query);
      assert.match(rust.headers.get("x-statistics-generated-at") ?? "", /^\d+$/);
    } else assert.deepEqual(rust.body, old.body, query);
    for (const header of ["cache-control", "x-statistics-stale", "retry-after"]) {
      assert.equal(rust.headers.get(header), old.headers.get(header), header);
    }

    assert.match(rust.headers.get("server-timing") ?? "", /(?:^|, )total;dur=\d+$/);
    return rust.body;
  }
  await t.test("modes, window, statistic, and saved PMC zero vs unknown", async () => {
    for (const mode of ["regular", "pve"]) for (const period of ["all", "90d"]) {
      for (const statistic of ["median", "trimmed_mean"]) {
        const response = await compare("mode=" + mode + "&aid=" + a.matched[0] + "&period=" + period + "&statistic=" + statistic);
        assert.equal(response.quality, "sufficient");
        assert.ok(response.n >= 20);
        assert.equal(response.identity.mode, mode);
        if (mode === "regular") assert.ok(response.percentiles.killed_pmc_per_raid.percentile !== null);
        else {
          assert.equal(response.percentiles.pmc_kd_ratio.percentile, null);
          assert.equal(response.percentiles.killed_pmc_per_raid.percentile, null);
        }
      }
    }
    await compare("aid=0x2328&center=0&dimension=bogus&excludeAid=2&cycle=%20persistent%20");
    const cached = await start({ RUST_COHORT_BIN: join(f.directory, "missing-worker") });
    await compare("aid=9000", 200, cached);
    const cold = await get(cached, "aid=9001");
    assert.equal(cold.status, 503);
    assert.equal(cold.body.code, "comparison_unavailable");
  });
  await t.test("both HTTP servers read the same persisted cache format", async () => {
    const { resetDynamicAverageCacheForTests } = await import("../lib/average-dynamic-cache.ts");
    const key = "aid=9000";
    const old = await get(ts, key);
    const coldRust = await start({AVERAGE_PUBLICATION_SQLITE_PATH:oldDatabase,RUST_COHORT_BIN:join(f.directory,"unused")});
    const fromOld = await get(coldRust, key);
    assert.equal(fromOld.status,200);
    assert.deepEqual(fromOld.body,old.body);
    assert.equal(fromOld.headers.get("x-statistics-generated-at"),old.headers.get("x-statistics-generated-at"));
    const before = await get(native,key);
    resetDynamicAverageCacheForTests();
    process.env.AVERAGE_PUBLICATION_SQLITE_PATH = database;
    try {
      const fromRust = await get(ts,key);
      assert.equal(fromRust.status,200);
      assert.deepEqual(fromRust.body,before.body);
      assert.equal(fromRust.headers.get("x-statistics-generated-at"),before.headers.get("x-statistics-generated-at"));
    } finally {
      process.env.AVERAGE_PUBLICATION_SQLITE_PATH = oldDatabase;
      resetDynamicAverageCacheForTests();
    }
  });
  await t.test("query validation, routing opt-ins, and unavailable SQLite", async () => {
    for (const query of ["aid=0", "aid=9007199254740992","aid=9000&statistic=","aid=9000&period=",
      "aid=9000&cycle=%20", "aid=9000&cycle=c101", "mode=unknown", "mode=seasonal",
      "mode=seasonal&cycle=c101&period=90d", "mode=seasonal&cycle=c101"]) await compare(query, 400);
    const coexist = await start({ ARENA_COHORT_API_UPSTREAM: "web:3001" });
    await compare("aid=9000", 200, coexist);
    assert.equal((await get(coexist,"mode=arena&aid=0")).status,400);
    const disabled = await start({RUST_PERSISTENT_COHORT_API_ENABLED:"false"});
    assert.equal((await fetch(disabled.base+route+"?aid=9000")).status,404);
    const missing = join(f.directory, "no-players.db");
    const noDb = await start({SQLITE_PATH:missing,AVERAGE_PUBLICATION_SQLITE_PATH:join(f.directory,"no-db-cache.db")});
    const result = await get(noDb,"aid=9000");
    assert.deepEqual(result.body,{identity:{aid:9000,mode:"regular",cycleId:"persistent"},
      code:"comparison_unavailable",error:"Failed to compute comparison cohort"});
    assert.equal(result.status,503);
    assert.equal(existsSync(missing),false);
  });
  await t.test("canonical upstream, coalescing, wrong identity, and no player writes", {
    skip: process.env.RUST_PERSISTENT_COHORT_HTTP_FIXTURE !== "1" && "debug backend and controlled HTTP fixture required",
  }, async (st) => {
    const calls = [];
    const profile = (aid) => ({ aid, updated: Date.now(), info:{nickname:"cold",side:"Usec",experience:30400},
      skills:{Common:[]}, achievements:{}, pmcStats:{eft:{totalInGameTime:3600000,overAllCounters:{Items:[
        {Key:["Sessions","Pmc"],Value:500},{Key:["Deaths"],Value:250},{Key:["KilledPmc"],Value:0},
        {Key:["Kills"],Value:1500},{Key:["ExitStatus","Survived","Pmc"],Value:250},
      ]}}} });
    const upstream = createServer((request, response) => {
      calls.push(request.url);
      const aid = Number(/\/(\d+)\.json$/.exec(request.url)?.[1]);
      if (aid === 9101) { response.writeHead(404).end(); return; }
      if (aid === 9103) { response.writeHead(503).end(); return; }
      if (aid === 9104) { response.writeHead(302,{Location:"/profile/9100.json"}).end(); return; }
      response.setHeader("Content-Type","application/json");
      response.end(JSON.stringify(profile(aid === 9102 ? 9100 : aid)));
    });
    await new Promise((ok,reject)=>{ upstream.once("error",reject); upstream.listen(0,"127.0.0.1",ok); });
    st.after(()=>new Promise((ok)=>upstream.close(ok)));
    const local = "http://127.0.0.1:"+upstream.address().port+"/";
    const original = globalThis.fetch;
    st.after(()=>{ globalThis.fetch=original; });
    globalThis.fetch = (input, options) => {
      const url = new URL(input);
      if (url.hostname === "players.tarkov.dev") return original(local + url.pathname.slice(1), options);
      return original(input,options);
    };
    const cold = await start({RUST_TEST_COHORT_PUBLIC_PROFILE_BASE:local});
    const reads = await Promise.all(Array.from({length:6},()=>get(cold,"aid=9100")));
    for (const read of reads) assert.equal(read.status,200,JSON.stringify(read.body)+" : "+cold.logs()+" ; "+JSON.stringify(calls));
    assert.deepEqual(calls,["/profile/9100.json"]);
    await compare("aid=9100",200,cold);
    await compare("mode=pve&aid=9100",200,cold);
    await compare("aid=9101",404,cold);
    await compare("aid=9102",503,cold);
    await compare("aid=9103",503,cold);
    assert.equal((await get(cold,"aid=9104")).status,503);
    assert.equal(calls.filter((p)=>p==="/profile/9100.json").length,2,"redirect never followed");
    assert.deepEqual([...new Set(calls)].sort(),["/profile/9100.json","/profile/9101.json","/profile/9102.json",
      "/profile/9103.json","/profile/9104.json","/pve/9100.json"].sort());
    assert.equal(f.db.prepare("SELECT count(*) n FROM players WHERE aid BETWEEN 9100 AND 9104").get().n,0);
    assert.equal(f.db.prepare("SELECT count(*) n FROM mode_players WHERE aid BETWEEN 9100 AND 9104").get().n,0);
  });
});
