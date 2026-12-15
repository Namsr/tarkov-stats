import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createSqliteHelperStore } from "../lib/seasonal/helper-storage.ts";
import { HELPER_COOKIE, signHelperSession, verifyHelperSession } from "../lib/seasonal/helper-core.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "strictly fixture seasonal helper secret";
const valid = { HELPER_COOKIE_SECRET: secret };
const headersFor = (raw) => ({ cookie: HELPER_COOKIE + "=" + raw });
const owner = "f5d1d87d-2ab7-4aad-9136-4d5d578750d4";
const nextOwner = "50652418-e2f9-49f0-84ec-d83cb0687d41";

async function fixture(t, extra = {}) {
  const dir = mkdtempSync(join(tmpdir(), "native-seasonal-helper-"));
  const path = join(dir, "progress.db");
  let server, db;
  t.after(async () => {
    try { await server?.stop(); } finally {
      try { db?.close(); } finally { removeClosedFixture(t, dir); }
    }
  });
  server = await startRustBackend({
    PATH: "", RUST_COHORT_BIN: join(dir, "no-cohort-worker"),
    PROGRESSION_SQLITE_PATH: path, REPORTS_SQLITE_PATH: join(dir, "reports.db"),
    SEASONAL_CYCLE_ID: "fixture", SEASONAL_STARTS_AT: "2026-07-01",
    SEASONAL_ENABLED: "true", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
    SEASONAL_COLLECTION_SOURCE: "operator", COMMUNITY_HELPER_ENABLED: "true",
    COMMUNITY_REVIEW_ENABLED: "true", NODE_ENV: "production",
    TRUSTED_IP_HEADER: "x-fixture-ip", ...valid, ...extra,
  });
  const call = (suffix, init = {}) => fetch(server.base + "/api/seasonal/helper/" + suffix, {
    signal: AbortSignal.timeout(3000), ...init,
  });
  return { call, server, path, openDb: () => (db ??= new DatabaseSync(path)) };
}

test("native Seasonal helper shares its cookie and stores the same three-minute polling session", async (t) => {
  const { call, server, openDb } = await fixture(t);
  const issued = await call("session", { method: "POST" });
  assert.equal(issued.status, 200);
  assert.equal(issued.headers.get("cache-control"), "no-store");
  const setCookie = issued.headers.get("set-cookie");
  assert.match(setCookie, /^seasonal_helper=[^;]+; Path=\/; Max-Age=2592000; HttpOnly; SameSite=Lax; Secure$/);
  const token = setCookie.split(";")[0].slice(HELPER_COOKIE.length + 1);
  const sub = await verifyHelperSession(token, valid);
  assert.match(sub, /^[0-9a-f-]{36}$/);
  const body = await issued.json();
  const db = openDb();
  const row = db.prepare("SELECT created_at, last_seen_at, polling_until FROM helper_sessions WHERE helper_id=?").get(sub);
  assert.equal(row.created_at, row.last_seen_at);
  assert.equal(row.created_at + 180_000, row.polling_until);
  assert.equal(body.pollingUntil, row.polling_until);
  const reply = await call("status", { headers: headersFor(token) });
  assert.equal(reply.status, 200);
  assert.deepEqual(await reply.json(), { polling: true, pollingUntil: row.polling_until, tasks: [] });
  const community = await fetch(server.base + "/api/community/ban-reviews/claim", {
    method: "POST", headers: { ...headersFor(token), "content-type": "application/json" },
    body: JSON.stringify({ limit: 1 }),
  });
  assert.equal(community.status, 200);
  assert.deepEqual(await community.json(), { candidates: [] });
  assert.equal(community.headers.get("set-cookie"), null);
});

test("status accepts a legacy token and returns only unexpired leases of its owner and active cycle", async (t) => {
  const { call, openDb } = await fixture(t);
  const db = openDb();
  const current = Date.now();
  const legacy = createSqliteHelperStore(db);
  const expires = legacy.touchSession(owner, current - 190_000);
  legacy.touchSession(nextOwner, current);
  const put = db.prepare(`INSERT INTO scan_tasks
    (mode,cycle_id,aid,kind,priority,state,previous_profile_updated_at,lease_owner,leased_until,attempts,available_at,created_at,updated_at)
    VALUES (?,?,?,'profile',2,?,NULL,?,?,1,?,?,?)`);
  put.run("seasonal", "fixture", 400, "leased", owner, current + 60_000, current, current, current);
  put.run("seasonal", "fixture", 401, "leased", nextOwner, current + 60_000, current, current, current);
  put.run("seasonal", "old-cycle", 402, "leased", owner, current + 60_000, current, current, current);
  put.run("pvp", "fixture", 403, "leased", owner, current + 60_000, current, current, current);
  put.run("seasonal", "fixture", 404, "leased", owner, current - 1, current, current, current);
  put.run("seasonal", "fixture", 405, "completed", owner, current + 60_000, current, current, current);

  const tsToken = await signHelperSession(owner, valid);
  const answer = await call("status", { headers: headersFor(tsToken) });
  assert.equal(answer.status, 200);
  assert.equal(answer.headers.get("cache-control"), "no-store");
  assert.deepEqual(await answer.json(), {
    polling: false, pollingUntil: expires, tasks: legacy.listLeases(owner, "fixture", current),
  });
  assert.deepEqual(db.prepare("SELECT last_seen_at FROM helper_sessions WHERE helper_id=?").get(owner).last_seen_at,
    current - 190_000);
  const missing = await signHelperSession("1a024697-bef2-422f-aa66-871e5870878d", valid);
  assert.equal((await call("status", { headers: headersFor(missing) })).status, 404);
  const payload = { scope: "wrong-purpose", sub: owner, exp: Math.floor(Date.now()/1000)+60 };
  const encoder = new TextEncoder();
  const invalidScope = await new SignJWT(payload).setProtectedHeader({ alg: "HS256" }).sign(encoder.encode(secret));
  const expired = await new SignJWT({ ...payload, scope: "seasonal-helper", exp: 1 })
    .setProtectedHeader({ alg: "HS256" }).sign(encoder.encode(secret));
  const future = await new SignJWT({ ...payload, scope: "seasonal-helper", nbf: payload.exp - 1 })
    .setProtectedHeader({ alg: "HS256" }).sign(encoder.encode(secret));
  const [head, claims, tag] = tsToken.split(".");
  const tampered = [head, claims, (tag[0] === "A" ? "B" : "A") + tag.slice(1)].join(".");
  for (const raw of [invalidScope, expired, future, tampered, "", "x".repeat(5000)]) {
    const invalid = await call("status", { headers: raw ? headersFor(raw) : {} });
    assert.equal(invalid.status, 401);
    assert.equal(invalid.headers.get("cache-control"), "no-store");
    assert.equal(invalid.headers.get("set-cookie"), null);
  }
});

test("disabled helpers do not open the DB; rate limits use only the configured address and do not cross methods", async (t) => {
  for (const extra of [{ SEASONAL_COLLECTION_SOURCE: "json_feed" }, { HELPER_COOKIE_SECRET: "too short" },
    { SEASONAL_PROFILE_URL_TEMPLATE: "http://wrong.invalid/{aid}" }, { COMMUNITY_HELPER_ENABLED: "false" }]) {
    const disabled = await fixture(t, extra);
    assert.equal((await disabled.call("session", { method: "POST" })).status, 404);
    assert.equal((await disabled.call("status")).status, 404);
    assert.equal(existsSync(disabled.path), false);
    await disabled.server.stop();
  }
  const active = await fixture(t);
  const absent = await active.call("status", { headers: headersFor(await signHelperSession(owner, valid)) });
  assert.equal(absent.status, 404);
  assert.equal(existsSync(active.path), false);
  for (let attempt = 0; attempt < 6; attempt += 1) {
    const reply = await active.call("session", { method: "POST",
      headers: { "x-fixture-ip": "198.51.100.1", "x-forwarded-for": `198.51.100.${attempt + 2}` },
    });
    assert.equal(reply.status, attempt < 5 ? 200 : 429);
  }
  assert.equal((await active.call("session", {
    method: "POST", headers: { "x-fixture-ip": "198.51.100.2" },
  })).status, 200);
  const badStatus = await active.call("status", { headers: { "x-fixture-ip": "198.51.100.1" } });
  assert.equal(badStatus.status, 401);
  const options = await active.call("session", { method: "OPTIONS" });
  assert.equal(options.status, 204);
  assert.equal(options.headers.get("allow"), "OPTIONS, POST");
});


test("native skip settles exactly one live owned Seasonal task and never writes on rejection", async (t) => {
  const { call, openDb } = await fixture(t);
  const db = openDb();
  createSqliteHelperStore(db);
  const now = Date.now();
  const put = db.prepare(`INSERT INTO scan_tasks
    (mode,cycle_id,aid,kind,priority,state,lease_owner,leased_until,attempts,available_at,created_at,updated_at)
    VALUES (?,?,?,?,2,'leased',?,?,1,?,?,?)`);
  function task(aid, {mode = "seasonal", cycle = "fixture", kind = "profile", sub = owner, until = now + 60_000} = {}) {
    return Number(put.run(mode,cycle,aid,kind,sub,until,now,now,now).lastInsertRowid);
  }
  const good = task(700);
  const linked = task(701, { kind: "linked_pvp" });
  const other = task(702, { sub: nextOwner });
  const oldCycle = task(703, { cycle: "old-cycle" });
  const oldLease = task(704, { until: now - 1 });
  const ban = task(705, { kind: "ban_check" });
  const foreign = task(706, { mode: "arena" });
  const token = await signHelperSession(owner, valid);
  const request = (body, raw = token, type = "application/json") => call("skip", {
    method: "POST", headers: { ...headersFor(raw), "content-type": type }, body,
  });
  const skip = (taskId) => request(JSON.stringify({ taskId }));
  const row = db.prepare("SELECT state,lease_owner,leased_until,attempts,updated_at FROM scan_tasks WHERE id=?");
  assert.equal((await request(JSON.stringify({ taskId: good }), "wrong")).status, 401);
  for (const body of ["null", "[]", "{", "{}", '{"taskId":"1"}', '{"taskId":9007199254740992}',
    '{"taskId":1.1}', '{"taskId":0}', '{"taskId":1,"aid":5}', " ".repeat(5000)]) {
    const reply = await request(body);
    assert.equal(reply.status, 400, body.slice(0, 50));
    assert.equal(reply.headers.get("cache-control"), "no-store");
  }
  assert.equal((await request(JSON.stringify({ taskId: good }), token, "text/plain")).status, 400);
  for (const id of [other, oldCycle, oldLease, ban, foreign]) {
    const before = row.get(id);
    const reply = await skip(id);
    assert.equal(reply.status, 409);
    assert.deepEqual(await reply.json(), { error: "Invalid lease" });
    assert.deepEqual(row.get(id), before);
  }
  const simultaneous = await Promise.all([skip(good), skip(good)]);
  assert.deepEqual(simultaneous.map((reply) => reply.status).sort(), [200, 409]);
  assert.deepEqual(await simultaneous.find((reply) => reply.status === 200).json(), { skipped: true });
  const result = row.get(good);
  assert.equal(result.state, "skipped");
  assert.equal(result.lease_owner, null);
  assert.equal(result.leased_until, null);
  assert.equal(result.attempts, 1);
  assert.ok(result.updated_at >= now);
  const linkedReply = await request(`{"taskId":${linked}.0}`);
  assert.equal(linkedReply.status, 200);
  assert.equal(row.get(linked).state, "skipped");
  assert.equal((await skip(linked)).status, 429, "20 calls use the independent skip bucket");
});

test("skip rechecks the lease expiry after SQLite acquires its write lock", async (t) => {
  const { call, openDb } = await fixture(t);
  const db = openDb();
  createSqliteHelperStore(db);
  const token = await signHelperSession(owner, valid);
  const expires = Date.now() + 100;
  db.prepare(`INSERT INTO scan_tasks
    (mode,cycle_id,aid,kind,priority,state,lease_owner,leased_until,attempts,available_at,created_at,updated_at)
    VALUES ('seasonal','fixture',987,'profile',2,'leased',?,?,1,1,1,1)`).run(owner, expires);
  db.exec("BEGIN IMMEDIATE");
  const pending = call("skip", {
    method: "POST", headers: { ...headersFor(token), "content-type": "application/json" },
    body: '{"taskId":1}',
  });
  await new Promise((resolve) => setTimeout(resolve, 140));
  db.exec("COMMIT");
  assert.ok(Date.now() > expires);
  assert.equal((await pending).status, 409);
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE id=1").get().state, "leased");
});

test("Seasonal helper claim matches the existing scheduler and never overbooks concurrent helper requests", async (t) => {
  const { call, openDb } = await fixture(t);
  const db = openDb();
  const mirror = new DatabaseSync(":memory:");
  t.after(() => mirror.close());
  const { createSqliteSeasonalStore } = await import("../lib/seasonal/storage.ts");
  const current = Date.now();
  function seed(target) {
    const helper = createSqliteHelperStore(target);
    helper.touchSession(owner, current - 200_000);
    target.prepare("INSERT INTO season_cycles VALUES('seasonal','fixture',?,NULL,1,'direct_profile')").run(current - 86400000);
    target.prepare("INSERT INTO scan_discovery_state VALUES('seasonal','fixture',-1,0,1,?)").run(current);
    const put = target.prepare("INSERT INTO scan_tasks (mode,cycle_id,aid,kind,priority,state,previous_profile_updated_at,"+
      "lease_owner,leased_until,attempts,available_at,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)");
    const add = (aid, kind, priority, input = {}) => put.run(input.mode ?? "seasonal", input.cycle ?? "fixture", aid,
      kind, priority, input.state ?? "queued", input.previous ?? null, input.sub ?? null, input.until ?? null,
      input.attempts ?? 0, input.available ?? current-100, current-500, current-500);
    add(600,"profile",4,{state:"leased",sub:owner,until:current+180000,attempts:1});
    add(601,"ban_check",1);
    add(602,"profile",1,{cycle:"retired"});
    add(603,"profile",1,{mode:"arena"});
    add(604,"linked_pvp",2);
    add(605,"profile",2,{state:"leased",sub:nextOwner,until:current-1,attempts:1,available:current-200,previous:44});
    add(606,"profile",2,{state:"leased",sub:nextOwner,until:current+200000,attempts:1});
    add(607,"profile",1,{available:current+60000});
    add(608,"profile",3);
    add(609,"profile",3);
    add(610,"profile",3);
    return helper;
  }
  seed(db);
  const old = seed(mirror);
  const scheduler = createSqliteSeasonalStore(mirror);
  const token = await signHelperSession(owner, valid);
  const other = await signHelperSession(nextOwner, valid);
  const claim = (query = "", raw = token, ip = "192.0.2.3") => call("claim"+query, {
    method:"POST", headers:{...headersFor(raw),"x-fixture-ip":ip},
  });
  const before = db.prepare("SELECT last_seen_at FROM helper_sessions WHERE helper_id=?").get(owner).last_seen_at;
  assert.equal((await claim("", "bad")).status,401);
  for (const invalid of ["","0","4","1.5","false","Infinity"]) {
    assert.equal((await claim("?limit="+invalid)).status,400);
  }
  assert.equal(db.prepare("SELECT last_seen_at FROM helper_sessions WHERE helper_id=?").get(owner).last_seen_at,before);
  const first = await claim("?limit=0x2&limit=3");
  assert.equal(first.status,200,await first.clone().text());
  assert.equal(first.headers.get("cache-control"),"no-store");
  const bundle = await first.json();
  const now = bundle.pollingUntil - 180000;
  const previous = old.listLeases(owner,"fixture",now);
  const claimed = await scheduler.claimTasks({mode:"seasonal",cycleId:"fixture",actor:"helper",owner,limit:1,now});
  assert.deepEqual(bundle.tasks,[...previous,...claimed]);
  assert.deepEqual(bundle.tasks.map((task)=>task.aid),[600,605]);
  assert.equal(bundle.tasks[1].attempts,2);
  assert.equal(bundle.tasks[1].leasedUntil,now+300000);
  assert.equal(db.prepare("SELECT created_at FROM helper_sessions WHERE helper_id=?").get(owner).created_at, current-200000);
  const simultaneous = await Promise.all(Array.from({length:5},()=>claim("?limit=3",token,"192.0.2.4")));
  for (const response of simultaneous) {
    assert.equal(response.status,200,await response.clone().text());
    assert.deepEqual((await response.json()).tasks.map((task)=>task.aid).sort((a,b)=>a-b),[600,604,605]);
  }
  const neighbor = await claim("?limit=3",other,"192.0.2.5");
  assert.equal(neighbor.status,200,await neighbor.clone().text());
  assert.deepEqual((await neighbor.json()).tasks.map((task)=>task.aid),[606,608,609]);
  const handful = db.prepare("SELECT COUNT(*) AS n FROM scan_tasks WHERE state='leased' AND lease_owner=?").get(owner);
  assert.equal(handful.n,3);
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE aid=601").get().state,"queued");
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE aid=602").get().state,"queued");
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE aid=607").get().state,"queued");
  for (let i=0;i<6;i++) await claim("?limit=1",token,"192.0.2.4");
  assert.equal((await claim("?limit=1",token,"192.0.2.4")).status,429);
  assert.equal((await call("status",{headers:{...headersFor(token),"x-fixture-ip":"192.0.2.4"}})).status,200);
});

test("native helper claim discovers through the Rust scanner and rolls back an interrupted assignment", async (t) => {
  const dir = mkdtempSync(join(tmpdir(),"native-helper-index-"));
  const pathPlayers=join(dir,"players.db");
  let source, app;
  t.after(async () => {
    try { await app?.server.stop(); } finally {
      try { source?.close(); } finally { removeClosedFixture(t, dir); }
    }
  });
  source = new DatabaseSync(pathPlayers);
  source.exec("CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT); CREATE TABLE players(aid INTEGER PRIMARY KEY,hours REAL);"+
    "CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); INSERT INTO player_index VALUES(20,'observed'),(21,'unseen'),(22,'excluded'); "+
    "INSERT INTO players VALUES(20,480.0),(22,540.0); INSERT INTO excluded_players VALUES(22)");
  app = await fixture(t, { SQLITE_PATH: pathPlayers });
  const { call, openDb } = app;
  const db = openDb();
  const helper=createSqliteHelperStore(db);
  const now=Date.now();
  const deadline=helper.touchSession(owner,now-300000);
  db.prepare("INSERT INTO season_cycles VALUES('seasonal','fixture',?,NULL,1,'direct_profile')").run(now-86400000);
  db.exec("CREATE TRIGGER blocked_lease BEFORE UPDATE OF state ON scan_tasks WHEN new.state='leased' AND new.aid=21 "+
    "BEGIN SELECT RAISE(ABORT,'fixture interrupted assignment'); END");
  const raw=await signHelperSession(owner,valid);
  const claim=()=>call("claim",{method:"POST",headers:headersFor(raw)});
  assert.equal((await claim()).status,503);
  assert.equal(helper.getSession(owner).polling_until,deadline);
  assert.deepEqual(db.prepare("SELECT aid,kind,state,attempts FROM scan_tasks ORDER BY aid").all().map(row=>({...row})),[
    {aid:20,kind:"profile",state:"queued",attempts:0},{aid:21,kind:"linked_pvp",state:"queued",attempts:0},
  ]);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM scan_daily_requeues").get().n,1);
  db.exec("DROP TRIGGER blocked_lease");
  const loaded=await claim();
  assert.equal(loaded.status,200,await loaded.clone().text());
  const bundle=await loaded.json();
  assert.deepEqual(bundle.tasks.map(task=>task.aid).sort(),[20,21]);
  assert.ok(bundle.pollingUntil > deadline);
  assert.ok(bundle.tasks.every(task=>task.attempts===1));
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM scan_daily_requeues").get().n,1);
});

test("Seasonal helper verify uses the stored lease's two native providers and fences the atomic writes", async(t)=>{
  if (process.env.PVE_SYNC_HTTP_FIXTURE !== "1") return t.skip("debug native backend and controlled HTTP fixture required");
  const { readFile } = await import("node:fs/promises");
  const { createServer } = await import("node:http");
  const { upsertSqliteSeasonCycle } = await import("../lib/seasonal/storage.ts");
  const season = JSON.parse(await readFile(new URL("fixtures/seasonal-direct-profile.json",import.meta.url),"utf8"));
  const at=Date.now(), begins=season.updated-86400000, ends=at+86400000, aid=season.aid;
  const dir=mkdtempSync(join(tmpdir(),"native-helper-verify-players-"));
  const playersPath=join(dir,"players.db");
  let players, upstream, live;
  t.after(async () => {
    try { await live?.server.stop(); } finally {
      try {
        if (upstream?.listening) {
          const closed = new Promise((resolve, reject) => {
            upstream.close((error) => error ? reject(error) : resolve());
          });
          upstream.closeAllConnections();
          await closed;
        }
      } finally {
        try { players?.close(); } finally { removeClosedFixture(t, dir); }
      }
    }
  });
  players = new DatabaseSync(playersPath);
  const oldSchema=(await readFile(new URL("../lib/db.ts",import.meta.url),"utf8"))
    .match(/CREATE TABLE IF NOT EXISTS players [(][\s\S]*?\n[)];/)?.[0];
  assert.ok(oldSchema);
  players.exec(oldSchema+" CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);"+
    "CREATE TABLE regular_risk_achievement_owners(aid INTEGER,ach_id TEXT,hours REAL,PRIMARY KEY(aid,ach_id));");
  const regular={aid,updated:at-2000,info:{nickname:"linked profile",side:"Usec",experience:30400},
    pmcStats:{eft:{totalInGameTime:432000,overAllCounters:{Items:[{Key:["Sessions","Pmc"],Value:10}]}}},
    skills:{Common:[]},achievements:{joined:at-10}};
  const calls=[];
  let scenario="good";
  let db;
  upstream = createServer((req,res)=>{
    const target=new URL(req.url,"http://127.0.0.1");
    calls.push({path:target.pathname,version:target.searchParams.getAll("v"),
      authorization:req.headers.authorization,cookie:req.headers.cookie});
    if (target.pathname==="/regular/items") {
      res.end(JSON.stringify({data:{playerLevels:[{level:1,exp:0},{level:2,exp:2000}]}}));return;
    }
    if(scenario==="missing") {res.writeHead(404).end();return;}
    if(scenario==="redirect") {res.writeHead(302,{Location:"/unapproved"}).end();return;}
    if(scenario==="broken") {res.end("{");return;}
    const source=target.pathname.startsWith("/pvp-season/")?season:regular;
    if(scenario==="wrong") {res.end(JSON.stringify({...source,aid:source.aid+1}));return;}
    if(scenario==="replacement") {
      // Same account, owner and live deadline. Only the attempt changed.
      db.exec("UPDATE scan_tasks SET attempts=attempts+1 WHERE id=2");
    }
    res.end(JSON.stringify(source));
  });
  await new Promise((ok,reject)=>{upstream.once("error",reject);upstream.listen(0,"127.0.0.1",ok);});
  const env={SQLITE_PATH:playersPath,NODE_ENV:"test",RUST_PVE_SYNC_TEST_ORIGIN:"http://127.0.0.1:"+upstream.address().port,
    SEASONAL_STARTS_AT:String(begins),SEASONAL_ENDS_AT:String(ends)};
  live = await fixture(t, env);
  db = live.openDb();
  createSqliteHelperStore(db);
  upsertSqliteSeasonCycle(db,{cycleId:"fixture",mode:"seasonal",startsAt:begins,endsAt:ends,enabled:true,upstreamContract:"direct_profile"});
  const add=db.prepare("INSERT INTO scan_tasks (id,mode,cycle_id,aid,kind,priority,state,lease_owner,leased_until,"+
    "previous_profile_updated_at,attempts,available_at,created_at,updated_at) VALUES(?,'seasonal',?,?,?,2,'leased',?,?,?,?,?,?,?)");
  const lease=(id,kind,opts={})=>add.run(id,opts.cycle??"fixture",opts.aid??aid,kind,opts.owner??owner,
    opts.until??at+180000,opts.previous??null,1,at,at,at);
  lease(1,"profile");
  lease(2,"linked_pvp");
  lease(3,"ban_check");
  lease(4,"profile",{cycle:"archive"});
  lease(5,"profile",{aid:aid+5,owner:nextOwner});
  lease(6,"profile",{aid:aid+6,until:at-1});
  const token=await signHelperSession(owner,valid);
  const verify=async(body,raw=token,app=live)=>{
    const reply=await app.call("verify",{method:"POST",headers:{...headersFor(raw),"Content-Type":"application/json"},
      body:typeof body==="string"?body:JSON.stringify(body)});
    assert.equal(reply.headers.get("cache-control"),"no-store");
    return [reply.status,await reply.json()];
  };
  assert.deepEqual(await verify({taskId:1},"tampered"),[401,{error:"Invalid helper session"}]);
  for(const payload of ["{",null, {taskId:1,aid}, {taskId:"1"}, {taskId:1.5}]) {
    assert.deepEqual(await verify(payload),[400,{error:"Invalid request"}]);
  }
  for(const taskId of [3,4,5,6,999]) assert.deepEqual(await verify({taskId}),[409,{error:"Invalid lease"}]);
  assert.deepEqual(calls,[]);
  scenario="missing";
  assert.deepEqual(await verify({taskId:1}),[502,{error:"Profile unavailable"}]);
  assert.deepEqual(await verify({taskId:2}),[409,{error:"PvP profile is not cached yet"}]);
  scenario="redirect";
  assert.deepEqual(await verify({taskId:1}),[502,{error:"Profile unavailable"}]);
  scenario="broken";
  assert.deepEqual(await verify({taskId:1}),[502,{error:"Profile unavailable"}]);
  scenario="wrong";
  assert.deepEqual(await verify({taskId:1}),[409,{error:"identity_mismatch"}]);
  assert.deepEqual(await verify({taskId:2}),[409,{error:"PvP profile account mismatch"}]);
  scenario="good";
  db.prepare("UPDATE scan_tasks SET previous_profile_updated_at=? WHERE id=1").run(season.updated);
  assert.deepEqual(await verify({taskId:1}),[409,{error:"stale_profile"}]);
  db.prepare("UPDATE scan_tasks SET previous_profile_updated_at=NULL WHERE id=1").run();
  const snapshots=()=>db.prepare("SELECT COUNT(*) AS n FROM progression_snapshots WHERE mode='seasonal'").get().n;
  assert.equal(snapshots(),0);
  db.exec("CREATE TRIGGER blocked_finish BEFORE UPDATE OF state ON scan_tasks WHEN new.state='completed' AND new.id=1 "+
    "BEGIN SELECT RAISE(ABORT,'fixture interrupted completion'); END");
  assert.deepEqual(await verify({taskId:1}),[503,{error:"Helper unavailable"}]);
  assert.equal(snapshots(),0);
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE id=1").get().state,"leased");
  db.exec("DROP TRIGGER blocked_finish");
  assert.deepEqual(await verify({taskId:1}),[200,{completed:true,capture:"baseline"}]);
  assert.equal(snapshots(),1);
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE id=1").get().state,"queued","first observation queues the next interval");
  assert.deepEqual(await verify({taskId:1}),[409,{error:"Invalid lease"}]);
  scenario="replacement";
  assert.deepEqual(await verify({taskId:2}),[409,{error:"Invalid lease"}]);
  assert.equal(players.prepare("SELECT COUNT(*) AS n FROM players WHERE aid=?").get(aid).n,0);
  scenario="good";
  assert.deepEqual(await verify({taskId:2}),[200,{completed:true,kind:"linked_pvp"}]);
  const projection=players.prepare("SELECT level, hours, profile_updated_at FROM players WHERE aid=?").get(aid);
  assert.deepEqual({...projection},{level:2,hours:120,profile_updated_at:regular.updated});
  const linked=db.prepare("SELECT lifetime_pvp_hours,linked_pvp_achievements,linked_pvp_profile_updated_at FROM player_profiles WHERE aid=?").get(aid);
  assert.deepEqual({...linked},{lifetime_pvp_hours:120,linked_pvp_achievements:'["joined"]',linked_pvp_profile_updated_at:regular.updated});
  assert.equal(db.prepare("SELECT state FROM scan_tasks WHERE id=2").get().state,"completed");
  assert.equal(snapshots(),1);
  assert.equal(calls.filter(item=>item.path==="/regular/items").length,1);
  for(const item of calls) {
    assert.equal(item.authorization,undefined); assert.equal(item.cookie,undefined);
    if(item.path==="/regular/items") continue;
    assert.equal(item.version.length,1);
    if(item.path==="/pvp-season/"+aid+".json") assert.ok(Math.abs(Number(item.version[0])-Math.floor(at/900000))<=1);
    else { assert.equal(item.path,"/profile/"+aid+".json"); assert.ok(Number(item.version[0])>=at); }
  }
});
