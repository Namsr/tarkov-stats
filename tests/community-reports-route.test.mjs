import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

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
const { DELETE, GET, POST } = await import("../app/api/community-reports/route.ts");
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

test("POST rejects non-scalar account IDs before resolving a profile", async () => {
  for (const aid of [[9], { toString: null }, true, null, {}, [9, 10]]) {
    const response = await POST(new NextRequest("http://local/api/community-reports", {
      method: "POST", headers: { "content-type": "application/json", "x-real-ip": "203.0.113.72" },
      body: JSON.stringify({ aid, mode: "regular", cycle: "persistent" }),
    }));
    assert.equal(response.status, 400, JSON.stringify(aid));
    assert.deepEqual(await response.json(), { error: "Invalid report identity" });
  }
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

test("Rust community reports keeps per-account ownership and verifies stored profiles before write", async t => {
  const { existsSync } = await import("node:fs");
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
    try { await runtime?.stop(); } finally {
      try { db?.close(); x.close(); p.close(); } finally { removeClosedFixture(t, directory); }
    }
  }
});

test("native claim/vote preserves signed helper identity and writes only the intended vote", async t => {
  const { DatabaseSync } = await import("node:sqlite");
  const { mkdtempSync, existsSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { SignJWT } = await import("jose");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { signHelperSession, verifyHelperSession } = await import("../lib/seasonal/helper-core.ts");
  const { createSqliteCommunityReportsStore } = await import("../lib/community-reports-db.ts");
  const dir = mkdtempSync(join(tmpdir(), "rust-helper-reviews-"));
  const file = join(dir, "reports.db");
  const missing = join(dir, "missing.db");
  const secret = "local-helper-fixture-key-0123456789-abcdefghijk";
  const signedInKey = new TextEncoder().encode(secret);
  const oldHelper = "10000000-1000-4010-8000-0123456789ab";
  const env = {
    REPORTS_SQLITE_PATH:file, NODE_ENV:"production", COMMUNITY_REVIEW_ENABLED:"true",
    HELPER_COOKIE_SECRET:" " + secret + " ", AUTH_SECRET:secret,
  };
  const db = new DatabaseSync(file);
  const old = createSqliteCommunityReportsStore(db);
  for (const [userSub, aid, mode, cycleId, createdAt] of [
    ["r-a", 7, "seasonal", "s1", 50], ["r-b", 7, "arena", "", 60],
    ["r-c", 123, "regular", "", 180], ["r-d", 150, "pve", "", 180],
    ["r-e", 151, "seasonal", "s1", 30],
  ]) await old.report({ userSub, aid, mode, cycleId, createdAt });
  await old.vote({ helperId:oldHelper, aid:7, verdict:"yes", createdAt:64 });
  const nodeToken = await signHelperSession(oldHelper, env);
  let runtime;
  try {
    runtime = await startRustBackend(env);
    const send = (route, body, token, ip = "198.51.100.18") => fetch(runtime.base + "/api/community/ban-reviews/" + route, {
      method:"POST", headers:{ "content-type":"application/json", "x-real-ip":ip,
        ...(token === undefined ? {} : { cookie:"seasonal_helper=" + token }) }, body:JSON.stringify(body),
    });
    const check = async (r, code) => {
      assert.equal(r.status, code);
      assert.equal(r.headers.get("cache-control"), "no-store");
      return r.json();
    };
    const newSession = await send("claim", { limit:3 });
    const setting = newSession.headers.get("set-cookie");
    assert.match(setting, /; Path=\/; Max-Age=2592000; HttpOnly; SameSite=Lax; Secure$/);
    const newToken = setting.split(";")[0].slice("seasonal_helper=".length);
    const newHelper = await verifyHelperSession(newToken, env);
    assert.match(newHelper, /^[a-f0-9-]{36}$/);
    assert.deepEqual(await check(newSession, 200), { candidates:await old.candidates(newHelper, 3) });
    const reused = await send("claim", { limit:3 }, nodeToken);
    assert.equal(reused.headers.get("set-cookie"), null);
    assert.deepEqual(await check(reused, 200), { candidates:await old.candidates(oldHelper, 3) });
    assert.deepEqual(await check(await send("claim", { limit:4 }, nodeToken), 400), { error:"Invalid body" });
    for (const invalid of ["invalid", "%FF", newToken.slice(0, -8), await new SignJWT({ scope:"seasonal-helper" })
      .setProtectedHeader({ alg:"HS256" }).setSubject(oldHelper).setExpirationTime("1 second ago").sign(signedInKey)]) {
      const bad = await send("claim", { limit:3 }, invalid);
      assert.equal(bad.headers.get("set-cookie"), null);
      assert.deepEqual(await check(bad, 401), { error:"Invalid helper session" });
    }
    const signedInToken = await new SignJWT({ email:"primary@example.com" })
      .setProtectedHeader({ alg:"HS256" }).setSubject(oldHelper).setExpirationTime("1 day").sign(signedInKey);
    assert.deepEqual(await check(await send("vote", { aid:7, verdict:"yes" }, signedInToken), 401),
      { error:"Invalid helper session" });
    const ordinaryUrl = runtime.base + "/api/auth/me";
    const own = await fetch(ordinaryUrl, { headers:{cookie:"session=" + signedInToken} });
    const unrelated = await fetch(ordinaryUrl, { headers:{cookie:"session=" + newToken} });
    assert.equal((await own.json()).user?.email, "primary@example.com");
    assert.equal((await unrelated.json()).user, null);

    assert.deepEqual(await check(await send("vote", { aid:999,verdict:"yes" }, newToken), 404),
      { error:"Candidate not found" });
    assert.deepEqual(await check(await send("vote", { aid:7,verdict:"other" }, newToken), 400),
      { error:"Invalid body" });
    const changed = await check(await send("vote", { aid:"https://tarkov.dev/players/arena/7",verdict:"no" }, newToken), 200);
    assert.deepEqual(changed, { already:false,candidates:await old.candidates(newHelper, 3) });
    const repeated = await check(await send("vote", { aid:7,verdict:"yes" }, newToken), 200);
    assert.deepEqual(repeated, { already:true,candidates:changed.candidates });
    const stored = await old.reviews(7);
    assert.deepEqual([stored[0].reportCount, stored[0].yesCount, stored[0].noCount], [2,1,1]);
    for (let i=0; i<10; i++) {
      assert.equal((await send("claim", { limit:3 }, "broken", "198.51.100.22")).status, 401);
    }
    assert.equal((await send("claim", { limit:3 }, "broken", "198.51.100.22")).status, 429);
    assert.equal((await send("vote", { aid:7,verdict:"no" }, newToken, "198.51.100.22")).status, 200);
    await runtime.stop();

    runtime = await startRustBackend({ ...env, REPORTS_SQLITE_PATH:missing });
    assert.deepEqual(await check(await send("claim", { limit:3 }), 200), { candidates:[] });
    assert.deepEqual(await check(await send("vote", { aid:7,verdict:"yes" }, newToken), 404),
      { error:"Candidate not found" });
    assert.equal(existsSync(missing), false);
    await runtime.stop();
    runtime = await startRustBackend({ ...env, HELPER_COOKIE_SECRET:"short" });
    assert.deepEqual(await check(await send("claim", { limit:3 }, nodeToken), 404), { error:"Feature unavailable" });
  } finally {
    try { await runtime?.stop(); } finally {
      try { db.close(); } finally { removeClosedFixture(t, dir); }
    }
  }
});
