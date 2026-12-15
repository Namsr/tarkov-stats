import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAnalyticsStore } from "../lib/admin/analytics-db.ts";
import { computeAdminReport } from "../lib/admin/report-compute.ts";
import { createSystemMetricsStore } from "../lib/admin/system-metrics.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const route="/api/admin/health-report";
const secret="synthetic signing key used only in health report tests";
async function cookie(sub){
  return "session="+await new SignJWT({sub,name:"Fixture",email:"sample@example.invalid"})
    .setProtectedHeader({alg:"HS256"}).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
test("native admin health report handles protected polling, retained result, and failed refresh", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-admin-health-http-"));
  function file(name){return join(dir,name+".db");}
  const env={AUTH_SECRET:secret,ADMIN_GOOGLE_SUB:"fixture-admin",ADMIN_ANALYTICS_SQLITE_PATH:file("analytics"),
    SYSTEM_METRICS_SQLITE_PATH:file("system"),SYSTEM_METRICS_INGEST_TOKEN:"",
    AVERAGE_PUBLICATIONS_ENABLED:"false",AVERAGE_PUBLICATION_SQLITE_PATH:file("publications"),NODE_ENV:"production"};
  const previous = Object.entries(env).map(([key]) => [key, process.env[key]]);
  let main,vps;
  const clients=[];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(clients.map(client => client.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally {
      for (const [key, value] of previous) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
      try { main?.close(); } finally {
        try { vps?.close(); } finally { removeClosedFixture(t, dir); }
      }
    }
  });
  Object.assign(process.env,env);
  main=new DatabaseSync(file("analytics"));
  vps=new DatabaseSync(file("system"));
  createAnalyticsStore(main,{progressionDbPath:null});
  createSystemMetricsStore(vps);
  const event=main.prepare("INSERT INTO request_events(occurred_at,host,operation,mode,aid,outcome,status,latency_ms,request_id,storage,failure_stage,error_code) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)");
  const now=Date.now()-4000;
  event.run(now,"tarkovstats.online","player_profile","regular",771,"error",503,1000,"synthetic-private",null,"upstream","bad_profile_fixture");
  event.run(now+200,"tarkovstats.online","player_profile","regular",772,"success",200,300,null,null,null,null);
  event.run(now+300,"tarkovstats.ru","risk_evaluation","pve",773,"error",503,2400,"background-private",null,"storage",null);
  const native=await startRustBackend({...env, PATH:"",RUST_TEST_HEALTH_SAMPLE_MS:"40"});clients.push(native);
  const admin=await cookie("fixture-admin");
  const user=await cookie("ordinary-user");
  const request=(server,query="",token=admin)=>fetch(server.base+route+query,
    {signal:AbortSignal.timeout(10_000),...(token?{headers:{cookie:token}}:{})});
  for(const [query,cookie,want] of [["",null,401],["",user,403],["","session=fake",401],
    ["?refresh=",admin,400],["?refresh=2",admin,400],["?period=bad",admin,400],["?domain=bad",admin,400]]){
    const denied=await request(native,query,cookie);
    assert.equal(denied.status,want,native.logs());
    assert.equal(denied.headers.get("cache-control"),"no-store");
    assert.equal(denied.headers.get("x-robots-tag"),"noindex");
    assert.equal((await denied.text()).includes("synthetic-private"),false);
  }
  await sleep(220);
  const period="?period=15m&domain=tarkovstats.online";
  async function poll(server,query){
    for(let i=0;i<80;i++){
      const reply=await request(server,query);
      const state=await reply.json();
      if(reply.status!==202)return {status:reply.status,state};
      await sleep(20);
    }
    assert.fail("report did not settle: "+server.logs());
  }
  const initial=await request(native,period);
  assert.equal(initial.status,202);
  const first=await initial.json();
  assert.equal(first.status,"running");
  assert.equal(first.report,null);
  const settled=await poll(native,period);
  assert.equal(settled.status,200);
  assert.equal(settled.state.startedAt,first.startedAt);
  const actual=settled.state.report;
  const legacy=await computeAdminReport({period:"15m",domain:"tarkovstats.online",now:first.startedAt});
  const runtime=actual.diagnostics.runtime;
  assert.equal(runtime.retentionSamples,120);
  if(process.platform==="linux" && process.env.RUST_TEST_NATIVE_HEALTH_DEBUG==="1"){
    assert.equal(runtime.available,true);
    assert.ok(runtime.sampleCount>=2);
  }
  if(runtime.available){
    assert.ok(runtime.samples.every(sample=>sample.runtimeEngine==="tokio"&&sample.at<=first.startedAt&&sample.at>=actual.diagnostics.from));
    assert.equal(runtime.latest.eventLoop.p99Ms,null);
    assert.ok(runtime.latest.memory.rss>0,JSON.stringify(runtime.latest));
    assert.ok(runtime.latest.cpuPercent>=0);
  }
  assert.deepEqual({...actual,diagnostics:{...actual.diagnostics,runtime:legacy.diagnostics.runtime}},legacy);
  assert.equal(actual.health.issues.length,1);
  assert.equal(actual.health.issues[0].aid,771);
  assert.equal(actual.health.p95Ms,300);
  const failedWhileLocked=await(async()=>{
    main.exec("BEGIN EXCLUSIVE");
    try{
      const changed=await request(native,period+"&refresh=1");
      assert.equal(changed.status,202);
      const interim=await changed.json();
      assert.equal(interim.report.generatedAt,first.startedAt);
      assert.equal(interim.status,"running");
      const simultaneous=await Promise.all([request(native,period+"&refresh=1"),request(native,period)]);
      for(const resp of simultaneous){
        const body=await resp.json();
        assert.equal(body.startedAt,interim.startedAt);
        assert.equal(body.report.generatedAt,first.startedAt);
      }
      return await poll(native,period);
    }finally{main.exec("ROLLBACK");}
  })();
  assert.equal(failedWhileLocked.status,503);
  assert.equal(failedWhileLocked.state.status,"error");
  assert.equal(failedWhileLocked.state.report.generatedAt,first.startedAt);
  assert.equal((await request(native,period)).status,503);
  const retried=await request(native,period+"&refresh=1");
  assert.equal(retried.status,202);
  const next=await poll(native,period);
  assert.equal(next.status,200);
  assert.ok(next.state.report.generatedAt>actual.generatedAt);
  assert.equal(next.state.report.health.issues.length,1);
  const missingPath=file("absent");
  const empty=await startRustBackend({...env,PATH:"",ADMIN_ANALYTICS_SQLITE_PATH:missingPath,
    SYSTEM_METRICS_SQLITE_PATH:file("unknown-system")});clients.push(empty);
  assert.equal((await request(empty)).status,202);
  const ready=await poll(empty,"");
  assert.equal(ready.status,200);
  assert.equal(ready.state.report.storageAvailable,false);
  assert.equal(ready.state.report.health,null);
  assert.equal(ready.state.report.diagnostics.system.available,false);
  assert.equal(existsSync(missingPath),false);
  assert.equal(existsSync(file("unknown-system")),false);
});
