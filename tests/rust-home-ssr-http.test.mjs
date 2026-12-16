import assert from "node:assert/strict";
import { cpSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { assertIndependentClientRoot, pageAssets } from "./fixtures/rust-ssr-assets.mjs";
import test from "node:test";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedHomePageFixture } from "./fixtures/rust-home-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("opt-in Rust Home serves localized initial HTML and a checked responsive bundle with native HTTP data", { timeout: 30000 }, async t=>{
  const assets = pageAssets(t, "home");
  const browser = JSON.parse(readFileSync(join(assets, "manifest.json"), "utf8"));
  const fixture = await seedHomePageFixture(t);
  const servers = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(servers.map(server => server.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { await fixture.close(); }
  });
  const settings = { ...fixture.env, RUST_HOME_UI_ASSETS: assets };
  const start = async extra=>{
    const server = await startRustBackend({ ...settings, ...extra });
    servers.push(server);
    return server;
  };
  const disabled = await start({ RUST_HOME_SSR_ENABLED: "false" });
  assert.equal((await raw(disabled.base, "/")).status, 404);
  const native = await start({});
  const stem = `/_rust/client/home/${browser.hash}/`;
  for (const lang of ["ru", "en"]) {
    const page = await raw(native.base, "/?source=test", { headers: { cookie: "lang="+lang } });
    assert.equal(page.status, 200);
    assert.equal(page.headers["cache-control"], "no-store");
    assert.equal(page.headers.vary, "Cookie, Accept-Language");
    const html = page.body.toString("utf8");
    assert.ok(html.includes('lang="'+lang+'"') && html.includes('id="rust-home-client"'));
    assertIndependentClientRoot(html, "home");
    const title = JSON.parse(readFileSync("lib/i18n/messages.json", "utf8"))[lang]["home.title"];
    assert.ok(html.includes(title), html.slice(0, 1200));
    assert.ok(html.includes(stem+"home.js"));
    assert.ok(html.split("</head>")[0].includes(stem+"home.css"));
    assert.ok(html.includes(stem+"hero-480.webp 480w") && html.includes(stem+"hero-1920.webp 1920w"));
    assert.ok(!html.includes("/_next/"));
  }
  for (const file of Object.keys(browser.files)) {
    const pathname = stem+file;
    const asset = await raw(native.base, pathname);
    assert.equal(asset.status, 200);
    assert.equal(asset.headers["cache-control"], "public, max-age=31536000, immutable");
    const type = file.endsWith(".js") ? "text/javascript; charset=utf-8" : file.endsWith(".css") ? "text/css; charset=utf-8" : "image/webp";
    assert.equal(asset.headers["content-type"], type);
    assert.deepEqual(asset.body, readFileSync(join(assets, browser.hash, file)));
    assert.equal((await raw(native.base, pathname, { headers: { "if-none-match": asset.headers.etag } })).status, 304);
  }
  assert.equal((await raw(native.base, stem+"unlisted.webp")).status, 404);
  assert.equal((await raw(native.base, stem.replace(browser.hash, "a".repeat(64))+"home.js")).status, 404);
  const head = await raw(native.base, "/", { method: "HEAD" });
  assert.equal(head.status, 200);
  assert.equal(head.body.length, 0);

  const get = async path=>{
    const r = await fetch(native.base+path);
    const data = await r.json();
    assert.equal(r.status, 200, JSON.stringify(data));
    return data;
  };
  assert.deepEqual((await get("/api/home/showcase")).aids, [2100]);
  assert.equal((await get("/api/home/coverage")).total, 1425);
  assert.equal((await get("/api/player/profile?mode=regular&aid=2100&allowStaleRisk=1")).viewModel.identity.nickname, "Fixture regular 2100");
  assert.ok((await get("/api/average/cohort?mode=regular&aid=2100&period=all&statistic=trimmed_mean")).n>=20);
  assert.ok((await get("/api/progression/timeline?mode=regular&aid=2100&cycle=persistent&view=home")).metrics);
  const ranks = await get("/api/leaderboard?mode=regular&sort=primary&dir=desc&limit=5");
  assert.ok(JSON.stringify(ranks).includes("Fixture regular"), JSON.stringify(ranks));

  assert.match(await startRejectedUi({ ...settings, HOME_COVERAGE_API_UPSTREAM: "web:3000" }),
    /Home SSR requires native profile, cohort, risk, progression, coverage and leaderboard APIs/);
  const tampered = join(fixture.directory, "tampered-home");
  cpSync(assets, tampered, { recursive: true });
  writeFileSync(join(tampered, browser.hash, "hero-480.webp"), Buffer.alloc(browser.files["hero-480.webp"].bytes));
  assert.match(await startRejectedUi({ ...settings, RUST_HOME_UI_ASSETS: tampered }), /Home browser asset checksum mismatch/);
});
