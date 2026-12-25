import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";

const shim = (name) => ({ shortCircuit: true, url: pathToFileURL(resolve(`tests/fixtures/${name}`)).href });

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "@/lib/auth/session") return shim("favorite-auth-session-shim.mjs");
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const directory = mkdtempSync(join(tmpdir(), "tarkov-favorites-route-"));
process.env.SQLITE_PATH = join(directory, "players.db");

const { getFavoritesStore } = await import("../lib/db.ts");
const { PATCH: patchFavorite } = await import("../app/api/favorites/route.ts");
const { NextRequest } = await import("next/server");

// The sub the session shim signs in as.
const SUB = "favorite-arena-test";
const store = await getFavoritesStore();
assert.ok(store);

let ip = 0;
const patch = (body) =>
  patchFavorite(new NextRequest("http://local/api/favorites", {
    method: "PATCH",
    headers: { "content-type": "application/json", "x-real-ip": `198.51.100.${ip += 1}` },
    body: JSON.stringify(body),
  }));

const mainAids = async () => (await store.list(SUB, null)).filter((f) => f.isMain).map((f) => f.aid);

test("setting the main flag succeeds for a favorite the caller owns", async () => {
  assert.equal(await store.add(SUB, 11, "Owned", null), "ok");
  assert.equal(await store.add(SUB, 22, "Also owned", null), "ok");

  const response = await patch({ aid: 11, main: true });
  assert.equal(response.status, 200);
  assert.deepEqual(await mainAids(), [11]);

  // Re-pinning the same AID writes the same value, so the route must not read a
  // zero row count as "no such favorite" there either.
  const again = await patch({ aid: 11, main: true });
  assert.equal(again.status, 200);
  assert.deepEqual(await mainAids(), [11]);

  const switched = await patch({ aid: 22, main: true });
  assert.equal(switched.status, 200);
  assert.deepEqual(await mainAids(), [22]);
});

test("setting the main flag is refused for an AID the caller does not own", async () => {
  assert.equal(await store.add(SUB, 33, "Owned for refusal", null), "ok");
  assert.equal((await patch({ aid: 33, main: true })).status, 200);
  assert.deepEqual(await mainAids(), [33]);
  // `useFavorites().setMain` paints the badge locally before the PATCH lands and
  // only rolls it back on a non-2xx answer, so a 200 for a mutation the store
  // never applied left the wrong main badge on screen until the next refresh.
  const response = await patch({ aid: 999_999, main: true });
  assert.deepEqual({ status: response.status, body: await response.json() }, { status: 404, body: { error: "Favorite not found" } });
  // The refused call must not have moved the flag off the caller's own favorite.
  assert.deepEqual(await mainAids(), [33]);
});

test("Rust favorites uses the existing SQLite rows and keeps authenticated reads and writes scoped to the owner", async () => {
  const { existsSync } = await import("node:fs");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { SignJWT } = await import("jose");
  const dbPath = process.env.SQLITE_PATH;
  const secret = "local-favorites-secret-0123456789-abcdefghijk";
  const runtime = await startRustBackend({ NODE_ENV: "production", AUTH_SECRET: secret, SQLITE_PATH: dbPath,
    TRUSTED_IP_HEADER: "x-real-ip" });
  const principal = async (sub) => new SignJWT({ sub, name:"Fixture" }).setProtectedHeader({ alg:"HS256" })
    .setExpirationTime("10m").sign(new TextEncoder().encode(secret));
  const owner = "native-favorites-owner";
  const other = "native-favorites-other";
  const alice = await principal(owner);
  const bob = await principal(other);
  let ip = 0;
  const base = runtime.base + "/api/favorites";
  const ask = (t, method = "GET", query = "", payload) => fetch(base + query, {
    method, redirect: "manual", headers: {
      "x-real-ip": "203.0.113." + (++ip), ...(t ? { cookie: "session=" + t } : {}),
      ...(payload ? { "content-type": "application/json" } : {}),
    }, body: payload ? JSON.stringify(payload) : undefined,
  });
  const result = async (res) => [res.status, await res.json()];
  try {
    assert.deepEqual(await result(await ask(null)), [200, { favorites:[], authenticated:false }]);
    assert.deepEqual(await result(await ask(null, "PATCH", "", { aid:734, main:true })),
      [401, { error:"Unauthorized" }]);
    assert.equal(await store.add(owner, 734, "FromNode", "old"), "ok");

    const listed = await ask(alice, "GET", "?all=1");
    assert.equal(listed.status, 200);
    assert.equal(listed.headers.get("cache-control"), "no-store");
    assert.deepEqual((await listed.json()).favorites, await store.list(owner, null));
    assert.deepEqual(await result(await ask(bob, "GET", "?all=1")), [200, { authenticated:true, favorites:[] }]);

    assert.deepEqual(await result(await ask(alice, "POST", "", { aid:735, mode:"seasonal", cycle:"winter-test",
      nickname:"  FromRust  ", note:"  draft  " })), [201, {ok:true}]);
    assert.deepEqual(await result(await ask(alice, "POST", "", { aid:735, mode:"arena" })),
      [200, {ok:true, already:true}]);
    assert.deepEqual(await result(await ask(alice, "GET", "?mode=seasonal")),
      [400, {error:"Invalid favorite identity"}]);
    const season = await ask(alice, "GET", "?mode=seasonal&cycle=winter-test");
    assert.deepEqual((await season.json()).favorites, await store.list(owner, {mode:"seasonal", cycleId:"winter-test"}));

    assert.deepEqual(await result(await ask(bob, "PATCH", "", { aid:734, main:true, note:"not mine" })),
      [404, {error:"Favorite not found"}]);
    assert.deepEqual(await result(await ask(bob, "DELETE", "?aid=734")), [200, {ok:true}]);
    assert.equal((await store.list(owner, null)).length, 2);
    assert.deepEqual(await result(await ask(alice, "PATCH", "", { aid:735, main:true, note:"x".repeat(200) })),
      [200, {ok:true}]);
    assert.deepEqual((await store.list(owner, null)).map((item) => [item.aid,item.isMain,item.note]),
      [[735,true,"x".repeat(120)], [734,false,"old"]]);
    assert.deepEqual(await result(await ask(alice, "PATCH", "", { aid:735, note:null })), [200, {ok:true}]);
    assert.equal((await store.list(owner, null))[0].note, null);
    assert.deepEqual(await result(await ask(alice, "DELETE", "?aid=735")), [200, {ok:true}]);
    assert.equal((await store.list(owner, null)).length, 1);

    // From both runtimes the ceiling is per account and an existing favorite
    // remains idempotent even at the ceiling.
    for (let aid = 1000; aid < 1048; aid++) assert.equal(await store.add(owner, aid, null, null), "ok");
    const racing = await Promise.all([1048, 1049].map((aid) => ask(alice, "POST", "", { aid })));
    assert.deepEqual(racing.map(({status}) => status).sort((a,b) => a-b), [201,409]);
    assert.equal((await store.list(owner, null)).length, 50);
    assert.deepEqual(await result(await ask(alice, "POST", "", { aid:734 })), [200, {ok:true, already:true}]);
    assert.deepEqual(await result(await ask(alice, "POST", "", { aid:1050 })), [409, {error:"limit"}]);
    assert.deepEqual(await result(await ask(bob, "POST", "", { aid:1050 })), [201, {ok:true}]);
    assert.deepEqual((await store.list(other, null)).map(({aid}) => aid), [1050]);

    const options = await ask(null, "OPTIONS");
    assert.equal(options.headers.get("allow"), "DELETE, GET, HEAD, OPTIONS, PATCH, POST");
    const trailing = await ask(null, "GET", "/?all=1");
    assert.equal(trailing.status, 308);
    assert.equal(trailing.headers.get("location"), "/api/favorites?all=1");
  } finally { await runtime.stop(); }

  const missing = join(directory, "native-favorites-absent.db");
  const noStorage = await startRustBackend({ NODE_ENV:"production", AUTH_SECRET:secret, SQLITE_PATH:missing });
  try {
    const response = await fetch(noStorage.base + "/api/favorites?all=1", { headers:{cookie:"session=" + alice} });
    assert.deepEqual(await result(response), [503, {error:"Storage unavailable"}]);
    assert.equal(existsSync(missing), false);
  } finally { await noStorage.stop(); }
});
