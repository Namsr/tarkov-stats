import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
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
const route="/api/admin/accounts";
async function cookie(sub) {
  return "session="+await new SignJWT({sub,name:"Fixture",email:"fixture@example.invalid"})
    .setProtectedHeader({alg:"HS256"}).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
test("protected native account and report pages agree with the TypeScript route", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-admin-accounts-http-"));
  function file(key){return join(dir,key+".db");}
  const env={ADMIN_ANALYTICS_SQLITE_PATH:file("analytics"),SQLITE_PATH:file("players"),
    PROGRESSION_SQLITE_PATH:file("progression"),BANS_SQLITE_PATH:file("bans"),REPORTS_SQLITE_PATH:file("reports"),
    CLOUDFLARE_ACCOUNT_ID:"",CLOUDFLARE_ANALYTICS_API_TOKEN:"",AUTH_SECRET:secret,ADMIN_GOOGLE_SUB:"fixture-admin",NODE_ENV:"production"};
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
    const client=await startRustBackend({...env, PATH:"", ...extra});clients.push(client);return client;
  }
  function open(key){const db=new DatabaseSync(file(key));databases.push(db);return db;}
  const app=await start();
  const admin=await cookie("fixture-admin");
  const user=await cookie("ordinary-user");
  const req=(server,tail="",token=admin)=>fetch(server.base+route+tail,{
    ...(token?{headers:{cookie:token}}:{}),signal:AbortSignal.timeout(10_000),
  });
  const missing={accounts:[],nextCursor:null,available:false};
  for(const [query,cookie,want] of [["",null,401],["",user,403],["","session=fake",401],
    ["?period=bogus",admin,400],["?domain=bogus",admin,400],["?sort=bogus",admin,400],["?cursor=*fake",admin,400],
    ["?mode=fake",admin,400],["?source=fake",admin,400],["?limit=101",admin,400]]){
    const denied=await req(app,query,cookie);
    assert.equal(denied.status,want,app.logs());
    assert.equal(denied.headers.get("cache-control"),"no-store");
    assert.equal(denied.headers.get("x-robots-tag"),"noindex");
  }
  assert.deepEqual(await(await req(app)).json(),missing);
  assert.equal(existsSync(file("analytics")),false);
  const {createAnalyticsStore}=await import("../lib/admin/analytics-db.ts");
  const {getModerationStore}=await import("../lib/admin/moderation-db.ts");
  const {getCommunityReportsStore}=await import("../lib/community-reports-db.ts");
  const {getSeasonalStore}=await import("../lib/seasonal/storage.ts");
  const {getStore}=await import("../lib/db.ts");
  assert.ok(await getSeasonalStore());
  assert.ok(await getStore());
  const analytics=open("analytics");
  createAnalyticsStore(analytics,{progressionDbPath:file("progression")});
  assert.deepEqual(await(await req(app,"?source=suspicious")).json(),missing);
  assert.equal(existsSync(file("reports")),false);
  const moderation=await getModerationStore();
  const reports=await getCommunityReportsStore();
  assert.ok(reports);
  const progression=open("progression"),players=open("players"),bans=open("bans"),reportFile=open("reports");
  const now=Date.now()-1_000;
  const event=analytics.prepare("INSERT INTO request_events(occurred_at,host,operation,aid,nickname,outcome,status,latency_ms,cache,mode,source,force) VALUES(?,?,?,?,?,'success',200,21,null,?,?,0)");
  for(const [aid,nickname,mode,source,host] of [
    [11,"Ordinary","regular","stored","tarkovstats.online"],[12,"Pending false positive","regular","cache","tarkovstats.ru"],
    [13,"Reviewed","seasonal","upstream","tarkovstats.ru"],[14,"Arena only","arena","stored","tarkovstats.online"],
    [15,null,"pve","cache","tarkovstats.online"],[16,"Silent",null,null,"tarkovstats.ru"],
  ]){
    event.run(now-aid*100,host,"player_search",aid,nickname,null,null);
    if(mode)event.run(now-aid*10,host,"player_profile",aid,null,mode,source);
  }
  const add=progression.prepare("INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at,snapshot_count) VALUES(?,?,?,?,0,0,0,0,0,0,0,0,0,0,0,?)");
  add.run("seasonal","archive-x",22,"ArchiveOnlyNickname",4);
  add.run("seasonal","different-cycle",22,"WrongSeason",1);
  add.run("regular","persistent",13,"Old_13",7);
  players.prepare("INSERT INTO mode_players(mode,aid,nickname,fetched_at,stats_json) VALUES('arena',?, ?,0,'{}')").run(26,"ArenaOnlyNickname");
  const risk=(aid,mode,score,tier)=>moderation.saveRisk({aid,mode,cycleId:mode==="seasonal"?"archive-x":"persistent",
    score,tier,factors:[],scoreVersion:4,evaluatedAt:now,profileUpdatedAt:now,
    sampleN:30,confidence:0.71,availability:"partial",profileParserVersion:2});
  risk(13,"regular",44,"medium");risk(13,"seasonal",80,"severe");risk(14,"arena",100,"severe");risk(22,"pve",51,"high");
  moderation.setReview({aid:13,status:"reviewed",note:"synthetic moderation note",now:now-80});
  moderation.setReview({aid:12,status:"false_positive",note:"hidden unless banned",now:now-18});
  moderation.setReview({aid:14,status:"false_positive",note:"authoritative ban wins",now:now-19});
  bans.prepare("INSERT INTO banned_accounts(aid,first_banned_at,last_confirmed_at,source,profile_updated_at) VALUES(14,?,?,?,?)")
    .run(now-80,now,"admin_manual",now);
  for(const [aid,mode,cycleId,age] of [
    [12,"regular","persistent",100],[13,"seasonal","archive-x",120],[13,"pve","persistent",130],
    [14,"arena","persistent",140],[22,"seasonal","archive-x",240],[22,"regular","persistent",210],
    [26,"arena","persistent",150],
  ])await reports.report({userSub:"synthetic-reporter-"+mode,aid,mode,cycleId,createdAt:now-age});
  const {GET}=await import("../app/api/admin/accounts/route.ts");
  const {NextRequest}=await import("next/server");
  const legacy=await startTsGetAdapter(GET,NextRequest);clients.push(legacy);
  const dataVersions=databases.map(db=>db.prepare("PRAGMA data_version").get().data_version);
  for(const query of [
    "", "?limit=2", "?sort=requests&limit=2", "?sort=snapshots&limit=2","?mode=pve",
    "?source=stored","?domain=tarkovstats.online","?source=suspicious","?source=suspicious&limit=2",
    "?source=suspicious&sort=requests","?source=suspicious&sort=snapshots","?source=suspicious&mode=seasonal",
    "?source=suspicious&search=22","?source=suspicious&search=ArchiveOnlyNickname","?source=suspicious&search=REVIEWED",
    "?source=suspicious&mode=arena&sort=requests",
  ]){
    const [rust,ts]=await Promise.all([req(app,query),req(legacy,query)]);
    assert.equal(rust.status,200,app.logs());
    assert.equal(ts.status,200,await ts.clone().text());
    const actual=await rust.json();
    assert.deepEqual(actual,await ts.json(),query);
    assert.equal(JSON.stringify(actual).includes("synthetic-reporter-"),false);
    if(actual.nextCursor){
      const next=new URLSearchParams(query);
      next.set("cursor",actual.nextCursor);
      const cursorQuery="?"+next.toString();
      assert.deepEqual(await(await req(app,cursorQuery)).json(),await(await req(legacy,cursorQuery)).json());
    }
  }
  const suspicious=(await(await req(app,"?source=suspicious")).json()).accounts;
  assert.equal(suspicious.find(row=>row.aid===22).nickname,"ArchiveOnlyNickname");
  assert.equal(suspicious.find(row=>row.aid===26).nickname,"ArenaOnlyNickname");
  assert.ok(!suspicious.some(row=>row.aid===12));
  assert.equal(suspicious.find(row=>row.aid===14).canRestoreManualBan,true);
  assert.equal(suspicious.find(row=>row.aid===14).risk,null);
  assert.equal(suspicious.find(row=>row.aid===13).risk.score,80);
  assert.equal(suspicious.find(row=>row.aid===13).review.note,"synthetic moderation note");
  assert.deepEqual(databases.map(db=>db.prepare("PRAGMA data_version").get().data_version),dataVersions);
  assert.ok(reportFile.prepare("SELECT COUNT(*) AS n FROM suspect_reports").get().n>0);
});
