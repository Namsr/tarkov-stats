import assert from "node:assert/strict";
import { assertIndependentClientRoot } from "./fixtures/rust-ssr-assets.mjs";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedLeaderboardPageFixture } from "./fixtures/rust-leaderboard-page-snapshot.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("the selected Rust leaderboard serves its own localized document, module and published ranks", async t => {
  const directory = mkdtempSync(join(tmpdir(), "rust-leaderboard-ssr-"));
  const servers = [];
  t.after(async () => {
    const results = await Promise.allSettled(servers.map(server => server.stop()));
    const failed = results.find(result => result.status === "rejected");
    if (failed) throw failed.reason;
    removeClosedFixture(t, directory);
  });
  const assets = resolve(process.env.RUST_LEADERBOARD_UI_ASSETS || join(directory, "leaderboard-assets"));
  if (!process.env.RUST_LEADERBOARD_UI_ASSETS) {
    execFileSync(process.execPath, ["scripts/build-rust-leaderboard-client.mjs", assets],
      { timeout: 30000, stdio: "pipe" });
  }
  const browser = JSON.parse(readFileSync(join(assets, "manifest.json"), "utf8"));
  const settings = { ...seedLeaderboardPageFixture(directory), PATH:"", NODE_ENV:"test",
    RUST_LEADERBOARD_SSR_ENABLED:"true", RUST_LEADERBOARD_UI_ASSETS: assets,
    RUST_COMMUNITY_SSR_ENABLED:"false", RUST_ABOUT_SSR_ENABLED:"false",
    ARENA_UI_UPSTREAM:"web:3000", RUST_COHORT_BIN:join(directory,"not-installed"),
    BANS_SQLITE_PATH:join(directory,"bans.db"), ADMIN_ANALYTICS_SQLITE_PATH:join(directory,"analytics.db") };
  const start = async extra => {
    const server = await startRustBackend({ ...settings, ...extra });
    servers.push(server); return server;
  };
  const defaultRust = await start({ RUST_LEADERBOARD_SSR_ENABLED:"false" });
  assert.equal((await raw(defaultRust.base,"/leaderboard")).status,404);
  const native = await start({});
  const path = "/leaderboard?mode=arena&arenaMode=blastGang&arenaPeriod=before-pve";
  const page = await raw(native.base,path,{headers:{cookie:"lang=ru"}});
  assert.equal(page.status,200); assert.equal(page.headers["cache-control"],"no-store");
  const body = page.body.toString("utf8");
  assert.match(body, /<html[^>]+lang="ru"/);
  assert.match(body, /id="rust-leaderboard-client"/);
  assertIndependentClientRoot(body, "leaderboard");
  assert.ok(!body.includes("/_next/"));
  assert.ok(body.includes("returnTo=%2Fleaderboard%3Fmode%3Darena%26arenaMode%3DblastGang%26arenaPeriod%3Dbefore-pve"));
  const moduleUrl = `/_rust/client/leaderboard/${browser.hash}/leaderboard.js`;
  assert.ok(body.includes(moduleUrl));
  const moduleReply = await raw(native.base,moduleUrl);
  assert.equal(moduleReply.status,200);
  assert.equal(moduleReply.headers["cache-control"],"public, max-age=31536000, immutable");
  assert.deepEqual(moduleReply.body, readFileSync(join(assets,browser.hash,"leaderboard.js")));
  assert.equal((await raw(native.base,moduleUrl,{headers:{"if-none-match":moduleReply.headers.etag}})).status,304);
  assert.equal((await raw(native.base,moduleUrl.replace(browser.hash,"0".repeat(64)))).status,404);
  const head = await raw(native.base,path,{method:"HEAD"});
  assert.equal(head.status,200); assert.equal(head.body.length,0);
  assert.equal((await raw(native.base,"/leaderboard/?mode=arena")).headers.location,"/leaderboard?mode=arena");
  for (const period of ["before-pve","after-pve"]) {
    const reply = await fetch(native.base+`/api/leaderboard?mode=arena&arenaMode=blastGang&arenaPeriod=${period}`);
    assert.equal(reply.status,200);
    const {meta,top} = await reply.json();
    assert.equal(meta.arenaPeriod,period);
    assert.deepEqual(top.map(row=>row.nickname),[`Fixture arena ${period}`]);
  }
  assert.match(await startRejectedUi({ ...settings, LEADERBOARD_ENABLED:"false" }),/Leaderboard SSR requires the native leaderboard API/);
  const tampered = join(directory,"tampered");
  mkdirSync(join(tampered,browser.hash),{recursive:true});
  writeFileSync(join(tampered,"manifest.json"),JSON.stringify(browser));
  writeFileSync(join(tampered,browser.hash,"leaderboard.js"),Buffer.alloc(browser.bytes));
  assert.match(await startRejectedUi({ ...settings, RUST_LEADERBOARD_UI_ASSETS:tampered }),/Leaderboard browser asset checksum mismatch/);
});
