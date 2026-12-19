import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { registerHooks } from "node:module";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { promisify } from "node:util";
import { createSeasonalPopulationFixture, SEASONAL_TEST_CYCLE } from "./fixtures/rust-seasonal-population-data.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({resolve(specifier,context,nextResolve) {
  try {return nextResolve(specifier,context);}
  catch (error) {
    if(specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return nextResolve(`${specifier}.ts`,context);
    throw error;
  }
}});

async function waitForOracleTelemetry(pending, timeoutMs = 2000) {
  let timer;
  try {
    return await Promise.race([
      pending,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error("Timed out waiting for Seasonal risk oracle telemetry to commit")), timeoutMs);
      }),
    ]);
  } finally { clearTimeout(timer); }
}

test("Seasonal risk oracle telemetry timeout is bounded and diagnostic", async () => {
  await assert.rejects(waitForOracleTelemetry(new Promise(() => {}), 25),
    /Timed out waiting for Seasonal risk oracle telemetry to commit/);
});

test("native Seasonal risk publishes only active cycle from the same seasonal sample as TypeScript", async (t) => {
  const f = await createSeasonalPopulationFixture("rust-seasonal-risk-publication-");
  t.after(() => f.cleanup());
  const cycleId=SEASONAL_TEST_CYCLE, previous="archive-s0", aid=2120;
  const now=Date.now(), day=86_400_000, start=now-20*day, version=now-day;
  const env = {
    SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:cycleId,SEASONAL_STARTS_AT:new Date(start).toISOString(),
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json",
    SEASONAL_COLLECTION_SOURCE:"operator",
  };
  Object.assign(process.env,env);
  const target = { aid,nickname:"Native target",lifetime_pvp_hours:150,pmc_raids:500,
    pmc_survived:380,pmc_deaths:60,pmc_kills:900,killed_pmc:550,longest_win_streak:21 };
  f.seed([{ ...target, snapshot: { pmc_kills:900,killed_pmc:550,prestige:2,longest_win_streak:21,
    pmc_deaths:60,pmc_raids:500,pmc_survived:380,achievements:JSON.stringify([{id:"a",unlockedAt:start+2*day}]) } }], now);
  f.seed(Array.from({ length: 95 }, (_, i) => ({
    aid: 100 + i, pmc_raids:i<35?500:1600, lifetime_pvp_hours:i<35?150:1110,
    confirmed_banned:i===0?1:0,snapshot:{pmc_raids:i<35?500:1600,pmc_deaths:i===15?0:180+i,
      pmc_survived:200+i,pmc_kills:700+i,killed_pmc:220+i,longest_win_streak:i%13,prestige:i%3,
      achievements:i<18?JSON.stringify([{id:"a",unlockedAt:start+(6+i%4)*day}]):"[]"},
  })), now);
  f.seed([{...target,cycle_id:previous,snapshot:{achievements:"[]"}}],now);
  f.seasonalDb.prepare("UPDATE season_cycles SET starts_at=? WHERE cycle_id=?").run(start,cycleId);
  f.seasonalDb.prepare("INSERT INTO excluded_players(aid,reason,created_at) VALUES(?,?,?)").run(101,"test-only",now);
  const { getSeasonalStore } = await import("../lib/seasonal/storage.ts");
  const { evaluateAndStoreRisk, seasonalRiskInput } = await import("../lib/admin/risk-service.ts");
  const { getModerationStore, getRiskEvaluation } = await import("../lib/admin/moderation-db.ts");
  const moderation = await getModerationStore();
  const identity={aid,mode:"seasonal",cycleId};
  const subject=await (await getSeasonalStore()).getProfile(identity);
  assert.equal(subject.profileUpdatedAt,version);
  const call=(args,extra={})=>promisify(execFile)(rustBackendBinary(),["refresh-seasonal-risk",...args.map(String)],{
    timeout:8000,encoding:"utf8",env:{...process.env,PATH:"",...extra},
  }).then(({stdout})=>JSON.parse(stdout));
  const dry=await call([cycleId,aid,now]);
  assert.equal(dry.published,false);
  assert.equal(await getRiskEvaluation(identity),null);
  const oracle=await evaluateAndStoreRisk(seasonalRiskInput(subject,now));
  // The TS oracle sends request timing to the same admin DB asynchronously.
  // Wait for that store/record before starting a separate SQLite writer.
  const { getAnalyticsStore } = await import("../lib/admin/analytics-db.ts");
  assert.ok(await waitForOracleTelemetry(getAnalyticsStore()), "Seasonal risk oracle analytics store unavailable");
  const telemetry=new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH,{readOnly:true});
  try {
    const rows=telemetry.prepare(`SELECT mode,outcome,status FROM request_events WHERE operation='risk_evaluation'`).all();
    assert.deepEqual(rows.map(row=>({ ...row })), [{mode:"seasonal",outcome:"success",status:200}],
      "the oracle request event must be committed before the native publisher opens its writer");
  } finally { telemetry.close(); }
  assert.equal(oracle.sampleN,33);
  function parity(actual,expected) {
    assert.equal(actual.score,expected.score);
    assert.equal(actual.tier,expected.tier);
    assert.equal(actual.sampleN,expected.sampleN);
    assert.equal(actual.basedOnSample,expected.basedOnSample);
    assert.deepEqual(actual.factors.map(factor=>factor.key),expected.factors.map(factor=>factor.key));
    for (const [i, factor] of actual.factors.entries()) {
      const expectedFactor=expected.factors[i];
      for(const field of ["value","points","z"]){
        if(expectedFactor[field]===null)assert.equal(factor[field],null);
        else assert.ok(Math.abs(factor[field]-expectedFactor[field])<1e-10,`${field}: ${factor[field]} vs ${expectedFactor[field]}`);
      }
      assert.equal(factor.available,expectedFactor.available);
    }
  }
  parity(dry.risk,oracle);
  moderation.saveRisk({aid,mode:"seasonal",cycleId:previous,score:9,tier:"low",factors:[],
    scoreVersion:2,profileUpdatedAt:version,evaluatedAt:now});
  const native=await call([cycleId,aid,now+1,"--publish"]);
  assert.equal(native.state,"published");
  parity(native.risk,oracle);
  assert.equal((await getRiskEvaluation(identity)).evaluatedAt,now+1);
  assert.equal((await getRiskEvaluation({...identity,cycleId:previous})).score,9);
  assert.equal((await call([cycleId,aid,now,"--publish"])).state,"retained");
  assert.equal((await call([cycleId,9999,now,"--publish"])).state,"missing");
  await assert.rejects(call([previous,aid,now+2,"--publish"]),/active cycle/);
  const absence=join(f.directory,"not-created.db");
  await assert.rejects(call([cycleId,aid,now+2,"--publish"],{ADMIN_ANALYTICS_SQLITE_PATH:absence}),/unavailable/);
  assert.equal(existsSync(absence),false);

  const admin=new DatabaseSync(process.env.ADMIN_ANALYTICS_SQLITE_PATH);
  try{
    admin.exec("CREATE TRIGGER seasonal_rollback BEFORE UPDATE ON risk_evaluations WHEN OLD.mode='seasonal' BEGIN SELECT RAISE(FAIL,'simulate'); END");
    await assert.rejects(call([cycleId,aid,now+2,"--publish"]),/unavailable/);
    assert.equal((await getRiskEvaluation(identity)).evaluatedAt,now+1);
  }finally{admin.close();}
});
