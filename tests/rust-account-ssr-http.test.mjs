import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pageAssets } from "./fixtures/rust-ssr-assets.mjs";
import test from "node:test";
import { raw,startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedAccountPageFixture } from "./fixtures/rust-account-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("the opt-in native account document contains no session data and safely loads private stats through Rust", {timeout:30000}, async t=>{
  const assets = pageAssets(t, "account");
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  const fixture = await seedAccountPageFixture(t);
  const settings = { ...fixture.env,RUST_ACCOUNT_UI_ASSETS:assets };
  const servers = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(servers.map(server => server.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { await fixture.close(); }
  });
  const start = async extra=>{
    const server = await startRustBackend({...settings,...extra});
    servers.push(server);
    return server;
  };
  const disabled = await start({RUST_ACCOUNT_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/profile")).status,404);
  const native = await start({});
  const modulePath = `/_rust/client/account/${browser.hash}/account.js`;
  const viewers = [
    {entry:null,cookie:"lang=ru"},
    ...fixture.pairs.map(entry=>({entry,cookie:"lang=ru; session="+fixture.session(entry.subject)})),
    {entry:null,cookie:"lang=ru; session="+fixture.session(fixture.pairs[0].subject,1)},
  ];
  for (const {entry,cookie} of viewers) {
    const page = await raw(native.base,"/profile?source=fixture",{headers:{cookie}});
    assert.equal(page.status,200);
    assert.equal(page.headers["cache-control"],"private, no-store");
    assert.equal(page.headers.vary,"Cookie, Accept-Language");
    const html = page.body.toString("utf8");
    assert.ok(html.includes('lang="ru"')&&html.includes('id="rust-account-client"'));
    assert.ok(html.includes(modulePath)&&!html.includes("/_next/"));
    for (const {subject,nickname} of fixture.pairs) {
      assert.ok(!html.includes(subject) && !html.includes(nickname));
    }
    assert.ok(!html.includes("fixture private note"));
    const pins = await raw(native.base,"/api/favorites?all=1",{headers:{cookie}});
    assert.equal(pins.headers["cache-control"],"no-store");
    assert.equal(pins.status,200);
    const listed = JSON.parse(pins.body);
    assert.equal(listed.authenticated, Boolean(entry));
    assert.deepEqual(listed.favorites.map(p=>p.aid),entry?[entry.aid]:[]);
    assert.deepEqual(listed.favorites.map(p=>p.note),entry?[entry.note]:[]);
    const auth = await raw(native.base,"/api/auth/me",{headers:{cookie}});
    assert.equal(auth.status,200);
    assert.equal(auth.headers["cache-control"],"no-store");
    const session = JSON.parse(auth.body);
    assert.equal(session.user?.sub ?? null,entry?.subject ?? null);
    assert.equal(session.isAdmin,entry?.isAdmin ?? false);
    if (entry) {
      const stats = await raw(native.base,"/api/favorites/stats",{headers:{cookie}});
      assert.equal(stats.status,200);
      assert.equal(stats.headers["cache-control"],"no-store");
      assert.deepEqual(JSON.parse(stats.body).favorites.map(p=>p.aid), [entry.aid]);
    }
  }
  const asset = await raw(native.base,modulePath);
  assert.equal(asset.status,200);
  assert.equal(asset.headers["cache-control"],"public, max-age=31536000, immutable");
  assert.deepEqual(asset.body,readFileSync(join(assets,browser.hash,"account.js")));
  assert.equal((await raw(native.base,modulePath,{headers:{"if-none-match":asset.headers.etag}})).status,304);
  const head = await raw(native.base,"/profile",{method:"HEAD"});
  assert.equal(head.status,200);
  assert.equal(head.body.length,0);
  assert.equal((await raw(native.base,"/profile/?source=fixture")).headers.location,"/profile?source=fixture");
  assert.match(await startRejectedUi({...settings,RUST_FAVORITE_STATS_API_ENABLED:"false"}),/Account SSR requires native sessions and favorites statistics/);
  assert.match(await startRejectedUi({...settings,AUTH_SECRET:""}),/Account SSR requires native sessions and favorites statistics/);
});
