import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";

const state = globalThis.__reportRouteTest = { session: { sub: "alice" }, unavailable: false, failWrite: false };
const moduleUrl = (source) => `data:text/javascript,${encodeURIComponent(source)}`;
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "@/lib/auth/session") return { shortCircuit: true, url: moduleUrl("export async function getSession() { return globalThis.__reportRouteTest.session; }") };
    if (specifier === "@/lib/community-reports-db") return { shortCircuit: true, url: moduleUrl(`
      import { getCommunityReportsStore as open } from "${pathToFileURL(resolve("lib/community-reports-db.ts")).href}";
      export async function getCommunityReportsStore() {
        if (globalThis.__reportRouteTest.unavailable) return null;
        const store = await open();
        if (globalThis.__reportRouteTest.failWrite) store.unreport = async () => { throw new Error("write failed"); };
        return store;
      }
    `) };
    if (specifier.startsWith("@/")) return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    return nextResolve(specifier, context);
  },
});
process.env.REPORTS_SQLITE_PATH = join(mkdtempSync(join(tmpdir(), "report-undo-route-")), "reports.db");
const { getCommunityReportsStore } = await import("../lib/community-reports-db.ts");
const store = await getCommunityReportsStore();
assert.ok(store);
const { DELETE, GET } = await import("../app/api/community-reports/route.ts");
const { NextRequest } = await import("next/server");
let ip = 0;
const remove = (body, address = `198.51.100.${++ip}`) => DELETE(new NextRequest("http://local/api/community-reports", {
  method: "DELETE", headers: { "content-type": "application/json", "x-real-ip": address }, body: JSON.stringify(body),
}));

test("DELETE withdraws only the signed-in user's global mark and GET persists it", async () => {
  await store.report({ userSub: "alice", aid: 7, mode: "seasonal", cycleId: "retired-cycle" });
  await store.report({ userSub: "bob", aid: 7, mode: "regular", cycleId: "persistent" });
  const result = await remove({ aid: 7 });
  assert.equal(result.status, 200);
  assert.equal(result.headers.get("cache-control"), "no-store");
  assert.deepEqual(await result.json(), { count: 1 });
  assert.equal(await store.reportedBy("bob", 7), true);
  const status = await GET(new NextRequest("http://local/api/community-reports?aid=7"));
  assert.deepEqual(await status.json(), { count: 1, reportedByMe: false });
  assert.deepEqual(await (await remove({ aid: 7 })).json(), { count: 1 });
  assert.deepEqual(await store.report({ userSub: "alice", aid: 7, mode: "arena", cycleId: "persistent" }), { already: false, count: 2 });
});

test("DELETE requires authentication", async () => {
  await store.report({ userSub: "alice", aid: 8, mode: "regular", cycleId: "persistent" });
  state.session = null;
  try {
    assert.equal((await remove({ aid: 8 })).status, 401);
    assert.equal(await store.reportedBy("alice", 8), true);
  } finally { state.session = { sub: "alice" }; }
});

test("DELETE rejects invalid identities and supplied user IDs", async () => {
  await store.report({ userSub: "alice", aid: 9, mode: "regular", cycleId: "persistent" });
  for (const body of [null, [], {}, { aid: 0 }, { aid: "7x" }, { aid: [9] }, { aid: {} }, { aid: { toString: null } }, { aid: 9, userSub: "bob" }, { aid: 9, mode: "arena" }]) {
    assert.equal((await remove(body)).status, 400, JSON.stringify(body));
  }
  const malformed = await DELETE(new NextRequest("http://local/api/community-reports", { method: "DELETE", body: "{" }));
  assert.equal(malformed.status, 400);
  assert.equal(await store.reportedBy("alice", 9), true);
});

test("DELETE reports unavailable storage and failed writes without removing the mark", async () => {
  await store.report({ userSub: "alice", aid: 10, mode: "regular", cycleId: "persistent" });
  for (const flag of ["unavailable", "failWrite"]) {
    state[flag] = true;
    try { assert.equal((await remove({ aid: 10 })).status, 503); }
    finally { state[flag] = false; }
  }
  assert.equal(await store.reportedBy("alice", 10), true);
});

test("DELETE shares the report write rate limit", async () => {
  for (let n = 0; n < 30; n++) assert.equal((await remove({ aid: 999 }, "203.0.113.50")).status, 200);
  assert.equal((await remove({ aid: 999 }, "203.0.113.50")).status, 429);
});

test("Rust community reports keeps per-account ownership and verifies stored profiles before write", async () => {
  const { existsSync, rmSync } = await import("node:fs");
  const { DatabaseSync } = await import("node:sqlite");
  const { SignJWT } = await import("jose");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
  const directory=mkdtempSync(join(tmpdir(),"rust-community-reports-"));
  const profiles=join(directory,"profiles.db");
  const progression=join(directory,"progression.db");
  const reports=join(directory,"reports.db");
  const p=new DatabaseSync(profiles);
  const x=new DatabaseSync(progression);
  initializeSeasonalSchema(x);
  p.exec("CREATE TABLE mode_players(mode TEXT,aid INTEGER NOT NULL,stats_json TEXT,achievements TEXT);"+
    "CREATE VIEW pve_players AS SELECT * FROM mode_players WHERE mode='pve';"+
    "CREATE VIEW arena_players AS SELECT * FROM mode_players WHERE mode='arena';");
  const cross=p.prepare("INSERT INTO mode_players VALUES (?,?,?,?)");
  cross.run("pve",951,'{"nickname":"PvE fixture"}',"[]");
  cross.run("arena",952,'{"nickname":"Arena fixture"}',"[]");
  cross.run("pve",954,'{}',"[]");
  const snapshot=x.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,"+
    "captured_at,local_date,stats_json,achievements) VALUES (?,?,?,?,?,?,'2026-01-01',?,?)");
  for (const [mode,cycle,aid,at,stats] of [
    ["regular","persistent",950,100,'{"nickname":"older valid"}'],
    ["regular","persistent",950,200,"[]"],
    ["regular","persistent",955,200,"[]"],
    ["seasonal","current-season",950,200,'{}'],
    ["seasonal","retired-season",953,200,'{}'],
  ]) snapshot.run(mode,cycle,aid,at,at,at,stats,"[]");

  const key="local-community-jwt-secret-0123456789-abcdefghijk";
  const mint=(sub)=>new SignJWT({sub}).setProtectedHeader({alg:"HS256"}).setExpirationTime("10m")
    .sign(new TextEncoder().encode(key));
  const owner=await mint("native-alice");
  const other=await mint("native-bob");
  let runtime,db;
  try {
    runtime=await startRustBackend({NODE_ENV:"production",AUTH_SECRET:key,SQLITE_PATH:profiles,
      PROGRESSION_SQLITE_PATH:progression,REPORTS_SQLITE_PATH:reports,
      TRUSTED_IP_HEADER:"x-real-ip",SEASONAL_ENABLED:"true",SEASONAL_COLLECTION_SOURCE:"operator",
      SEASONAL_CYCLE_ID:"current-season",SEASONAL_STARTS_AT:"2020-01-01",SEASONAL_ENDS_AT:"",
      SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
      SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json"});
    const endpoint=runtime.base+"/api/community-reports";
    let nextIp=0;
    const ask=(method,signed,payload,query="",ip)=>fetch(endpoint+query,{method,redirect:"manual",
      headers:{ "x-real-ip":ip??"203.0.113."+(++nextIp),...(signed?{cookie:"session="+signed}:{}),
        ...(payload?{"content-type":"application/json"}:{}) },
      body:payload?JSON.stringify(payload):undefined});
    const result=async(response)=>[response.status,await response.json()];
    assert.deepEqual(await result(await ask("GET",null,null,"?aid=950")),[503,{error:"Storage unavailable"}]);
    assert.equal(existsSync(reports),false);
    assert.deepEqual(await result(await ask("POST",null,{ aid:950, mode:"regular", cycle:null })),
      [401,{error:"Unauthorized"}]);

    for(const input of [
      {aid:953,mode:"seasonal",cycle:"retired-season"},{aid:953,mode:"seasonal",cycle:"current-season"},
      {aid:954,mode:"pve",cycle:null},{aid:955,mode:"regular",cycle:null},{aid:952,mode:"pve",cycle:null},
    ]) assert.deepEqual(await result(await ask("POST",owner,input)),[404,{error:"Profile not found"}]);
    assert.equal(existsSync(reports),false,"a failed profile existence check must not write");
    const regular={ aid:950, mode:"regular", cycle:null };
    assert.deepEqual(await result(await ask("POST",owner,{...regular,userSub:"native-bob"})),
      [400,{error:"Invalid report identity"}]);
    assert.deepEqual(await result(await ask("POST",owner,regular)),[200,{already:false,count:1}]);
    assert.deepEqual(await result(await ask("POST",owner,{aid:950,mode:"seasonal",cycle:"current-season"})),
      [200,{already:true,count:1}]);
    assert.deepEqual(await result(await ask("POST",other,{aid:950,mode:"seasonal",cycle:"current-season"})),
      [200,{already:false,count:2}]);
    for(const [aid,mode] of [[951,"pve"],[952,"arena"]]){
      assert.deepEqual(await result(await ask("POST",owner,{aid,mode,cycle:"persistent"})),[200,{already:false,count:1}]);
    }
    const anon=await ask("GET",null,null,"?aid=950");
    assert.equal(anon.headers.get("cache-control"),"no-store");
    assert.deepEqual(await result(anon),[200,{count:2,reportedByMe:false}]);
    assert.deepEqual(await result(await ask("GET",owner,null,"?aid=950")),[200,{count:2,reportedByMe:true}]);
    assert.deepEqual(await result(await ask("DELETE",owner,{aid:950})),[200,{count:1}]);
    assert.deepEqual(await result(await ask("GET",other,null,"?aid=950")),[200,{count:1,reportedByMe:true}]);
    db=new DatabaseSync(reports);
    const found=db.prepare("SELECT user_sub,mode,cycle_id FROM suspect_reports WHERE aid=950").get();
    assert.deepEqual({...found},{user_sub:"native-bob",mode:"seasonal",cycle_id:"current-season"});
    for(let i=0;i<30;i++)assert.equal((await ask("DELETE",owner,{aid:999},"","203.0.113.200")).status,200);
    assert.equal((await ask("POST",owner,regular,"","203.0.113.200")).status,429);
    assert.equal((await ask("GET",owner,null,"?aid=950","203.0.113.200")).status,200);
  } finally {
    await runtime?.stop();
    db?.close(); x.close(); p.close();
    rmSync(directory,{recursive:true,force:true});
  }
});
