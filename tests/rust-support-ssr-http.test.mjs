import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join,resolve } from "node:path";
import test from "node:test";
import { raw,startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedSupportPageFixture } from "./fixtures/rust-support-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("the selected Rust support page uses the exact existing admin gate without serializing payment data", {timeout:30000}, async t=>{
  const fixture = await seedSupportPageFixture();
  const assets = resolve(process.env.RUST_SUPPORT_UI_ASSETS || "public/_rust/client/support");
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  const settings = { ...fixture.env,RUST_SUPPORT_UI_ASSETS:assets };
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
  const disabled = await start({RUST_SUPPORT_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/support")).status,404);
  const native = await start({});
  const modulePath = `/_rust/client/support/${browser.hash}/support.js`;
  for (const entry of [null,...fixture.pairs]) {
    const cookie = entry ? "lang=ru; session="+fixture.session(entry.subject) : "lang=ru";
    const page = await raw(native.base,"/support?source=fixture",{headers:{cookie}});
    assert.equal(page.status,200);
    assert.equal(page.headers["cache-control"],"private, no-store");
    assert.equal(page.headers.vary,"Cookie, Accept-Language");
    const html = page.body.toString("utf8");
    assert.ok(html.includes('lang="ru"')&&html.includes('id="rust-support-client"'));
    assert.ok(html.includes(modulePath)&&!html.includes("/_next/"));
    assert.ok(html.includes('data-support-editor="'+String(Boolean(entry?.isAdmin))+'"'));
    assert.ok(html.includes('data-github-url="'+settings.RUST_SUPPORT_GITHUB_URL+'"'));
    assert.ok(html.includes('data-discord-url="'+settings.RUST_SUPPORT_DISCORD_URL+'"'));
    assert.ok(!html.includes("https://donate.example.invalid/no-payment"));
    assert.ok(!html.includes("No real payment information"));
    for (const member of fixture.pairs) assert.ok(!html.includes(member.subject));
  }
  const fixturePayment = await raw(native.base,"/api/support/payment");
  assert.equal(fixturePayment.status,200);
  assert.equal(JSON.parse(fixturePayment.body).donations[0].name,"Fixture support channel");
  const asset = await raw(native.base,modulePath);
  assert.equal(asset.status,200);
  assert.equal(asset.headers["cache-control"],"public, max-age=31536000, immutable");
  assert.deepEqual(asset.body,readFileSync(join(assets,browser.hash,"support.js")));
  assert.ok(!asset.body.includes("https://donate.example.invalid/no-payment"));
  assert.equal((await raw(native.base,modulePath,{headers:{"if-none-match":asset.headers.etag}})).status,304);
  const head = await raw(native.base,"/support",{method:"HEAD"});
  assert.equal(head.status,200);
  assert.equal(head.body.length,0);
  assert.equal((await raw(native.base,"/support/?from=fixture")).headers.location,"/support?from=fixture");
  await startRejectedUi({...settings,RUST_SUPPORT_DISCORD_URL:"https://example.invalid/project"}).then(logs=>{
    assert.match(logs,/Support SSR requires a valid public link in RUST_SUPPORT_DISCORD_URL/);
  });
});
