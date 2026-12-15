import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { pathToFileURL } from "node:url";
import { SignJWT } from "jose";
import { startRustBackend, startTsGetAdapter } from "./fixtures/rust-seasonal-http.mjs";

registerHooks({resolve(specifier,context,nextResolve) {
  if(specifier==="@/lib/admin-auth"){
    return {shortCircuit:true,url:"data:text/javascript,"+encodeURIComponent("export async function requireAdmin(){return {ok:true}}")};
  }
  if(specifier==="next/server")return nextResolve("next/server.js",context);
  if(specifier.startsWith("@/"))return {shortCircuit:true,url:pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href};
  try {return nextResolve(specifier,context);}
  catch(error) {
    if(specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier))return nextResolve(`${specifier}.ts`,context);
    throw error;
  }
}});

const secret="synthetic admin summary fixture session";
const providerKey="synthetic cloudflare token for summary fixture";
const route="/api/admin/summary";
const day=86_400_000;
async function cookie(sub) {
  return "session="+await new SignJWT({sub,name:"Fixture",email:"fixture@example.invalid"})
    .setProtectedHeader({alg:"HS256"}).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
function group(host,time,views,visits){
  return{count:views,sum:{visits},avg:{sampleInterval:1},dimensions:{requestHost:host,datetimeHour:time,requestPath:"/"}};
}

test("native admin overview preserves real analytics and isolated moderation contracts", {timeout:45_000}, async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-admin-summary-"));
  const file=key=>join(dir,key+".db");
  const env={ ADMIN_ANALYTICS_SQLITE_PATH:file("analytics"),SQLITE_PATH:file("players"),
    PROGRESSION_SQLITE_PATH:file("progr"),BANS_SQLITE_PATH:file("bans"),REPORTS_SQLITE_PATH:file("reports"),
    CLOUDFLARE_ACCOUNT_ID:"",CLOUDFLARE_ANALYTICS_API_TOKEN:"",
    AUTH_SECRET:secret,ADMIN_GOOGLE_SUB:"fixture-admin",NODE_ENV:"production",
  };
  const previous = Object.entries(env).map(([key]) => [key, process.env[key]]);
  const clients=[];const databases=[];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(clients.map(client => client.stop()));
      const closes = await Promise.allSettled(databases.map(async db => db.close()));
      const failed = [...results, ...closes].find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally {
      for (const [key, value] of previous) {
        if (value === undefined) delete process.env[key];
        else process.env[key] = value;
      }
      removeClosedFixture(t, dir);
    }
  });
  Object.assign(process.env,env);
  async function start(extra={}){
    const app=await startRustBackend({...env, PATH:"", ...extra});clients.push(app);return app;
  }
  const admin=await cookie("fixture-admin");
  const nonAdmin=await cookie("wrong");
  const request=async(app,tail="",token=admin)=>fetch(app.base+route+tail,{
    ...(token?{headers:{cookie:token}}:{}),signal:AbortSignal.timeout(10_000),
  });
  const app=await start();
  for(const [query,cookie,want] of [["",null,401],["",nonAdmin,403],["?period=bogus",admin,400],
    ["?domain=example.invalid",admin,400]]){
    const denied=await request(app,query,cookie);
    assert.equal(denied.status,want,app.logs());
    assert.equal(denied.headers.get("cache-control"),"no-store");
    assert.equal(denied.headers.get("x-robots-tag"),"noindex");
  }
  const empty=await(await request(app)).json();
  assert.equal(empty.storageAvailable,false);
  assert.equal(empty.traffic.reason,"not_configured");
  assert.equal(empty.health,null);
  assert.equal(empty.suspicious,null);
  assert.equal(existsSync(file("analytics")),false);

  const analyticsDb=new DatabaseSync(file("analytics"));databases.push(analyticsDb);
  const {createAnalyticsStore}=await import("../lib/admin/analytics-db.ts");
  const {getModerationStore}=await import("../lib/admin/moderation-db.ts");
  createAnalyticsStore(analyticsDb);
  const moderation=await getModerationStore();
  const now=Date.now();
  const event=analyticsDb.prepare("INSERT INTO request_events(occurred_at,host,operation,aid,nickname,outcome,status,latency_ms,cache) VALUES(?,?,?,?,?,?,?,?,?)");
  for(const [time,host,operation,outcome,status,cache] of [
    [now-4_000,"tarkovstats.online","player_search","success",200,"hit"],
    [now-5_000,"tarkovstats.ru","player_search","success",200,"miss"],
    [now-300_000,"tarkovstats.ru","player_profile","error",503,"bypass"],
    [now-900_100,"tarkovstats.ru","player_profile","rate_limited",429,null],
    [now-1_200_000,"tarkovstats.ru","player_profile","not_found",404,null],
    [now-12_000,"tarkovstats.ru","risk_evaluation","error",503,null],
    [now-day-600_000,"tarkovstats.online","player_search","success",200,"hit"],
    [now-8*day,"tarkovstats.ru","player_profile","error",502,null],
  ])event.run(time,host,operation,99,"private-nickname",outcome,status,21,cache);
  const view=analyticsDb.prepare("INSERT INTO page_views(occurred_at,host,path,visitor_id,referrer_host) VALUES(?,?,?,?,?)");
  for(const [time,host,path,visitor,ref] of [
    [now-2_000,"tarkovstats.ru","/","private-session","a.invalid"],
    [now-905_000,"tarkovstats.ru","/","private-session","a.invalid"],
    [now-600_000,"tarkovstats.online","/player/:account","visitor2",null],
    [now-2*day,"tarkovstats.ru","/","visitor3","b.invalid"],
    [now-8*day,"tarkovstats.ru","/previous","visitor3",null],
  ])view.run(time,host,path,visitor,ref);
  const date=new Date(now).toISOString().slice(0,10);
  analyticsDb.prepare("INSERT INTO auth_activity_daily VALUES(?,?,?,?)").run(date,"private-sub-hash",2,3);
  const risk=(aid,mode,score,tier)=>moderation.saveRisk({aid,mode,cycleId:mode==="seasonal"?"synthetic":"persistent",
    score,tier,factors:[],scoreVersion:4,evaluatedAt:now,profileUpdatedAt:now});
  risk(4,"regular",44,"medium");risk(5,"regular",53,"high");risk(6,"seasonal",80,"severe");
  risk(6,"regular",45,"high");risk(7,"arena",100,"severe");risk(8,"pve",5,"low");
  moderation.setReview({aid:5,status:"reviewed",note:"private-moderator-note"});
  const bans=new DatabaseSync(file("bans"));databases.push(bans);
  // A confirmation without a matching account row still marks an otherwise
  // selected profile, while a confirmed authority can itself select an AID.
  bans.exec("CREATE TABLE IF NOT EXISTS banned_accounts(aid INTEGER PRIMARY KEY,source TEXT); CREATE TABLE IF NOT EXISTS ban_confirmations(aid INTEGER,source TEXT);");
  const bannedColumns=bans.prepare("PRAGMA table_info(banned_accounts)").all().map(row=>row.name);
  if(bannedColumns.includes("first_banned_at")) bans.prepare(`INSERT INTO banned_accounts(aid,first_banned_at,last_confirmed_at,source,profile_updated_at)
    VALUES(?,?,?,'fixture',?)`).run(8,now,now,now);
  else bans.prepare("INSERT INTO banned_accounts VALUES(8,'fixture')").run();
  const reports=new DatabaseSync(file("reports"));databases.push(reports);
  reports.exec("CREATE TABLE IF NOT EXISTS suspect_reports(aid INTEGER NOT NULL);");
  const reportCols=reports.prepare("PRAGMA table_info(suspect_reports)").all().map(row=>row.name);
  if(reportCols.length===1)reports.exec("INSERT INTO suspect_reports VALUES(9),(5),(5)");

  const {GET}=await import("../app/api/admin/summary/route.ts");
  const {NextRequest}=await import("next/server");
  const legacy=await startTsGetAdapter(GET,NextRequest);clients.push(legacy);
  const fetchLoopback=globalThis.fetch;
  t.mock.method(globalThis,"fetch",(input,init)=>{
    assert.equal(new URL(input instanceof Request?input.url:input).hostname,"127.0.0.1","fixture must not call external sources");
    return fetchLoopback(input,init);
  });
  for(const query of ["","?period=15m&domain=tarkovstats.ru","?period=24h&domain=tarkovstats.online","?period=90d"]){
    const actual=await(await request(app,query)).json();
    const clock=t.mock.method(Date,"now",()=>actual.generatedAt);
    const expected=await(await request(legacy,query)).json();
    clock.mock.restore();
    assert.deepEqual(actual,expected,query);
    assert.equal(actual.suspicious.severe,1);
    assert.ok(!JSON.stringify(actual).includes("private-"));
  }

  await t.test("both real Cloudflare windows are requested only after auth",{
    skip:process.env.RUST_TRAFFIC_HTTP_FIXTURE!=="1" && "debug native backend and controlled HTTP fixture required",
  },async()=>{
    const seen=[];
    const provider=createServer(async(req,res)=>{
      let text="";for await(const chunk of req)text+=chunk;
      const parsed=JSON.parse(text),range=parsed.variables.filter.AND[0];
      seen.push({authorization:req.headers.authorization,range});
      const groupNow=group("tarkovstats.ru",range.datetime_leq,8,4);
      res.setHeader("Content-Type","application/json");
      res.end(JSON.stringify({data:{viewer:{accounts:[{domains:[groupNow],series:[groupNow]}]}}}));
    });
    try{
      await new Promise((resolve, reject) => {
        provider.once("error", reject);
        provider.listen(0, "127.0.0.1", resolve);
      });
      const pilot=await start({CLOUDFLARE_ACCOUNT_ID:"test-account",CLOUDFLARE_ANALYTICS_API_TOKEN:providerKey,
        RUST_TEST_TRAFFIC_FIXTURE_URL:`http://127.0.0.1:${provider.address().port}/client/v4/graphql`});
      const denied=await request(pilot,"",nonAdmin);
      assert.equal(denied.status,403);assert.equal(seen.length,0);
      const reply=await(await request(pilot,"?period=24h")).json();
      assert.equal(seen.length,2);
      assert.ok(seen.every(row=>row.authorization==="Bearer "+providerKey && row.range.bot===0));
      seen.sort((a,b)=>a.range.datetime_geq.localeCompare(b.range.datetime_geq));
      assert.equal(seen[0].range.datetime_leq,seen[1].range.datetime_geq);
      assert.equal(reply.metrics.visits,4);
      assert.equal(reply.previous.visits,4);
      assert.equal(reply.traffic.from,seen[1].range.datetime_geq);
      assert.equal(reply.traffic.to,seen[1].range.datetime_leq);
      assert.ok(!JSON.stringify(reply).includes(providerKey));
    }finally{
      if (provider.listening) {
        const closed = new Promise((resolve, reject) => {
          provider.close(error => error ? reject(error) : resolve());
        });
        provider.closeAllConnections();
        await closed;
      }
    }
  });
});
