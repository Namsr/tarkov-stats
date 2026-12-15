import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pageAssets } from "./fixtures/rust-ssr-assets.mjs";
import test from "node:test";
import { raw,startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedAdminPageFixture } from "./fixtures/rust-admin-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("the selected Rust admin document and module are available only to the same exact admin subject", {timeout:30000}, async t=>{
  const assets = pageAssets(t, "admin");
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  const fixture = await seedAdminPageFixture(t);
  const settings = { ...fixture.env,RUST_ADMIN_UI_ASSETS:assets };
  const servers = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(servers.map(server => server.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { await fixture.close(); }
  });
  // Only a debug test process may mount read tabs without the OCR runtime.
  // Keep the rejection checks below on the normal (release) server.
  const fixtureBin = resolve("rust/backend/target/debug", process.platform === "win32" ? "tarkov-backend.exe" : "tarkov-backend");
  const start = async extra=>{
    const server = await startRustBackend({...settings,...extra}, fixtureBin);
    servers.push(server);
    return server;
  };
  const admin = "lang=ru; session="+fixture.session(fixture.pairs[0].subject);
  const axisOnly = "lang=ru; session="+fixture.session(fixture.pairs[1].subject);
  const disabled = await start({RUST_ADMIN_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/admin",{headers:{cookie:admin}})).status,404);
  const native = await start({});
  const modulePath = `/_rust/client/admin/${browser.hash}/admin.js`;
  function scoped(result) {
    assert.equal(result.headers["cache-control"],"private, no-store");
    assert.equal(result.headers["x-robots-tag"],"noindex, nofollow");
    assert.equal(result.headers.vary,"Cookie, Accept-Language");
  }
  for(const cookie of ["lang=ru",axisOnly]) {
    const page = await raw(native.base,"/admin?tab=showcase",{headers:{cookie}});
    scoped(page);
    assert.equal(page.status,404);
    assert.ok(!page.body.includes(modulePath));
    const asset = await raw(native.base,modulePath,{headers:{cookie}});
    scoped(asset);
    assert.equal(asset.status,404);
  }
  const page = await raw(native.base,"/admin?tab=support",{headers:{cookie:admin}});
  scoped(page);
  assert.equal(page.status,200);
  const html = page.body.toString("utf8");
  assert.ok(html.includes('lang="ru"')&&html.includes('id="rust-admin-client"'));
  assert.ok(html.includes(modulePath)&&!html.includes("/_next/"));
  for (const {subject,nickname} of fixture.pairs) assert.ok(!html.includes(subject) && !html.includes(nickname));
  const head = await raw(native.base,"/admin",{method:"HEAD",headers:{cookie:admin}});
  scoped(head);
  assert.equal(head.status,200);
  assert.equal(head.body.length,0);
  const asset = await raw(native.base,modulePath,{headers:{cookie:admin}});
  scoped(asset);
  assert.equal(asset.status,200);
  assert.deepEqual(asset.body,readFileSync(join(assets,browser.hash,"admin.js")));
  assert.ok(asset.headers.etag);
  const etag = asset.headers.etag;
  const fresh = await raw(native.base,modulePath,{headers:{cookie:admin,"if-none-match":etag}});
  scoped(fresh);
  assert.equal(fresh.status,304);
  assert.equal(fresh.body.length,0);
  for (const cookie of ["lang=ru",axisOnly]) {
    const recheck = await raw(native.base,modulePath,{method:"HEAD",headers:{cookie,"if-none-match":etag}});
    scoped(recheck);
    assert.equal(recheck.status,404);
    assert.equal(recheck.headers.etag,undefined);
    assert.equal(recheck.body.length,0);
  }
  for (const name of ["support","showcase","health-signal"]) {
    assert.equal((await raw(native.base,"/api/admin/"+name,{headers:{cookie:admin}})).status,200,name);
  }
  assert.match(await startRejectedUi({...settings,RUST_ADMIN_BANS_API_ENABLED:"false"}),
    /Admin SSR requires configured native admin access and bans/);
  assert.match(await startRejectedUi({...settings,NODE_ENV:"production",AXIS_NATIVE_VIPS_LIBRARY:"",AXIS_NATIVE_ONNX_LIBRARY:""}),
    /Admin SSR requires the configured native AXIS moderation runtime/);
});
