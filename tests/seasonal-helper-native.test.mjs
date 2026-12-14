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
