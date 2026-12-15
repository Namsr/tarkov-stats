import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";
import { seedCommunityFixture } from "./fixtures/rust-community-snapshot.mjs";

test("native Community SSR follows the same feature gates and serves an immutable browser widget", async t => {
  const directory = mkdtempSync(join(tmpdir(), "rust-community-ssr-"));
  const servers = [];
  t.after(async () => {
    const stopped = await Promise.allSettled(servers.map(server => server.stop()));
    const failed = stopped.find(result => result.status === "rejected");
    if (failed) throw failed.reason;
    removeClosedFixture(t, directory);
  });
  const assets = join(directory, "widget");
  await promisify(execFile)(process.execPath, ["scripts/build-rust-community-client.mjs", assets],
    { timeout: 15_000 });
  seedCommunityFixture(directory);
  const browser = JSON.parse(readFileSync(join(assets, "manifest.json"), "utf8"));
  const dictionary = JSON.parse(readFileSync("lib/i18n/messages.json", "utf8"));
  const settings = {
    PATH: "", NODE_ENV: "production", RUST_COMMUNITY_SSR_ENABLED: "true",
    ARENA_UI_UPSTREAM: "web:3000", RUST_ABOUT_SSR_ENABLED: "false",
    RUST_COHORT_BIN: join(directory, "not-installed"), RUST_COMMUNITY_UI_ASSETS: assets,
    PROGRESSION_SQLITE_PATH: join(directory, "progress.db"), SQLITE_PATH: join(directory, "players.db"),
    REPORTS_SQLITE_PATH: join(directory, "reports.db"), BANS_SQLITE_PATH: join(directory, "bans.db"),
    ADMIN_ANALYTICS_SQLITE_PATH: join(directory, "analytics.db"),
    SEASONAL_CYCLE_ID: "fixture", SEASONAL_STARTS_AT: "2026-07-01", SEASONAL_ENDS_AT: "",
    SEASONAL_ENABLED: "true", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
    SEASONAL_COLLECTION_SOURCE: "operator",
    HELPER_COOKIE_SECRET: "strictly a synthetic community SSR fixture secret",
    COMMUNITY_HELPER_ENABLED: "true", COMMUNITY_REVIEW_ENABLED: "true",
  };
  const start = async extra => {
    const server = await startRustBackend({ ...settings, ...extra });
    servers.push(server);
    return server;
  };
  const disabled = await start({ RUST_COMMUNITY_SSR_ENABLED: "false" });
  assert.equal((await raw(disabled.base, "/community")).status, 404);
  const closed = await start({ COMMUNITY_HELPER_ENABLED: "false", COMMUNITY_REVIEW_ENABLED: "false",
    RUST_COMMUNITY_UI_ASSETS: join(directory, "not-installed") });
  const notice = await raw(closed.base, "/community");
  assert.equal(notice.status, 200);
  assert.match(notice.body.toString("utf8"), /class="coming-soon data-panel"/);
  assert.ok(!notice.body.toString("utf8").includes("community.js"));
  const missingSecret = await start({
    HELPER_COOKIE_SECRET: "short", RUST_COMMUNITY_UI_ASSETS: join(directory, "not-installed"),
  });
  const guest = await raw(missingSecret.base, "/community");
  assert.equal(guest.status, 200);
  assert.ok(!guest.body.toString("utf8").includes("community.js"));
  const open = await start({});
  const page = await raw(open.base, "/community?fixture=1", { headers: { cookie: "lang=ru" } });
  assert.equal(page.status, 200); assert.equal(page.headers["cache-control"], "no-store");
  const html = page.body.toString("utf8");
  assert.ok(html.includes(dictionary.ru["community.title"]));
  assert.match(html, /data-seasonal-helper="true"/);
  assert.match(html, /data-community-review="true"/);
  assert.ok(html.includes("returnTo=%2Fcommunity%3Ffixture%3D1"));
  assert.ok(!html.includes("/_next/"));
  const target = `/_rust/client/community/${browser.hash}/community.js`;
  assert.ok(html.includes(target));
  const browserModule = await raw(open.base, target);
  assert.equal(browserModule.status, 200);
  assert.equal(browserModule.headers["cache-control"], "public, max-age=31536000, immutable");
  assert.deepEqual(browserModule.body, readFileSync(join(assets, browser.hash, "community.js")));
  assert.equal((await raw(open.base, target, { headers: { "if-none-match": browserModule.headers.etag } })).status, 304);
  const head = await raw(open.base, "/community", { method: "HEAD" });
  assert.equal(head.status, 200); assert.equal(head.body.length, 0);
  assert.equal((await raw(open.base, "/community/?fixture=1")).headers.location, "/community?fixture=1");
  const helper = await raw(open.base, "/api/seasonal/helper/session", {method:"POST"});
  assert.equal(helper.status, 200);
  const cookie = helper.headers["set-cookie"][0].split(";")[0];
  const claim = await fetch(open.base + "/api/seasonal/helper/claim?limit=1", { method:"POST", headers:{cookie} });
  assert.equal(claim.status, 200);
  assert.deepEqual((await claim.json()).tasks, []);
  const review = await fetch(open.base + "/api/community/ban-reviews/claim", {
    method: "POST", headers: {cookie,"content-type":"application/json"},
    body: JSON.stringify({limit:1}),
  });
  assert.equal(review.status, 200); assert.deepEqual(await review.json(), {candidates:[]});
  const feed = await start({ SEASONAL_COLLECTION_SOURCE: "json_feed" });
  const readonly = (await raw(feed.base, "/community")).body.toString("utf8");
  assert.match(readonly, /data-seasonal-helper="false"/);
  assert.match(readonly, /data-community-review="true"/);
  assert.match(await startRejectedUi({ ...settings, RUST_COMMUNITY_UI_ASSETS: join(directory, "not-installed") }),
    /Community browser module is unavailable/);
  const tampered = join(directory, "tampered-widget");
  mkdirSync(join(tampered, browser.hash), { recursive: true });
  const bytes = readFileSync(join(assets, browser.hash, "community.js"));
  bytes[0] ^= 1;
  writeFileSync(join(tampered, "manifest.json"), JSON.stringify(browser));
  writeFileSync(join(tampered, browser.hash, "community.js"), bytes);
  assert.match(await startRejectedUi({ ...settings, RUST_COMMUNITY_UI_ASSETS: tampered }),
    /Community browser asset checksum mismatch/);
});
