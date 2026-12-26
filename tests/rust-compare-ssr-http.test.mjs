import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { assertDocumentMessages, assertIndependentClientRoot, pageAssets } from "./fixtures/rust-ssr-assets.mjs";
import test from "node:test";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedComparePageFixture } from "./fixtures/rust-compare-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("opt-in Rust Compare serves both checked assets and the same-origin Rust profile and cohort APIs", {timeout:30000}, async t=>{
  const assets = pageAssets(t, "compare");
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  const fixture = await seedComparePageFixture(t);
  const settings = { ...fixture.env, RUST_COMPARE_UI_ASSETS:assets };
  const servers = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(servers.map(server => server.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { await fixture.close(); }
  });
  const start = async extra=>{
    const server = await startRustBackend({ ...settings, ...extra });
    servers.push(server); return server;
  };
  const disabled = await start({RUST_COMPARE_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/compare")).status,404);
  const native = await start({});
  const path = "/compare?mode=regular&aid=2100&vs=2101";
  const page = await raw(native.base,path,{headers:{cookie:"lang=ru"}});
  assert.equal(page.status,200);
  assert.equal(page.headers["cache-control"],"no-store");
  const html = page.body.toString("utf8");
  assert.match(html, /<html[^>]+lang="ru"/);
  assert.match(html, /id="rust-compare-client"/);
  assertIndependentClientRoot(html, "compare");
  assertDocumentMessages(html, "ru", "public");
  assert.ok(html.includes('data-seasonal-cycle-id=""'));
  assert.ok(!html.includes("/_next/"));
  const stem = `/_rust/client/compare/${browser.hash}/compare`;
  const stylesAt = html.indexOf('href="'+stem+'.css"');
  assert.ok(stylesAt >= 0 && stylesAt < html.indexOf("</head>"));
  assert.ok(html.includes(stem+".js"));
  for (const [ext,kind] of [["js","text/javascript"],["css","text/css"]]) {
    const target=stem+"."+ext;
    const asset=await raw(native.base,target);
    assert.equal(asset.status,200);
    assert.equal(asset.headers["content-type"],kind+"; charset=utf-8");
    assert.equal(asset.headers["cache-control"],"public, max-age=31536000, immutable");
    assert.deepEqual(asset.body,readFileSync(join(assets,browser.hash,"compare."+ext)));
    assert.equal((await raw(native.base,target,{headers:{"if-none-match":asset.headers.etag}})).status,304);
  }
  assert.equal((await raw(native.base,stem+".webp")).status,404);
  const heading = await raw(native.base,path,{method:"HEAD"});
  assert.equal(heading.status,200);
  assert.equal(heading.body.length,0);
  assert.equal((await raw(native.base,"/compare/?mode=regular")).headers.location,"/compare?mode=regular");
  for (const mode of ["regular","pve"]) for (const aid of fixture.ids) {
    const profile = await fetch(native.base+`/api/player/profile?mode=${mode}&aid=${aid}&cycle=persistent`);
    const data = await profile.json();
    assert.equal(profile.status,200,JSON.stringify(data));
    assert.deepEqual(data.identity,{aid,mode,cycleId:"persistent"});
    assert.equal(data.capture.status,"stored");
    const cohort = await fetch(native.base+`/api/average/cohort?mode=${mode}&aid=${aid}&cycle=persistent&statistic=median&period=all`);
    const comparison = await cohort.json();
    assert.equal(cohort.status,200,JSON.stringify(comparison));
    assert.equal(comparison.identity.mode,mode);
    assert.ok(comparison.n>=20, JSON.stringify({mode,aid,quality:comparison.quality,n:comparison.n}));
  }
  assert.match(await startRejectedUi({ ...settings, RUST_PERSISTENT_COHORT_API_ENABLED:"false" }),
    /Compare SSR requires native profile, cohort, risk and progression APIs/);
  const tampered = join(fixture.directory,"tampered");
  mkdirSync(join(tampered,browser.hash),{recursive:true});
  writeFileSync(join(tampered,"manifest.json"),JSON.stringify(browser));
  writeFileSync(join(tampered,browser.hash,"compare.js"),readFileSync(join(assets,browser.hash,"compare.js")));
  writeFileSync(join(tampered,browser.hash,"compare.css"),Buffer.alloc(browser.files["compare.css"].bytes));
  assert.match(await startRejectedUi({ ...settings, RUST_COMPARE_UI_ASSETS:tampered }),/Compare browser asset checksum mismatch/);
});
