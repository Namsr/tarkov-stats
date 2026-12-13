import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join,resolve } from "node:path";
import test from "node:test";
import { raw,startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedAdminPageFixture } from "./fixtures/rust-admin-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("the selected Rust admin document and module are available only to the same exact admin subject", {timeout:30000}, async t=>{
  const fixture = await seedAdminPageFixture();
  const assets = resolve(process.env.RUST_ADMIN_UI_ASSETS || "public/_rust/client/admin");
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  const settings = { ...fixture.env,RUST_ADMIN_UI_ASSETS:assets };
  const servers = [];
  t.after(async()=>{
    for (const server of servers) await server.stop();
    await fixture.close();
  });
  const start = async extra=>{
    const server = await startRustBackend({...settings,...extra});
    servers.push(server);
    return server;
  };
  const admin = "lang=ru; session="+fixture.session(fixture.pairs[0].subject);
  const moderator = "lang=ru; session="+fixture.session(fixture.pairs[1].subject);
  const disabled = await start({RUST_ADMIN_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/admin",{headers:{cookie:admin}})).status,404);
  const native = await start({});
  const modulePath = `/_rust/client/admin/${browser.hash}/admin.js`;
  function scoped(result) {
    assert.equal(result.headers["cache-control"],"private, no-store");
    assert.equal(result.headers["x-robots-tag"],"noindex, nofollow");
    assert.equal(result.headers.vary,"Cookie, Accept-Language");
  }
  for(const cookie of ["lang=ru",moderator]) {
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
  for (const name of ["support","showcase","health-signal"]) {
    assert.equal((await raw(native.base,"/api/admin/"+name,{headers:{cookie:admin}})).status,200,name);
  }
  assert.match(await startRejectedUi({...settings,RUST_ADMIN_BANS_API_ENABLED:"false"}),
    /Admin SSR requires configured native admin access and bans/);
  assert.match(await startRejectedUi({...settings,NODE_ENV:"production",AXIS_NATIVE_VIPS_LIBRARY:"",AXIS_NATIVE_ONNX_LIBRARY:""}),
    /Admin SSR requires the configured native AXIS moderation runtime/);
});
