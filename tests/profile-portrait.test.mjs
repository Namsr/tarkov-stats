import assert from "node:assert/strict";
import { createServer } from "node:http";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";
import { profilePortraitUrl } from "../lib/profile-portrait.ts";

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

const { cachedPortraitImage, PortraitCooldownError, resetPortraitImageCacheForTests } = await import("../lib/portrait-image-cache.ts");
const { GET } = await import("../app/api/player/portrait/route.ts");
const { NextRequest } = await import("next/server");
const customization = {
  head: "68fb88b9d4b0e9617502c1c4", body: "5cc0858d14c02e000c6bea66",
  feet: "5cc085bb14c02e000e67a5c5", hands: "5cc0876314c02e000c6bea6b",
};
const equipment = { Id: "root", Items: [{ _id: "helmet", _tpl: "5b432d215acfc4771e1c6624", parentId: "root", slotId: "Headwear" }] };
const imageBytes = Uint8Array.from([82, 73, 70, 70, 0, 255, 128, 0, 87, 69, 66, 80]);
const profile = (aid) => ({ aid, customization, equipment, info: { nickname: "Player" }, pmcStats: {} });
const request = (query) => GET(new NextRequest(`http://localhost/api/player/portrait?${query}`));

test("portrait render carries the character and equipment, excluding unrelated profile data", () => {
  const url = new URL(profilePortraitUrl(profile(42), 42));
  assert.equal(url.origin, "https://imagemagic.tarkov.dev");
  assert.equal(url.pathname, "/player/42.webp");
  assert.deepEqual(JSON.parse(url.searchParams.get("data")), { aid: 42, customization, equipment });
  assert.equal(profilePortraitUrl(profile(43), 42), null);
  for (const value of [null, {}, { ...profile(42), customization: {} }, { ...profile(42), equipment: [] }]) {
    assert.equal(profilePortraitUrl(value, 42), null);
  }
  const arena = new URL(profilePortraitUrl({ ...profile(42), customization: { upperSuitId: "arena-suit" } }, 42));
  assert.equal(JSON.parse(arena.searchParams.get("data")).customization.head, "5cc084dd14c02e000b0550a3");
});

test("portrait route isolates and caches modes, validates cycles, and handles upstream failure", async (t) => {
  resetPortraitImageCacheForTests();
  let now = Date.now();
  t.mock.method(Date, "now", () => now);
  const calls = [];
  const renders = [];
  t.mock.method(globalThis, "fetch", async (url, init) => {
    const parsed = new URL(url);
    assert.equal(new Headers(init.headers).get("User-Agent"), "tarkovstats.ru");
    if (parsed.hostname === "imagemagic.tarkov.dev") {
      renders.push(parsed.pathname);
      const rendered = Number(parsed.pathname.match(/(\d+)\.webp$/)[1]);
      const attempt = renders.filter((path) => path === parsed.pathname).length;
      assert.equal(init.cache, "no-store", "only complete images may enter our result cache");
      if (attempt === 1) {
        if (rendered === 95) return new Response("render failed", { status: 500 });
        if (rendered === 96) throw new Error("renderer offline");
        if (rendered === 97) return new Response(new ReadableStream({
          start(controller) { controller.error(new TypeError("image body connection reset")); },
        }), { headers: { "Content-Type": "image/webp" } });
        if (rendered === 98) return new Response("<html>upstream error</html>", { headers: { "Content-Type": "text/html" } });
        if (rendered === 99) return new Response(null, { headers: { "Content-Type": "image/webp" } });
      }
      return new Response(imageBytes, { headers: { "Content-Type": "image/webp" } });
    }
    const aid = Number(parsed.pathname.match(/(\d+)\.json$/)[1]);
    calls.push(String(url));
    if (aid === 91) return new Response(null, { status: 404 });
    if (aid === 92) throw new Error("offline");
    if (aid === 93) return Response.json({ ...profile(aid), aid: 999 });
    return Response.json(profile(aid));
  });
  const env = {
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "portrait-test", SEASONAL_STARTS_AT: "2026-01-01",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "true",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
  };
  const previous = Object.fromEntries(Object.keys(env).map((key) => [key, process.env[key]]));
  Object.assign(process.env, env);
  t.after(() => {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key]; else process.env[key] = value;
    }
  });
  for (const query of ["aid=-1&mode=regular", "aid=42&mode=invalid", "mode=regular"]) {
    assert.equal((await request(query)).status, 400);
  }
  // A rollout or cycle mismatch is not a stable answer, so it must not be
  // cacheable: it flips when the cycle window opens or SEASONAL_ENABLED changes.
  const rolloutMiss = await request("aid=42&mode=seasonal&cycle=old");
  assert.equal(rolloutMiss.status, 404);
  assert.match(rolloutMiss.headers.get("cache-control"), /no-store/);
  assert.equal(calls.length, 0);
  for (const mode of ["regular", "pve", "arena", "seasonal"]) {
    const response = await request(`aid=42&mode=${mode}&cycle=portrait-test`);
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("location"), null, "the browser must receive the image, not another render request");
    assert.equal(response.headers.get("content-type"), "image/webp");
    assert.equal(response.headers.get("x-content-type-options"), "nosniff");
    assert.deepEqual(new Uint8Array(await response.arrayBuffer()), imageBytes);
    assert.match(response.headers.get("cache-control"), /max-age=300/);
  }
  assert.deepEqual(calls, ["profile", "pve", "arena", "pvp-season"].map((path) => `https://players.tarkov.dev/${path}/42.json`));
  const cached = await request("aid=42&mode=pve");
  assert.equal(cached.status, 200);
  assert.deepEqual(new Uint8Array(await cached.arrayBuffer()), imageBytes);
  assert.equal(calls.length, 4, "cached portraits must not refetch the profile");
  assert.deepEqual(renders, ["/player/42.webp"], "the image bytes must be cached too");

  for (const [aid, failure] of [[95, "HTTP 500"], [96, "network failure"], [97, "body read failure"], [98, "HTML response"], [99, "empty image"]]) {
    await t.test(`${failure} cools down without a cached missing portrait and recovers`, async () => {
      const fallback = await request(`aid=${aid}&mode=regular`);
      assert.equal(fallback.status, 503);
      assert.equal(fallback.headers.get("location"), null);
      assert.equal(fallback.headers.get("retry-after"), "30");
      assert.equal((await request(`aid=${aid}&mode=regular`)).status, 503);
      assert.equal(renders.filter((path) => path === `/player/${aid}.webp`).length, 1);
      now += 30_001;
      assert.match(fallback.headers.get("cache-control"), /no-store/);

      for (let attempt = 0; attempt < 2; attempt += 1) {
        const recovered = await request(`aid=${aid}&mode=regular`);
        assert.equal(recovered.status, 200);
        assert.equal(recovered.headers.get("content-type"), "image/webp");
        assert.deepEqual(new Uint8Array(await recovered.arrayBuffer()), imageBytes);
      }
      assert.equal(renders.filter((path) => path === `/player/${aid}.webp`).length, 2, "retry the failure, then reuse the complete image");
    });
  }
  // A missing portrait is a stable answer, so the 404 is cacheable. An upstream
  // failure must not be, or a Cloudflare blip would stick for the whole max-age.
  for (const [aid, status, cacheable] of [[91, 404, true], [92, 502, false], [93, 404, true]]) {
    const response = await request(`aid=${aid}&mode=regular`);
    assert.equal(response.status, status);
    const cacheControl = response.headers.get("cache-control");
    assert.equal(cacheControl.includes("no-store"), !cacheable, `aid=${aid}`);
    if (cacheable) assert.match(cacheControl, /max-age=300/);
    assert.equal(response.headers.get("location"), null);
  }
});


test("portrait cache shares in-flight image work and isolates exact equipment URLs", async (t) => {
  resetPortraitImageCacheForTests();
  let calls = 0;
  let finish;
  const gate = new Promise((resolve) => { finish = resolve; });
  const load = async () => { calls++; await gate; return "image"; };
  const waiting = Array.from({ length: 8 }, () => cachedPortraitImage("https://renderer/a?data=equipment-one", load));
  await new Promise(setImmediate);
  assert.equal(calls, 1);
  finish();
  assert.deepEqual(await Promise.all(waiting), Array.from({ length: 8 }, () => ({ image: "image", stale: false })));
  assert.deepEqual(await cachedPortraitImage("https://renderer/a?data=equipment-two", async () => "other"), { image: "other", stale: false });
  assert.deepEqual(await cachedPortraitImage("https://renderer/a?data=equipment-one", async () => assert.fail("fresh image refetched")), { image: "image", stale: false });
  t.after(resetPortraitImageCacheForTests);
});

test("portrait retry retains only exact last-good bytes, expires cooldown and bounds stale age", async (t) => {
  resetPortraitImageCacheForTests();
  t.after(resetPortraitImageCacheForTests);
  let now = Date.now();
  t.mock.method(Date, "now", () => now);
  const url = "https://renderer/stale?data=one";
  assert.deepEqual(await cachedPortraitImage(url, async () => "good"), { image: "good", stale: false });
  now += 10 * 60_000 + 1;
  assert.deepEqual(await cachedPortraitImage(url, async () => { throw new Error("503"); }), { image: "good", stale: true });
  assert.deepEqual(await cachedPortraitImage(url, async () => assert.fail("cooldown must skip upstream")), { image: "good", stale: true });
  await assert.rejects(cachedPortraitImage(url + "different-cycle-equipment", async () => { throw new Error("503"); }), /503/);
  await assert.rejects(cachedPortraitImage(url + "different-cycle-equipment", async () => assert.fail("negative cooldown refetched")), PortraitCooldownError);
  await new Promise(setImmediate);
  now += 30_001;
  assert.deepEqual(await cachedPortraitImage(url, async () => "new"), { image: "good", stale: true });
  await new Promise(setImmediate);
  assert.deepEqual(await cachedPortraitImage(url, async () => assert.fail("fresh retry refetched")), { image: "new", stale: false });
  now += 60 * 60_000 + 1;
  await assert.rejects(cachedPortraitImage(url, async () => { throw new Error("still offline"); }), /still offline/);
});

test("portrait cache evicts old identities and does not retain oversized images", async () => {
  resetPortraitImageCacheForTests();
  try {
    for (let i = 0; i < 140; i++) await cachedPortraitImage("https://renderer/" + i, async () => "image");
    let retried = false;
    await cachedPortraitImage("https://renderer/0", async () => { retried = true; return "fresh"; });
    assert.equal(retried, true);
    let loads = 0;
    for (let i = 0; i < 2; i++) await cachedPortraitImage("https://renderer/large", async () => { loads++; return "x".repeat(2 * 1024 * 1024 + 1); });
    assert.equal(loads, 2);
  } finally { resetPortraitImageCacheForTests(); }
});


test("stale portraits stay visible during one unresolved renderer refresh", async (t) => {
  resetPortraitImageCacheForTests();
  t.after(resetPortraitImageCacheForTests);
  let now = Date.now();
  t.mock.method(Date, "now", () => now);
  const url = "https://renderer/stale-while-refresh";
  await cachedPortraitImage(url, async () => "good");
  now += 10 * 60_000 + 1;
  let finish;
  let loads = 0;
  const gate = new Promise((resolve) => { finish = resolve; });
  const refresh = async () => { loads++; await gate; return "new"; };
  const results = await Promise.all(Array.from({ length: 8 }, () => cachedPortraitImage(url, refresh)));
  assert.ok(results.every((result) => result.image === "good" && result.stale));
  assert.equal(loads, 1, "stale calls must resolve before releasing the renderer gate");
  finish();
  await new Promise(setImmediate);
  assert.deepEqual(await cachedPortraitImage(url, async () => assert.fail("refetched fresh portrait")), { image: "new", stale: false });
});

// Execute the real component with a small hook/JSX harness, without a DOM library.
async function portraitHarness() {
  const { readFile } = await import("node:fs/promises");
  const { createRequire } = await import("node:module");
  const ts = createRequire(import.meta.url)("typescript");
  const source = await readFile("components/ProfilePortrait.tsx", "utf8");
  const compiled = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const states = [];
  let cursor = 0;
  let dependencies;
  let cleanup;
  const react = {
    useState(initial) {
      const index = cursor++;
      if (states[index] === undefined) states[index] = initial;
      return [states[index], (update) => { states[index] = typeof update === "function" ? update(states[index]) : update; }];
    },
    useEffect(effect, next) {
      if (dependencies && next.every((value, index) => value === dependencies[index])) return;
      cleanup?.();
      dependencies = next;
      cleanup = effect();
    },
  };
  const jsx = (type, props, key) => ({ type, props, key });
  const componentModule = { exports: {} };
  const require = (name) => {
    if (name === "react") return react;
    if (name === "react/jsx-runtime") return { jsx, jsxs: jsx };
    if (name === "next/image") return { default: "img" };
    if (name === "@/lib/i18n/context") return { useI18n: () => ({ t: (key) => key }) };
    throw new Error(`Unexpected import: ${name}`);
  };
  new Function("require", "module", "exports", compiled)(require, componentModule, componentModule.exports);
  return {
    render() {
      cursor = 0;
      const node = componentModule.exports.default({ aid: 42, mode: "seasonal", cycleId: "portrait-test", nickname: "Player" });
      return { node, image: node.props.children.find((child) => child?.type === "img") };
    },
    unmount() { cleanup?.(); },
  };
}

test("portrait retries after 30 and 60 seconds, stops after recovery or two failures, and cleans up on unmount", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const recovered = await portraitHarness();
  let view = recovered.render();
  const url = view.image.props.src;
  view.image.props.onError();
  assert.equal(recovered.render().image, undefined);
  t.mock.timers.tick(29_999);
  assert.equal(recovered.render().image, undefined);
  t.mock.timers.tick(1);
  view = recovered.render();
  assert.equal(view.image.key, 1);
  assert.equal(view.image.props.src, url, "retry preserves the mode and cycle");
  view.image.props.onLoad();
  assert.equal(recovered.render().image.props["data-loaded"], true);
  t.mock.timers.tick(120_000);
  assert.equal(recovered.render().image.key, 1, "a successful image must not reload");
  recovered.unmount();

  const failed = await portraitHarness();
  for (const delay of [30_000, 60_000]) {
    failed.render().image.props.onError();
    failed.render();
    t.mock.timers.tick(delay);
  }
  view = failed.render();
  assert.equal(view.image.key, 2);
  view.image.props.onError();
  assert.equal(failed.render().node.props["aria-label"], "profile.portraitUnavailable");
  t.mock.timers.tick(300_000);
  assert.equal(failed.render().image, undefined, "a long outage must not cause unlimited retries");
  failed.unmount();

  const removed = await portraitHarness();
  removed.render().image.props.onError();
  removed.render();
  removed.unmount();
  t.mock.timers.tick(300_000);
  assert.equal(removed.render().image, undefined, "unmounted images must cancel their retry timer");
});

const gear = { head: "68fb88b9d4b0e9617502c1c4", body: "5cc0858d14c02e000c6bea66",
  feet: "5cc085bb14c02e000e67a5c5", hands: "5cc0876314c02e000c6bea6b" };
const rustEquipment = { Id: "root", Items: [{ _id: "helmet", slotId: "Headwear" }] };
const webp = Buffer.from([82, 73, 70, 70, 0, 255, 128, 0, 87, 69, 66, 80]);
const rustProfile = (aid, mode) => ({ aid, customization: mode === "arena" ? { upperSuitId: "arena-suit" } : gear,
  equipment: rustEquipment, info: { nickname: "Not sent to renderer" } });

test("standalone Axum portrait serves renderer bytes, keeps mode boundaries and preserves cache/error semantics", async () => {
  const calls = [];
  const server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    calls.push({ path: url.pathname, data: url.searchParams.get("data"), agent: req.headers["user-agent"] });
    const [mode, file] = url.pathname.slice(1).split("/");
    const aid = Number(file.split(".")[0]);
    if (mode === "player") {
      if (aid === 95) return res.writeHead(500).end();
      if (aid === 96) return res.writeHead(200, { "content-type": "text/html" }).end("oops");
      if (aid === 97) return res.writeHead(200, { "content-type": "image/webp" }).end();
      if (aid === 98) {
        res.writeHead(200, { "content-type": "image/webp", "content-length": 9 * 1024 * 1024 });
        return res.end();
      }
      if (aid === 99) {
        res.writeHead(200, { "content-type": "image/webp" });
        res.write(webp);
        return res.destroy();
      }
      if (aid === 100) await sleep(50);
      return res.writeHead(200, { "content-type": "image/webp;charset=binary" }).end(webp);
    }
    if (aid === 91) return res.writeHead(404).end();
    if (aid === 92) return res.writeHead(403).end();
    if (aid === 93) return res.end(JSON.stringify(rustProfile(999, mode)));
    if (aid === 94) return res.end("{ broken");
    if (aid === 100) await sleep(50);
    return res.end(JSON.stringify(rustProfile(aid, mode)));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const upstream = "http://127.0.0.1:" + server.address().port;
  const backend = await startRustBackend({
    RUST_PORTRAIT_TEST_ORIGIN: upstream,
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: "portrait-test", SEASONAL_STARTS_AT: "2020-01-01",
    SEASONAL_COLLECTION_SOURCE: "json_feed", SEASONAL_ENDS_AT: "", SEASONAL_UPSTREAM_FIXTURE_CONFIRMED: "true",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/{mode}/{aid}.json",
    SEASONAL_PROFILE_UPDATED_URL: "https://players.tarkov.dev/pvp-season/updated.json",
    SEASONAL_PROFILE_INDEX_URL: "https://players.tarkov.dev/pvp-season/index.json",
    TRUSTED_IP_HEADER: "x-real-ip",
  }).catch((error) => { server.close(); throw error; });
  const base = backend.base + "/api/player/portrait";
  const request = (query, init) => fetch(base + "?" + query, init);
  try {
    for (const query of ["aid=-1&mode=regular", "mode=regular", "aid=42&mode=invalid"]) {
      const bad = await request(query);
      assert.equal(bad.status, 400);
      assert.equal(bad.headers.get("cache-control"), "no-store");
    }
    const archived = await request("aid=42&mode=seasonal&cycle=archive");
    assert.equal(archived.status, 404);
    assert.equal(archived.headers.get("cache-control"), "no-store");
    assert.deepEqual(calls, []);

    const inputs = [
      ["regular", "profile"], ["pve", "pve"], ["arena", "arena"], ["seasonal", "pvp-season"],
    ];
    for (const [mode, upstreamMode] of inputs) {
      const ok = await request("aid=42&mode=" + mode + "&cycle=portrait-test");
      assert.equal(ok.status, 200);
      assert.equal(ok.headers.get("cache-control"), "public, max-age=300, s-maxage=300");
      assert.equal(ok.headers.get("content-type"), "image/webp");
      assert.equal(ok.headers.get("x-content-type-options"), "nosniff");
      assert.equal(ok.headers.get("location"), null);
      assert.deepEqual(Buffer.from(await ok.arrayBuffer()), webp);
      assert.equal(calls.findLast((call) => call.data === null).path, "/" + upstreamMode + "/42.json");
    }
    assert.ok(calls.every(({ agent }) => agent === "tarkovstats.ru"));
    assert.deepEqual(calls.filter(({ data }) => data).map(({ data }) => JSON.parse(data)),
      ["profile", "arena"].map((mode) => JSON.parse(new URL(profilePortraitUrl(rustProfile(42, mode), 42)).searchParams.get("data"))));
    const beforeHead = calls.length;
    const head = await request("aid=42&mode=pve", { method: "HEAD" });
    assert.equal(head.status, 200);
    assert.equal((await head.arrayBuffer()).byteLength, 0);
    assert.equal(calls.length, beforeHead);
    const options = await request("aid=42&mode=pve", { method: "OPTIONS" });
    assert.equal(options.status, 204);
    assert.equal(options.headers.get("allow"), "GET, HEAD, OPTIONS");
    assert.equal((await request("aid=42&mode=pve", { method: "POST" })).status, 405);
    const redirect = await fetch(base + "/?aid=42&mode=pve", { redirect: "manual" });
    assert.equal(redirect.status, 308);
    assert.equal(redirect.headers.get("location"), "/api/player/portrait?aid=42&mode=pve");

    for (const aid of [91, 93]) {
      const missing = await request("aid=" + aid + "&mode=regular");
      assert.equal(missing.status, 404);
      assert.match(missing.headers.get("cache-control"), /max-age=300/);
    }
    for (const aid of [92, 94]) {
      const failed = await request("aid=" + aid + "&mode=regular");
      assert.equal(failed.status, 502);
      assert.equal(failed.headers.get("x-upstream-status"), aid === 92 ? "403" : null);
      assert.equal(failed.headers.get("cache-control"), "no-store");
    }
    for (const aid of [95, 96, 97, 98, 99]) {
      for (let count = 0; count < 2; count++) {
        const failed = await request("aid=" + aid + "&mode=regular");
        assert.equal(failed.status, 503);
        assert.equal(failed.headers.get("retry-after"), "30");
        assert.equal(failed.headers.get("cache-control"), "no-store");
      }
      assert.equal(calls.filter(({ path }) => path === "/player/" + aid + ".webp").length, 1);
    }
    const burst = await Promise.all(Array.from({ length: 10 }, () => request("aid=100&mode=regular", {
      headers: { "x-real-ip": "198.51.100.1" },
    })));
    assert.ok(burst.every(({ status }) => status === 200));
    for (const suffix of ["/profile/100.json", "/player/100.webp"]) {
      assert.equal(calls.filter(({ path }) => path === suffix).length, 1);
    }
    for (let i = 0; i < 21; i++) {
      const response = await request("aid=42&mode=regular", {
        headers: { "x-real-ip": "198.51.100.1", "x-forwarded-for": "192.0.2." + i },
      });
      assert.equal(response.status, i === 20 ? 429 : 200);
    }
    assert.equal((await request("aid=42&mode=regular", { headers: { "x-real-ip": "198.51.100.2" } })).status, 200);
  } finally {
    await backend.stop();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
});
