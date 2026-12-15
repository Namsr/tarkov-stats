import assert from "node:assert/strict";
import { AsyncLocalStorage } from "node:async_hooks";
import { mkdtempSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { authSecretKey } from "../lib/auth/secret.ts";

// Next's Node server loads `node-environment` first, which is the only reason
// `after()`'s work store is a real AsyncLocalStorage instead of a fake whose
// `run()` throws. Reproduce that one line before any Next module is loaded.
globalThis.AsyncLocalStorage ??= AsyncLocalStorage;

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "next/headers") return nextResolve("next/headers.js", context);
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const directory = mkdtempSync(join(tmpdir(), "tarkov-auth-routes-"));
process.env.SQLITE_PATH = join(directory, "players.db");
process.env.ADMIN_ANALYTICS_SQLITE_PATH = join(directory, "admin-analytics.db");
// `encryptSession` signs with AUTH_SECRET. The callback's `after()` task is
// deliberately dropped by the no-op work context below, so no analytics are
// written here; the store paths stay off the container's /data regardless, in
// case that context ever stops being a no-op.
process.env.AUTH_SECRET = "auth-routes-test-secret";
process.env.PUBLIC_BASE_URL = "https://example.test";
process.env.OBSERVABILITY_SAMPLE_RATE = "0";

const { NextRequest } = await import("next/server");
const { decryptSession } = await import("../lib/auth/session.ts");
// `after()` reads Next's own work-context AsyncLocalStorage and throws without
// one, which drops the success branch into its `login_failed` catch. Borrowing
// the store is the only way to invoke that branch outside a real request.
// The deep path is acceptable because it is the very module `next/server`
// itself loads (next/server.js -> after/index.js -> after.js ->
// work-async-storage.external): renaming it breaks Next wholesale rather than
// this one test, and `next` ships no `exports` map offering a stabler route.
const { workAsyncStorage } = await import("next/dist/server/app-render/work-async-storage.external.js");
const { workUnitAsyncStorage } = await import("next/dist/server/app-render/work-unit-async-storage.external.js");
const { POST: logout } = await import("../app/api/auth/logout/route.ts");
const { GET: startGoogleLogin } = await import("../app/api/auth/google/route.ts");
const { GET: finishGoogleLogin } = await import("../app/api/auth/google/callback/route.ts");

const callbackUrl = "http://local/api/auth/google/callback";

test("production sessions reject AUTH_SECRET values shorter than 32 UTF-8 bytes", () => {
  assert.throws(() => authSecretKey("too-short", "production"), /at least 32 bytes in production/);
  assert.equal(authSecretKey("x".repeat(32), "production").byteLength, 32);
});

test("development keeps short local secrets usable", () => {
  assert.equal(authSecretKey("local-only", "development").byteLength, 10);
  assert.throws(() => authSecretKey(undefined, "development"), /AUTH_SECRET is not set/);
});

test("logging out clears the session and answers no-store, so a shared cache cannot replay it", async () => {
  // The route takes no request and checks no session: its whole point is to drop
  // a cookie that may be absent, so an anonymous caller reaches this branch too.
  const response = await logout();
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { ok: true });
  assert.match(response.headers.get("set-cookie") ?? "", /^session=;/);
  // What used to be missing: nothing told the shared cache in front of the app
  // that this credential-clearing response must not be stored.
  assert.equal(response.headers.get("cache-control"), "no-store");
});

test("both Google login redirects are no-store, including the not-configured fallback", async () => {
  // Unconfigured credentials: the graceful redirect that the catch returns.
  delete process.env.GOOGLE_CLIENT_ID;
  const unconfigured = await startGoogleLogin(new NextRequest("http://local/api/auth/google"));
  assert.equal(unconfigured.status, 307);
  assert.equal(unconfigured.headers.get("location"), "https://example.test/?auth_error=not_configured");
  assert.equal(unconfigured.headers.get("cache-control"), "no-store");

  process.env.GOOGLE_CLIENT_ID = "test-client-id";
  const started = await startGoogleLogin(new NextRequest("http://local/api/auth/google"));
  assert.equal(started.status, 307);
  assert.match(started.headers.get("location") ?? "", /^https:\/\/accounts\.google\.com\//);
  assert.match(started.headers.get("set-cookie") ?? "", /^oauth_state=/);
  // The CSRF state cookie is minted per request, so the redirect must not be
  // shared either.
  assert.equal(started.headers.get("cache-control"), "no-store");
});

test("every reachable Google callback redirect is no-store", async () => {
  // Google reported an error back to us.
  const denied = await finishGoogleLogin(new NextRequest(`${callbackUrl}?error=access_denied`));
  assert.equal(denied.status, 307);
  assert.equal(denied.headers.get("location"), "https://example.test/?auth_error=access_denied");
  assert.equal(denied.headers.get("cache-control"), "no-store");

  // CSRF check failed: missing or mismatched state cookie.
  const invalid = await finishGoogleLogin(new NextRequest(`${callbackUrl}?code=c&state=s`));
  assert.equal(invalid.status, 307);
  assert.equal(invalid.headers.get("location"), "https://example.test/?auth_error=invalid_state");
  assert.equal(invalid.headers.get("cache-control"), "no-store");

  // Matching state, but the token exchange fails and lands in the catch.
  const realFetch = globalThis.fetch;
  globalThis.fetch = () => Promise.reject(new Error("token endpoint unreachable"));
  const failed = await finishGoogleLogin(
    new NextRequest(`${callbackUrl}?code=c&state=s`, { headers: { cookie: "oauth_state=s" } })
  );
  globalThis.fetch = realFetch;
  assert.equal(failed.status, 307);
  assert.equal(failed.headers.get("location"), "https://example.test/?auth_error=login_failed");
  assert.match(failed.headers.get("set-cookie") ?? "", /^oauth_state=;/);
  assert.equal(failed.headers.get("cache-control"), "no-store");
});

test("the callback's session-issuing redirect is no-store when it is actually reached", async () => {
  // Unlike the other six branches this one signs a real session, so it is the
  // response a shared cache must never replay. Drive it live rather than
  // reading the source: the branch used to hide behind an `after()` call that
  // threw outside a request scope, and nothing here would have noticed.
  process.env.GOOGLE_CLIENT_ID = "test-client-id";
  process.env.GOOGLE_CLIENT_SECRET = "test-client-secret";

  // Answer both Google endpoints so the route gets past the CSRF check and
  // signs a session instead of landing in its `login_failed` catch.
  const realFetch = globalThis.fetch;
  globalThis.fetch = (url) => {
    const body = String(url).startsWith("https://oauth2.googleapis.com/token")
      ? { access_token: "test-access-token" }
      : { sub: "google-user-1", email: "player@example.test", name: "Player" };
    return Promise.resolve(new Response(JSON.stringify(body), { status: 200 }));
  };
  let res;
  try {
    res = await workAsyncStorage.run(
      { afterContext: { after: () => {} } },
      // Next 16.3 requires both request contexts for after().
      () => workUnitAsyncStorage.run({ type: "request", phase: "action" }, () => finishGoogleLogin(
        new NextRequest(`${callbackUrl}?code=c&state=s`, { headers: { cookie: "oauth_state=s" } })
      ))
    );
  } finally {
    globalThis.fetch = realFetch;
    delete process.env.GOOGLE_CLIENT_SECRET;
  }

  assert.equal(res.status, 307);
  assert.equal(res.headers.get("location"), "https://example.test/");
  // A deletion also emits `session=`, so decode the value instead: this branch
  // has to hand back a session cookie the app itself would accept.
  const setCookies = res.headers.getSetCookie();
  assert.ok(setCookies.some((cookie) => /^oauth_state=;/.test(cookie)));
  const sessionCookie = setCookies.find((cookie) => cookie.startsWith("session=")) ?? "";
  const token = /^session=([^;]+)/.exec(sessionCookie)?.[1];
  assert.ok(token, `the success branch must hand back a session cookie, got: ${sessionCookie}`);
  // Without the HttpOnly flag the cookie is readable by any script on the page.
  assert.match(sessionCookie, /;\s*HttpOnly(?:;|$)/i);
  assert.equal((await decryptSession(token))?.sub, "google-user-1");
  const { getAxisLeagueStore } = await import("../lib/admin/axis-league-db.ts");
  const identities = await getAxisLeagueStore();
  identities.setKdaEditor("google-user-1", true);
  assert.deepEqual(identities.listKdaEditors().map(row => ({ ...row })), [{ subject: "google-user-1", name: "Player" }]);
  assert.equal(res.headers.get("cache-control"), "no-store");
});

test("the auth routes single-source the directive and never redirect bare", async () => {
  const [logoutRoute, googleRoute, callbackRoute] = await Promise.all([
    readFile("app/api/auth/logout/route.ts", "utf8"),
    readFile("app/api/auth/google/route.ts", "utf8"),
    readFile("app/api/auth/google/callback/route.ts", "utf8"),
  ]);

  // logout has a single json branch; the two OAuth routes redirect on every path.
  assert.equal(
    (logoutRoute.match(/NextResponse\.json\(\{ ok: true \}, \{ headers: noStore \}\)/g) ?? []).length,
    1
  );
  for (const [name, source, expected] of [
    ["auth/google", googleRoute, 2],
    ["auth/google/callback", callbackRoute, 4],
  ]) {
    const redirects = (source.match(/NextResponse\.redirect\(/g) ?? []).length;
    assert.equal(redirects, expected, `${name} gained or lost a response branch`);
    const guarded = (source.match(/NextResponse\.redirect\([\s\S]{0,60}?\{ headers: noStore \}\)/g) ?? []).length;
    assert.equal(guarded, redirects, `every ${name} redirect must carry no-store`);
    // Keep the directive single-sourced rather than re-spelled at a return site.
    assert.equal((source.match(/"Cache-Control"/g) ?? []).length, 1, `${name} re-spells the directive`);
    assert.doesNotMatch(source, /NextResponse\.redirect\((?:home|authUrl)\);/);
  }
});
test("Rust OAuth entry matches Node and hands a valid state cookie to the existing callback", async () => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const runtime = await startRustBackend({
    NODE_ENV: "production", PUBLIC_BASE_URL: "https://example.test/",
    GOOGLE_CLIENT_ID: "test-client-id",
  });
  const request = (path, init = {}) => fetch(runtime.base + path, { ...init, redirect: "manual" });
  try {
    const rust = await request("/api/auth/google", { headers: {
      "x-forwarded-host": "unused.example", "x-forwarded-proto": "http",
    } });
    const old = await startGoogleLogin(new NextRequest("http://local/api/auth/google"));
    assert.equal(rust.status, old.status);
    assert.equal(rust.headers.get("cache-control"), "no-store");
    const google = new URL(rust.headers.get("location"));
    const oldGoogle = new URL(old.headers.get("location"));
    const state = google.searchParams.get("state");
    assert.match(state, /^[a-f0-9]{8}(?:-[a-f0-9]{4})-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/);
    google.searchParams.delete("state");
    oldGoogle.searchParams.delete("state");
    assert.equal(google.toString(), oldGoogle.toString());
    assert.equal(google.searchParams.get("redirect_uri"), "https://example.test/api/auth/google/callback");
    const cookie = rust.headers.get("set-cookie");
    assert.equal(cookie.split(";")[0], "oauth_state=" + state);
    for (const flag of ["Path=/", "Max-Age=600", "Secure", "HttpOnly", "SameSite=lax"]) {
      assert.ok(cookie.split("; ").includes(flag), "missing " + flag);
    }
    const again = await request("/api/auth/google");
    const nextState = new URL(again.headers.get("location")).searchParams.get("state");
    assert.notEqual(state, nextState);
    const callback = callbackUrl + "?code=fixture&state=" + state;
    const fetchImpl = globalThis.fetch;
    try {
      globalThis.fetch = async (target) => {
        assert.equal(String(target), "https://oauth2.googleapis.com/token");
        return new Response(null, { status: 503 });
      };
      // The mocked 503 is reached only if the cookie/state pair passes the live
      // Next callback admission. It must not be handled as invalid_state.
      const result = await finishGoogleLogin(new NextRequest(callback, {
        headers: { cookie: cookie.split(";")[0] },
      }));
      assert.equal(new URL(result.headers.get("location")).searchParams.get("auth_error"), "login_failed");
    } finally { globalThis.fetch = fetchImpl; }

    const rustLogout = await request("/api/auth/logout", { method: "POST" });
    const nextLogout = await logout();
    assert.equal(rustLogout.status, nextLogout.status);
    assert.deepEqual(await rustLogout.json(), await nextLogout.json());
    assert.equal(rustLogout.headers.get("set-cookie"), nextLogout.headers.get("set-cookie"));
    assert.equal(rustLogout.headers.get("cache-control"), "no-store");
    const unsupported = await request("/api/auth/logout", { method: "GET" });
    assert.equal(unsupported.status, 405);
    assert.equal(unsupported.headers.get("set-cookie"), null);
    const options = await request("/api/auth/logout", { method: "OPTIONS" });
    assert.equal(options.headers.get("allow"), "OPTIONS, POST");
    const slash = await request("/api/auth/google/?query=one");
    assert.equal(slash.status, 308);
    assert.equal(slash.headers.get("location"), "/api/auth/google?query=one");
  } finally { await runtime.stop(); }

  const unconfigured = await startRustBackend({ NODE_ENV: "production", PUBLIC_BASE_URL: "https://example.test", GOOGLE_CLIENT_ID: "" });
  try {
    const res = await fetch(unconfigured.base + "/api/auth/google", { redirect: "manual" });
    assert.equal(res.status, 307);
    assert.equal(res.headers.get("location"), "https://example.test/?auth_error=not_configured");
    assert.equal(res.headers.get("set-cookie"), null);
    assert.equal(res.headers.get("cache-control"), "no-store");
  } finally { await unconfigured.stop(); }

  const noOrigin = await startRustBackend({ NODE_ENV: "production", PUBLIC_BASE_URL: "", GOOGLE_CLIENT_ID: "test-client-id" });
  try {
    const res = await fetch(noOrigin.base + "/api/auth/google", { redirect: "manual",
      headers: { "x-forwarded-host": "external.example", "x-forwarded-proto": "https" } });
    assert.equal(res.status, 503);
    assert.equal(res.headers.get("location"), null);
    assert.equal(res.headers.get("cache-control"), "no-store");
    assert.equal(res.headers.get("set-cookie"), null);
  } finally { await noOrigin.stop(); }

  const local = await startRustBackend({ NODE_ENV: "development", PUBLIC_BASE_URL: "", GOOGLE_CLIENT_ID: "test-client-id" });
  try {
    const res = await fetch(local.base + "/api/auth/google", { redirect: "manual" });
    assert.equal(res.status, 307);
    assert.equal(new URL(res.headers.get("location")).searchParams.get("redirect_uri"),
      local.base + "/api/auth/google/callback");
    assert.ok(!res.headers.get("set-cookie").split("; ").includes("Secure"));
  } finally { await local.stop(); }
});

test("Rust callback verifies the state and signs a session that the existing Next verifier accepts", async () => {
  const { createServer } = await import("node:http");
  const { createHmac } = await import("node:crypto");
  const { DatabaseSync } = await import("node:sqlite");
  const { createAnalyticsStore } = await import("../lib/admin/analytics-db.ts");
  const { createAxisLeagueStore } = await import("../lib/admin/axis-league-db.ts");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const database = join(directory, "rust-callback.db");
  const db = new DatabaseSync(database);
  // The callback and session route perform bounded background DB writes.
  // This fixture observes their rows with a separate rollback-journal handle:
  // let a brief exclusive commit finish, but still fail on persistent locking.
  db.exec("PRAGMA busy_timeout = 1000");
  createAnalyticsStore(db);
  createAxisLeagueStore(db);
  const oldSecret = process.env.AUTH_SECRET;
  const secret = "local-test-secret-0123456789-abcdefghijk";
  process.env.AUTH_SECRET = secret;
  const requests = [];
  let providerStatus = 200;
  let providerUser = { sub: "123456789", email: "fixture@example.test", name: "Fixture User", picture: "" };
  const server = createServer(async (req, res) => {
    const parts = [];
    for await (const part of req) parts.push(part);
    requests.push({ method: req.method, path: req.url, body: Buffer.concat(parts).toString(),
      contentType: req.headers["content-type"], authorization: req.headers.authorization });
    res.setHeader("content-type", "application/json");
    if (req.url === "/token") return res.writeHead(providerStatus).end(JSON.stringify({ access_token: "fixture-access-token" }));
    if (req.url === "/oauth2/v3/userinfo") return res.end(JSON.stringify(providerUser));
    return res.writeHead(404).end();
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  let runtime;
  try {
    runtime = await startRustBackend({
      NODE_ENV: "production", PUBLIC_BASE_URL: "https://example.test", GOOGLE_CLIENT_ID: "fixture-client",
      GOOGLE_CLIENT_SECRET: "fixture-client-secret", AUTH_SECRET: secret, ANALYTICS_HASH_SECRET: "fixture-analytics-hmac",
      ADMIN_ANALYTICS_SQLITE_PATH: database, ADMIN_GOOGLE_SUB: "987654321",
      RUST_AUTH_TEST_ORIGIN: "http://127.0.0.1:" + server.address().port,
    });
    const callback = runtime.base + "/api/auth/google/callback";
    const start = () => fetch(runtime.base + "/api/auth/google", { redirect: "manual" });
    const auth = await start();
    const state = new URL(auth.headers.get("location")).searchParams.get("state");
    const stateCookie = auth.headers.get("set-cookie").split(";")[0];
    const complete = (query, cookie) => fetch(callback + "?" + query, {
      redirect: "manual", headers: cookie ? { cookie } : {},
    });
    const result = (response) => new URL(response.headers.get("location")).searchParams.get("auth_error");
    assert.equal(result(await complete("error=access_denied")), "access_denied");
    assert.equal(result(await complete("code=x&state=" + state)), "invalid_state");
    assert.equal(result(await complete("code=x&state=" + state + "other", stateCookie)), "invalid_state");
    assert.deepEqual(requests, [], "invalid state must not start a token exchange");

    providerStatus = 503;
    const failure = await complete("code=x&state=" + state, stateCookie);
    assert.equal(result(failure), "login_failed");
    assert.equal(failure.headers.get("cache-control"), "no-store");
    assert.match(failure.headers.getSetCookie().join(" "), /^oauth_state=;/);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM auth_activity_daily").get().n, 0);

    providerStatus = 200;
    const success = await complete("code=fixture-code&state=" + state, stateCookie);
    assert.equal(success.status, 307);
    assert.equal(success.headers.get("location"), "https://example.test/");
    assert.equal(success.headers.get("cache-control"), "no-store");
    assert.equal(requests.at(-2).method, "POST");
    assert.equal(requests.at(-2).contentType, "application/x-www-form-urlencoded");
    assert.deepEqual(Object.fromEntries(new URLSearchParams(requests.at(-2).body)), {
      code: "fixture-code", client_id: "fixture-client", client_secret: "fixture-client-secret",
      grant_type: "authorization_code", redirect_uri: "https://example.test/api/auth/google/callback",
    });
    assert.equal(requests.at(-1).authorization, "Bearer fixture-access-token");
    const [session, cleared] = success.headers.getSetCookie();
    assert.match(cleared, /^oauth_state=;/);
    assert.match(session, /Max-Age=2592000; Secure; HttpOnly; SameSite=lax$/);
    const encrypted = session.split(";")[0].slice("session=".length);
    assert.deepEqual(await decryptSession(encrypted), providerUser);
    const nativeSession = await fetch(runtime.base + "/api/auth/me", { headers: { cookie: "session=" + encrypted } });
    assert.deepEqual((await nativeSession.json()).user, providerUser);
    assert.equal(db.prepare("SELECT name FROM axis_google_accounts WHERE google_sub=?").get(providerUser.sub).name,
      providerUser.name);
    const tags = db.prepare("SELECT subject_hash,sign_ins,activities FROM auth_activity_daily").all();
    assert.equal(tags[0].subject_hash, createHmac("sha256", "fixture-analytics-hmac").update(providerUser.sub).digest("hex"));
    assert.deepEqual([tags[0].sign_ins, tags[0].activities], [1, 1]);

    // The operator does not count towards site analytics or expose their email
    // as a public display name when the provider sends no separate name.
    providerUser = { sub: "987654321", email: "admin@example.test" };
    const again = await start();
    const newState = new URL(again.headers.get("location")).searchParams.get("state");
    const admin = await complete("code=admin-code&state=" + newState, again.headers.get("set-cookie").split(";")[0]);
    assert.equal(admin.status, 307);
    assert.equal(db.prepare("SELECT name FROM axis_google_accounts WHERE google_sub=?").get(providerUser.sub).name, null);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM auth_activity_daily").get().n, 1);
  } finally {
    await runtime?.stop();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    db.close();
    process.env.AUTH_SECRET = oldSecret;
  }
});

test("Rust /api/auth/me accepts existing signed sessions and resolves AXIS roles without Next", async () => {
  const { DatabaseSync } = await import("node:sqlite");
  const { SignJWT } = await import("jose");
  const { encryptSession } = await import("../lib/auth/session.ts");
  const { createAnalyticsStore } = await import("../lib/admin/analytics-db.ts");
  const { createAxisLeagueStore } = await import("../lib/admin/axis-league-db.ts");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const database = join(directory, "rust-session-reader.db");
  const db = new DatabaseSync(database);
  createAnalyticsStore(db);
  const axis = createAxisLeagueStore(db);
  axis.setAxisRole("player-sub", "player");
  axis.setAxisRole("legacy-mod-sub", "player");
  db.prepare("INSERT INTO axis_kda_editors(google_sub) VALUES (?)").run("legacy-mod-sub");
  const previous = process.env.AUTH_SECRET;
  const secret = "local-interop-secret-abcdef0123456789-abcdefghijk";
  process.env.AUTH_SECRET = secret;
  let runtime;
  try {
    runtime = await startRustBackend({
      NODE_ENV: "production", PUBLIC_BASE_URL: "https://example.test", AUTH_SECRET: secret,
      ADMIN_ANALYTICS_SQLITE_PATH: database, ADMIN_GOOGLE_SUB: "site-admin-sub",
      ANALYTICS_HASH_SECRET: "fixture-analytics-hmac",
    });
    const path = runtime.base + "/api/auth/me";
    const get = (token, init = {}) => fetch(path, { ...init,
      headers: token ? { cookie: "session=" + token } : {} });
    const anon = {user:null, isAdmin:false, canEditAxisKda:false, canSubmitAxisScreenshot:false};
    for (const token of ["bad", undefined]) {
      const response = await get(token);
      assert.equal(response.status, 200);
      assert.equal(response.headers.get("cache-control"), "no-store");
      assert.deepEqual(await response.json(), anon);
    }
    const now = Math.floor(Date.now() / 1000);
    const claims = { sub:"site-admin-sub", email:"wrong@example.test", name:"Wrong", picture:"", iat:now, exp:now+60 };
    const mint = (payload, key = secret) => new SignJWT(payload).setProtectedHeader({ alg: "HS256" })
      .sign(new TextEncoder().encode(key));
    for (const token of [
      await mint({ ...claims, exp: now - 1 }),
      await mint({ ...claims, nbf: now + 30 }),
      await mint({ ...claims, exp: undefined }),
      await mint(claims, "different-local-test-key-alone-or-whomever"),
    ]) assert.deepEqual(await (await get(token)).json(), anon);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM auth_activity_daily").get().n, 0);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_google_accounts").get().n, 0);
    for (const [sub, admin, edit, upload] of [
      ["site-admin-sub", true, true, true],
      ["player-sub", false, false, true],
      ["legacy-mod-sub", false, true, true],
      ["regular-sub", false, false, false],
    ]) {
      const user = { sub, email:"fixture@example.test", name:"Fixture", picture:"" };
      const token = await encryptSession(user);
      const response = await get(token);
      assert.equal(response.headers.get("cache-control"), "no-store");
      assert.deepEqual(await response.json(), { user, isAdmin:admin, canEditAxisKda:edit, canSubmitAxisScreenshot:upload });
    }
    assert.deepEqual(db.prepare("SELECT COUNT(*) AS n,SUM(activities) AS active FROM auth_activity_daily").get(),
      Object.assign(Object.create(null), {n:3, active:3}), "only non-admin verified users enter auth analytics");
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_google_accounts").get().n, 4);
    assert.equal((await get(null, {method:"POST"})).status, 405);
    const options = await get(null, {method:"OPTIONS"});
    assert.equal(options.headers.get("allow"), "GET, HEAD, OPTIONS");
  } finally { await runtime?.stop(); db.close(); process.env.AUTH_SECRET = previous; }
});
