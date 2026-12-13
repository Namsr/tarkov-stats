import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";

const shim = (name) => ({ shortCircuit: true, url: pathToFileURL(resolve(`tests/fixtures/${name}`)).href });

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "@/lib/operator-auth") return shim("operator-auth-shim.mjs");
    if (specifier === "next/cache") return shim("next-cache-shim.mjs");
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const { POST: postProfileSync } = await import("../app/api/operator/seasonal/profile-sync/route.ts");
const { POST: postRefresh } = await import("../app/api/operator/seasonal/refresh/route.ts");
const { POST: postRun } = await import("../app/api/operator/seasonal/run/route.ts");

const BASE_ENV = {
  SEASONAL_CYCLE_ID: "test-cycle",
  SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
  SEASONAL_UPSTREAM_CONTRACT: "game_mode",
  SEASONAL_ENABLED: "true",
  SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/{mode}/{aid}.json",
};

// The gates read `process.env` per call, so each route gets the source it needs:
// profile-sync only serves the JSON feed, and run refuses to serve it.
const ROUTES = [
  ["profile-sync", postProfileSync, {
    SEASONAL_COLLECTION_SOURCE: "json_feed",
    SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "true",
    SEASONAL_PROFILE_UPDATED_URL: "https://players.tarkov.dev/updated.json",
    SEASONAL_PROFILE_INDEX_URL: "https://players.tarkov.dev/index.json",
  }],
  ["refresh", postRefresh, { SEASONAL_COLLECTION_SOURCE: "operator" }],
  ["run", postRun, { SEASONAL_COLLECTION_SOURCE: "operator" }],
];

// `Request.json()` resolves for a bare `null` body, so these used to reach the
// field reads as `null` and threw a TypeError outside the 400 handler.
const NON_OBJECT_BODIES = ["null", "42", '"seasonal"', "true"];

for (const [name, post, env] of ROUTES) {
  for (const body of NON_OBJECT_BODIES) {
    test(`the operator seasonal ${name} route rejects a ${body} body with 400`, async () => {
      Object.assign(process.env, BASE_ENV, env);
      const response = await post(new Request("http://localhost/api/operator/seasonal/x", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body,
      }));
      assert.equal(response.status, 400);
      assert.deepEqual(await response.json(), { error: "Invalid JSON" });
    });
  }
}

test("native Seasonal operator performs a version-checked capture without Node", async (t) => {
  if(!process.env.RUST_BACKEND_BIN || process.env.PVE_SYNC_HTTP_FIXTURE!=="1") return t.skip("debug backend and loopback fixture flag required");
  const {mkdtemp,readFile,rm}=await import("node:fs/promises");
  const {tmpdir}=await import("node:os");
  const {join}=await import("node:path");
  const {DatabaseSync}=await import("node:sqlite");
  const {createServer}=await import("node:http");
  const {createSqliteSeasonalStore,upsertSqliteSeasonCycle}=await import("../lib/seasonal/storage.ts");
  const {startRustBackend}=await import("./fixtures/rust-seasonal-http.mjs");
  const dir=await mkdtemp(join(tmpdir(),"native-seasonal-operator-"));
  const path=join(dir,"progression.db"), publicPath=join(dir,"players.db"), avgPath=join(dir,"average.db");
  const db=new DatabaseSync(path), players=new DatabaseSync(publicPath), avg=new DatabaseSync(avgPath);
  const fixture=JSON.parse(await readFile(new URL("fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const now=Date.now();
  const cycle={mode:"seasonal",cycleId:"native-operator-test",startsAt:fixture.updated-100*86_400_000,
      endsAt:now+86400_000,upstreamContract:"direct_profile",enabled:false};
  const calls=[];
  let state="good";
  const upstream=createServer((req,res)=>{
    const url=new URL(req.url,"http://127.0.0.1");
    calls.push({path:url.pathname,cache:req.headers["cache-control"],auth:req.headers.authorization??null,version:url.searchParams.getAll("v")});
    if(state==="redirect"){res.writeHead(302,{location:"/unexpected"}).end();return;}
    if(state==="missing"){res.writeHead(404).end();return;}
    if(state==="broken"){res.end("{");return;}
    if(state==="wrong-account"){res.end(JSON.stringify({...fixture,aid:999999}));return;}
    res.end(JSON.stringify(fixture));
  });
  try{
    createSqliteSeasonalStore(db);
    upsertSqliteSeasonCycle(db,cycle);
    players.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY)");
    players.prepare("INSERT INTO players VALUES(?,775)").run(fixture.aid);
    avg.exec("CREATE TABLE average_publication_state(scope TEXT PRIMARY KEY,dirty_at INTEGER)");
    await new Promise(resolve=>upstream.listen(0,"127.0.0.1",resolve));
    const token="local test token only for fixture auth 028457";
    const env={PATH:"",NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+upstream.address().port,
      PROFILE_REFRESH_SECRET:token,PROGRESSION_SQLITE_PATH:path,SQLITE_PATH:publicPath,
      AVERAGE_PUBLICATIONS_ENABLED:"true",AVERAGE_PUBLICATION_SQLITE_PATH:avgPath,SEASONAL_ENABLED:"false",
      SEASONAL_CYCLE_ID:cycle.cycleId,SEASONAL_STARTS_AT:String(cycle.startsAt),SEASONAL_ENDS_AT:String(cycle.endsAt),
      SEASONAL_UPSTREAM_CONTRACT:"game_mode",SEASONAL_COLLECTION_SOURCE:"json_feed",SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"true",
      SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/{mode}/{aid}.json",
      SEASONAL_PROFILE_UPDATED_URL:"https://players.tarkov.dev/{mode}/updated.json",SEASONAL_PROFILE_INDEX_URL:"https://players.tarkov.dev/{mode}/index.json"};
    const backend=await startRustBackend(env);
    const disabled=await startRustBackend({...env,SEASONAL_UPSTREAM_FIXTURE_CONFIRMED:"false"});
    try{
      const route="/api/operator/seasonal/profile-sync";
      const request={aid:fixture.aid,cycleId:cycle.cycleId,expectedUpdatedAt:fixture.updated};
      const send=async(body,secret=token,server=backend)=>{
        const res=await fetch(server.base+route,{
          method:"POST",headers:{Authorization:"Bearer "+secret,"Content-Type":"application/json"},
          body:typeof body==="string"?body:JSON.stringify(body),signal:AbortSignal.timeout(5000),
        });
        assert.equal(res.headers.get("cache-control"),"no-store");
        assert.equal(res.headers.get("referrer-policy"),"no-referrer");
        return [res.status,await res.json()];
      };
      assert.deepEqual(await send(request,"invalid"),[401,{error:"Unauthorized"}]);
      assert.deepEqual(await send(request,token,disabled),[404,{error:"Seasonal JSON feed unavailable"}]);
      assert.deepEqual(await send("null"),[400,{error:"Invalid JSON"}]);
      assert.deepEqual(await send("[]"),[400,{error:"Invalid Seasonal capture"}]);
      assert.deepEqual(await send({...request,cycleId:"other"}),[400,{error:"Invalid Seasonal capture"}]);
      assert.deepEqual(calls,[]);
      state="missing";
      assert.deepEqual(await send(request),[404,{error:"Seasonal profile not found"}]);
      state="redirect";
      assert.deepEqual(await send(request),[502,{error:"Failed to fetch Seasonal profile"}]);
      assert.ok(!calls.some(c=>c.path==="/unexpected"));
      state="broken";
      assert.deepEqual(await send(request),[502,{error:"Invalid Seasonal profile payload"}]);
      state="wrong-account";
      assert.deepEqual(await send(request),[502,{error:"Seasonal profile account mismatch"}]);
      state="good";
      assert.deepEqual(await send({...request,expectedUpdatedAt:fixture.updated+1}),[409,{error:"Seasonal profile is older than requested version"}]);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n,0);
      db.exec("CREATE TRIGGER simulated_operator_rollback BEFORE INSERT ON scan_candidates BEGIN SELECT RAISE(ABORT,'abort captures'); END");
      assert.deepEqual(await send(request),[503,{error:"Seasonal profile storage unavailable"}]);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n,0);
      assert.equal(avg.prepare("SELECT COUNT(*) AS n FROM average_publication_state").get().n,0);
      db.exec("DROP TRIGGER simulated_operator_rollback");
      assert.deepEqual(await send(request),[200,{state:"updated",profileUpdatedAt:fixture.updated,capture:{inserted:true,status:"baseline"}}]);
      const dirty=avg.prepare("SELECT dirty_at FROM average_publication_state WHERE scope=?").get("seasonal:"+cycle.cycleId).dirty_at;
      assert.ok(dirty>=now);
      assert.equal(db.prepare("SELECT lifetime_pvp_hours FROM scan_candidates WHERE aid=?").get(fixture.aid).lifetime_pvp_hours,775);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM scan_members WHERE aid=? AND active=1").get(fixture.aid).n,1);
      assert.deepEqual(await send(request),[200,{state:"duplicate",profileUpdatedAt:fixture.updated,capture:{inserted:false,status:"duplicate"}}]);
      assert.equal(avg.prepare("SELECT dirty_at FROM average_publication_state WHERE scope=?").get("seasonal:"+cycle.cycleId).dirty_at,dirty);
      assert.equal(db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots").get().n,1);
      assert.ok(calls.every(c=>c.path==="/pvp-season/"+fixture.aid+".json"&&c.auth===null&&c.cache.includes("no-store")&&c.version.length===1));
      assert.equal(new Set(calls.map(c=>c.version[0])).size,calls.length);
    } finally {await disabled.stop();await backend.stop();}
  } finally {
    upstream.closeAllConnections();upstream.close();db.close();players.close();avg.close();
    await rm(dir,{recursive:true,force:true});
  }
});
