import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "next/cache") {
      return { shortCircuit: true, url: pathToFileURL(resolve("tests/fixtures/next-cache-shim.mjs")).href };
    }
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    try { return nextResolve(specifier, context); } catch (error) {
      if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return nextResolve(`${specifier}.ts`, context);
      throw error;
    }
  },
});

const { GET } = await import("../app/api/support/route.ts");
const { createSupportStore } = await import("../lib/admin/support-db.ts");

function removeTemp(t, directory) {
  try { rmSync(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 25 }); }
  catch (error) {
    // The legacy in-process store may still own a SQLite handle on Windows.
    if (process.platform !== "win32" || !["EPERM", "EBUSY"].includes(error.code)) throw error;
    t.diagnostic("Windows still holds the support fixture: " + error.code);
  }
}

function tempDb(t, seed, beforeRemove) {
  const directory = mkdtempSync(join(tmpdir(), "support-api-"));
  const path = join(directory, "nested", "support.db");
  t.after(async () => {
    try { await beforeRemove?.(); } finally { removeTemp(t, directory); }
  });
  mkdirSync(join(directory, "nested"), { recursive: true });
  const db = new DatabaseSync(path);
  try {
    db.exec("PRAGMA busy_timeout = 5000;");
    seed(createSupportStore(db));
  } finally { db.close(); }
  return path;
}

function withEnv(t, values) {
  const keys = Object.keys(values);
  const previous = Object.fromEntries(keys.map((key) => [key, process.env[key]]));
  Object.assign(process.env, values);
  t.after(() => {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key]; else process.env[key] = value;
    }
  });
}

async function readJson(response) {
  assert.equal(response.status, 200);
  return response.json();
}

const PUBLIC_CACHE_POLICY = "public, max-age=30, s-maxage=60";

/** Assert the exact policy, not a substring: a fallback that shipped no
 *  Cache-Control at all also satisfies `/max-age/`, which is how it survived. */
function assertPublicCachePolicy(response) {
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("cache-control"), PUBLIC_CACHE_POLICY);
  assert.equal(response.headers.get("vary"), "Accept-Language");
}

test("support content returns only live notifications and the active goal", async (t) => {
  const path = tempDb(t, (store) => {
    store.createNotification({ title: "Live", body: "Shown", level: "warn", href: "/about" });
    const hidden = store.createNotification({ title: "Hidden", body: "Not shown" });
    store.setNotificationActive(hidden.id, false);
    store.createGoal({ collectedRub: 4200, goalRub: 10000, usdRate: 95 });
  });
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: path });

  const response = await GET();
  const body = await readJson(response);
  assert.deepEqual(body.notifications.map((item) => item.title), ["Live"]);
  assert.equal(body.notifications[0].href, "/about");
  assert.equal(body.notifications[0].level, "warn");
  assert.equal(body.goal.collectedRub, 4200);
  assert.equal(body.goal.goalRub, 10000);
  assert.equal(body.goal.usdRate, 95);
  assertPublicCachePolicy(response);
});

test("support content filters notices by the site language", async (t) => {
  const path = tempDb(t, (store) => {
    store.createNotification({ title: "RU", body: "Russian", language: "ru" });
    store.createNotification({ title: "EN", body: "English", language: "en" });
    store.createNotification({ title: "Both", body: "Both", language: "both" });
  });
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: path });

  const en = await GET(new Request("http://localhost/api/support", {
    headers: { "Accept-Language": "en-US,en;q=0.9" },
  }));
  assert.deepEqual((await readJson(en)).notifications.map((item) => item.title), ["EN", "Both"]);
  assertPublicCachePolicy(en);

  const ru = await GET(new Request("http://localhost/api/support", {
    headers: { "Accept-Language": "ru-RU,ru;q=0.9,en;q=0.8" },
  }));
  assert.deepEqual((await readJson(ru)).notifications.map((item) => item.title), ["RU", "Both"]);
  assertPublicCachePolicy(ru);
});

test("support content honors quality values and keeps headerless calls broad", async (t) => {
  const path = tempDb(t, (store) => {
    store.createNotification({ title: "RU", body: "Russian", language: "ru" });
    store.createNotification({ title: "EN", body: "English", language: "en" });
  });
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: path });

  const preferred = await GET(new Request("http://localhost/api/support", {
    headers: { "Accept-Language": "ru;q=0.4,en;q=0.9" },
  }));
  assert.deepEqual((await readJson(preferred)).notifications.map((item) => item.title), ["EN"]);

  const bare = await GET(new Request("http://localhost/api/support", {
    headers: { "Accept-Language": "en;q=0.9" },
  }));
  assert.deepEqual((await readJson(bare)).notifications.map((item) => item.title), ["EN"]);

  const headerless = await GET();
  assert.deepEqual((await readJson(headerless)).notifications.map((item) => item.title), ["RU", "EN"]);
});

test("support content is empty when nothing is live, so the block draws nothing", async (t) => {
  const path = tempDb(t, (store) => {
    const notice = store.createNotification({ title: "Draft", body: "Hidden" });
    store.setNotificationActive(notice.id, false);
    const goal = store.createGoal({ collectedRub: 0, goalRub: 5000, usdRate: 95 });
    store.deleteGoal(goal.id);
  });
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: path });

  const response = await GET();
  assert.deepEqual(await readJson(response), { notifications: [], goal: null });
  assertPublicCachePolicy(response);
});

test("Axum serves the same public support projection from SQLite, without writing or reading payments", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  let sql, server;
  const file = tempDb(t, store => {
    store.createNotification({ title: "RU", body: "Russian", href: "/about?lang=ru", language: "ru", level: "danger" });
    store.createNotification({ title: "EN", body: "English", language: "en", level: "warn" });
    store.createNotification({ title: "Both", body: "Both", language: "both" });
    const hidden = store.createNotification({ title: "Unpublished", body: "Do not show this" });
    store.setNotificationActive(hidden.id, false);
    store.createGoal({ collectedRub: 42, goalRub: 100, usdRate: 95.25 });
  }, async () => {
    try { await server?.stop(); } finally { sql?.close(); }
  });
  sql = new DatabaseSync(file);
  sql.exec("INSERT INTO support_settings VALUES('admin_only','do not read',1)");
  server = await startRustBackend({ ADMIN_ANALYTICS_SQLITE_PATH: file });
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: file });
  const { get: httpGet } = await import("node:http");
  // Fetch supplies Accept-Language: * on its own; direct HTTP tests true absence.
  const readNative = headers => new Promise((resolve, reject) => {
    httpGet(server.base + "/api/support", { headers }, response => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", chunk => { body += chunk; });
      response.once("error", reject);
      response.once("end", () => resolve(new Response(body, {
        status: response.statusCode, headers: response.headers,
      })));
    }).once("error", reject);
  });
  for (const header of [undefined, "", "ru", "en-US", "ru;q=0.4,en;q=0.9", "en;q=0,ru;q=0", "fr,en;q=.9", "EN-gb,RU",
    "en;q=bad,ru;q=0.5", "ru;q=0.7,en;q=0.7", "ru;q=0.1,en;q=0x1", "fr;q=.4", "ru;more=x;q=0.01,en"]) {
    const headers = header === undefined ? {} : { "Accept-Language": header };
    const ts = await GET(new Request("http://localhost/api/support", { headers }));
    const current = sql.prepare("PRAGMA data_version").get().data_version;
    const rust = await readNative(headers);
    assertPublicCachePolicy(rust);
    assert.deepEqual(await rust.json(), await ts.json(), String(header));
    assert.equal(sql.prepare("PRAGMA data_version").get().data_version, current);
  }
  sql.exec("UPDATE support_notifications SET is_active=0 WHERE language='en'");
  const updated = await fetch(server.base + "/api/support", { headers: { "Accept-Language": "en" } });
  assert.deepEqual((await updated.json()).notifications.map(item => item.title), ["Both"]);
  const slash = await fetch(server.base + "/api/support/?test=1", { redirect: "manual" });
  assert.equal(slash.status, 308);
  assert.equal(slash.headers.get("location"), "/api/support?test=1");
  for (const [method, status] of [["HEAD", 200], ["OPTIONS", 204], ["POST", 405]]) {
    const response = await fetch(server.base + "/api/support", { method });
    assert.equal(response.status, status);
    assert.equal(await response.text(), "");
  }
});

test("Axum exposes legacy notices in both languages and keeps unavailable config empty", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const root = mkdtempSync(join(tmpdir(), "support-rust-legacy-"));
  const file = join(root, "legacy.sqlite");
  let db, native;
  t.after(async () => {
    try { await native?.stop(); } finally {
      try { db?.close(); } finally { removeTemp(t, root); }
    }
  });
  db = new DatabaseSync(file);
  db.exec(`CREATE TABLE support_notifications(id INTEGER PRIMARY KEY,title TEXT,body TEXT,href TEXT,level TEXT,is_active INTEGER,created_at INTEGER,updated_at INTEGER);
     INSERT INTO support_notifications VALUES (1,'Legacy','Legacy',NULL,'warn',1,10,20);
     CREATE TABLE support_fundraising_goals(id INTEGER PRIMARY KEY,collected_rub INTEGER,goal_rub INTEGER,usd_rate REAL,is_active INTEGER,updated_at INTEGER)`);
  native = await startRustBackend({ ADMIN_ANALYTICS_SQLITE_PATH: file });
  const legacy = await fetch(native.base + "/api/support", { headers: { "Accept-Language": "en" } });
  assertPublicCachePolicy(legacy);
  assert.equal((await legacy.json()).notifications[0].language, "both");
  assert.equal(db.prepare("SELECT count(*) n FROM pragma_table_info('support_notifications') WHERE name='language'").get().n, 0);
  db.exec("DROP TABLE support_notifications");
  const fallback = await fetch(native.base + "/api/support");
  assertPublicCachePolicy(fallback);
  assert.deepEqual(await fallback.json(), { notifications: [], goal: null });
  assert.equal(db.prepare("SELECT count(*) n FROM sqlite_master WHERE name='support_notifications'").get().n, 0);
});

test("support content returns the safe empty fallback when the store cannot open", async (t) => {
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: "\\\\invalid\\path\\support.db" });
  assert.deepEqual(await readJson(await GET()), { notifications: [], goal: null });
});

test("support content gives the fallback the same public cache policy as the live config", async (t) => {
  // Initialization mkdirs the parent directory, and package.json is a tracked
  // file that is always present, so the mkdir fails with EEXIST. That fails fast
  // and does not depend on a local-only directory such as ops/ existing.
  withEnv(t, { ADMIN_ANALYTICS_SQLITE_PATH: "package.json/support.db" });

  const unavailable = await GET();
  assert.deepEqual(await readJson(unavailable), { notifications: [], goal: null });
  assertPublicCachePolicy(unavailable);
  // The failed initialization armed a five-second backoff, so the store is skipped
  // entirely. Different trigger, same fallback, same policy.
  const backingOff = await GET();
  assert.deepEqual(await readJson(backingOff), { notifications: [], goal: null });
  assertPublicCachePolicy(backingOff);
});

test("native support editor keeps content atomic and does not touch payment setup", async (t) => {
  const { existsSync } = await import("node:fs");
  const { SignJWT } = await import("jose");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const dir = mkdtempSync(join(tmpdir(),"rust-admin-support-"));
  const file = join(dir,"support.db"), missing = join(dir,"missing.db");
  const key = "test-admin-support-secret-over-32-bytes";
  const env = {
    ADMIN_ANALYTICS_SQLITE_PATH:file, NODE_ENV:"production", ADMIN_GOOGLE_SUB:"admin-fixture",
    AUTH_SECRET:key, PUBLIC_BASE_URL:"https://tarkovstats.online",
  };
  withEnv(t,{ADMIN_ANALYTICS_SQLITE_PATH:file});
  const db = new DatabaseSync(file);
  db.exec(`CREATE TABLE support_notifications(id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, body TEXT NOT NULL,
    href TEXT, level TEXT NOT NULL DEFAULT 'info', is_active INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
    INSERT INTO support_notifications VALUES (1,'Legacy','For every language','/about','info',1,10,10)`);
  const tables = (db) => db.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").all().map(row=>row.name);
  let runtime;
  try {
    const sign = (sub) => new SignJWT({name:"Same",email:"same@example.test"}).setProtectedHeader({alg:"HS256"})
      .setSubject(sub).setExpirationTime("1 hour").sign(new TextEncoder().encode(key));
    const [admin, viewer] = await Promise.all(["admin-fixture","viewer"].map(sign));
    runtime = await startRustBackend(env);
    const send = (payload, jwt = admin, headers = {})=>fetch(runtime.base + "/api/admin/support", {
      method:payload === undefined ? "GET" : "POST",
      headers:{ cookie:jwt ? "session=" + jwt : "", origin:"https://tarkovstats.ru","content-type":"application/json",...headers },
      ...(payload === undefined ? {} : {body:JSON.stringify(payload)}) });
    const check = async (res, code) => {
      assert.equal(res.status,code);
      assert.equal(res.headers.get("cache-control"),"no-store");
      assert.equal(res.headers.get("referrer-policy"),"no-referrer");
      assert.equal(res.headers.get("x-robots-tag"),"noindex");
      return res.json();
    };
    assert.deepEqual(await check(await send(undefined,null),401),{error:"admin_access_denied"});
    assert.deepEqual(await check(await send(undefined,viewer),403),{error:"admin_access_denied"});
    assert.deepEqual(await check(await send({action:"create_goal"},viewer),403),{error:"Forbidden"});
    assert.deepEqual(await check(await send({action:"create_goal"},admin,{"content-type":"text/plain"}),415),
      {error:"Content-Type must be application/json"});
    assert.deepEqual(await check(await send({action:"create_goal"},admin,{
      origin:"https://example.invalid","x-forwarded-host":"example.invalid","x-forwarded-proto":"https",
    }),403),{error:"Invalid origin"});
    const old = await check(await send(),200);
    assert.deepEqual(old,{notifications:[{id:1,title:"Legacy",body:"For every language",href:"/about",
      level:"info",language:"both",isActive:true,createdAt:10,updatedAt:10}],goals:[],available:true});
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM pragma_table_info('support_notifications') WHERE name='language'").get().n,0);
    const apply = async (data,code = 200) => check(await send(data),code);
    assert.deepEqual(await apply({action:"create_notification",title:"A",body:"B",href:"//example.invalid"},400),
      {error:"invalid link"});
    assert.deepEqual(await apply({action:"create_notification",title:"A",body:"B",href:"javascript:void(0)"},400),
      {error:"link must be a path or an https URL"});
    const created = await apply({action:"create_notification",title:" Update ",body:" Live ",language:"en",level:"warn",href:"/about"});
    const noticeId = created.notification.id;
    assert.deepEqual([created.notification.title,created.notification.body,created.notification.isActive],["Update","Live",true]);
    assert.deepEqual(created.notifications.map(notice=>notice.language),["both","en"]);
    const revised = await apply({action:"update_notification",id:noticeId,href:null,language:"ru"});
    assert.deepEqual([revised.notification.href,revised.notification.language,revised.notification.level],[null,"ru","warn"]);
    assert.equal((await apply({action:"set_notification_active",id:noticeId,active:false})).notifications[1].isActive,false);
    assert.deepEqual(await apply({action:"update_notification",id:999,body:"X"},400),{error:"notification not found"});
    const goalA = (await apply({action:"create_goal",collectedRub:100.5,goalRub:500.2,usdRate:90.5})).goal;
    const goalB = (await apply({action:"create_goal",collectedRub:42,goalRub:800})).goal;
    assert.deepEqual([goalA.collectedRub,goalA.goalRub,goalA.usdRate,goalA.isActive,goalB.isActive],[101,500,90.5,true,false]);
    assert.deepEqual(await apply({action:"update_goal",id:goalB.id,goalRub:0},400),{error:"goal must be positive"});
    assert.equal((await apply({action:"update_goal",id:goalB.id,collectedRub:51})).goal.collectedRub,51);
    db.exec(`CREATE TRIGGER reject_native_goal BEFORE UPDATE OF is_active ON support_fundraising_goals
      WHEN NEW.id=${goalB.id} AND NEW.is_active=1 BEGIN SELECT RAISE(ABORT,'fixture failure'); END`);
    assert.deepEqual(await apply({action:"set_goal_active",id:goalB.id},503),{error:"Support content failed"});
    assert.equal(db.prepare("SELECT id FROM support_fundraising_goals WHERE is_active=1").get().id,goalA.id);
    db.exec("DROP TRIGGER reject_native_goal");
    assert.deepEqual((await apply({action:"set_goal_active",id:goalB.id})).goals.map(goal=>goal.isActive),[false,true]);
    assert.deepEqual(tables(db),["support_fundraising_goals","support_notifications"]);
    const first = await check(await send(),200);
    const reference = createSupportStore(db);
    assert.deepEqual(first,{notifications:reference.listNotifications(),goals:reference.listGoals(),available:true});
    const publicResponse = reference.getActive("en");
    assert.deepEqual(publicResponse.notifications.map(row=>row.title),["Legacy"]);
    assert.equal(publicResponse.goal.id,goalB.id);
    assert.equal((await apply({action:"delete_notification",id:noticeId})).notifications.length,1);
    assert.deepEqual((await apply({action:"delete_goal",id:goalB.id})).goals.map(goal=>goal.isActive),[false]);
    await runtime.stop();
    runtime = await startRustBackend({...env,ADMIN_ANALYTICS_SQLITE_PATH:missing});
    assert.deepEqual(await check(await send(),200),{notifications:[],goals:[],available:false});
    assert.equal(existsSync(missing),false);
  } finally {
    try { await runtime?.stop(); } finally {
      try { db.close(); } finally { removeTemp(t, dir); }
    }
  }
});
