import assert from "node:assert/strict";
import { assertDocumentMessages, assertIndependentClientRoot } from "./fixtures/rust-ssr-assets.mjs";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedLeaderboardPageFixture } from "./fixtures/rust-leaderboard-page-snapshot.mjs";
import { createArenaSeasonalFixture } from "./fixtures/rust-arena-seasonal-data.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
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
  assertDocumentMessages(body, "ru", "leaderboard");
  const english = await raw(native.base,path,{headers:{cookie:"lang=en"}});
  assert.equal(english.status,200);
  assertDocumentMessages(english.body.toString("utf8"), "en", "leaderboard");
  assert.ok(!body.includes("/_next/"));
  assert.ok(body.includes("returnTo=%2Fleaderboard%3Fmode%3Darena%26arenaMode%3DblastGang%26arenaPeriod%3Dbefore-pve"));
  const navLinks = [...body.matchAll(/<a\b[^>]*>/g)].map(([tag]) => tag).filter(tag => /\bclass="tactical-nav-link"/.test(tag));
  const linksTo = href => navLinks.filter(tag => tag.includes(`href="${href}"`));
  assert.ok(linksTo("/leaderboard").length > 0 && linksTo("/leaderboard").every(tag => tag.includes('aria-current="page"')), JSON.stringify(navLinks));
  assert.ok(linksTo("/population").length > 0 && linksTo("/population").every(tag => !tag.includes('aria-current="page"')), JSON.stringify(navLinks));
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
  await t.test("standalone leaderboard loads a published player's stored card without preview overrides", async t => {
    const pathKeys = ["SQLITE_PATH","BANS_SQLITE_PATH","PROGRESSION_SQLITE_PATH","ADMIN_ANALYTICS_SQLITE_PATH",
      "REPORTS_SQLITE_PATH","AVERAGE_PUBLICATION_SQLITE_PATH"];
    const previous = pathKeys.map(key => process.env[key]);
    t.after(() => pathKeys.forEach((key,i) => {
      if (previous[i] === undefined) delete process.env[key]; else process.env[key] = previous[i];
    }));
    const fixture = await createArenaSeasonalFixture("native-board-card-");
    const instances = [];
    const startSite = async env => {
      const instance = await startRustBackend({...settings,...env});
      instances.push(instance);
      return instance;
    };
    try {
      // The published row is in settings.LEADERBOARD_SQLITE_PATH. Provide independent
      // stored player data, so a table-row fallback cannot satisfy the card assertion.
      fixture.seasonalDb.prepare(`INSERT INTO progression_snapshots
        (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,stats_json,achievements)
        VALUES ('regular','persistent',512,1,1,1,'2026-07-14',?,'[]')`)
        .run(JSON.stringify({nickname:"Fixture regular",level:22,pmcRaids:673,hoursPlayed:100,profileUpdatedAt:1,kdRatio:7.25}));
      const full = { ...Object.fromEntries(pathKeys.map(key => [key,process.env[key]])),
        PATH:process.env.PATH, RUST_COHORT_BIN:rustCohortBinary(), RUST_SITE_ENTRY_ENABLED:"true",
        RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED:undefined, RUST_ARENA_LEADERBOARD_PREVIEW_API_ENABLED:undefined,
        RUST_SEASONAL_LEADERBOARD_PREVIEW_API_ENABLED:undefined };
      const server = await startSite(full);
      const listing = await fetch(server.base+"/api/leaderboard?mode=regular&limit=1");
      assert.equal(listing.status,200);
      const {top:[row],meta} = await listing.json();
      const request = "/api/leaderboard/preview?"+new URLSearchParams({aid:String(row.aid),mode:meta.mode});
      const response = await fetch(server.base+request);
      assert.equal(response.status,200);
      const card = await response.json();
      assert.deepEqual([card.aid,card.nickname,card.mode,card.cycleId,card.arenaMode,card.level,card.raids],
        [row.aid,row.nickname,meta.mode,null,null,22,673]);
      assert.equal(card.metrics.find(m=>m.label==="metric.kd_ratio")?.value,7.25);
      const disabled = await startSite({...full,RUST_PERSISTENT_LEADERBOARD_PREVIEW_API_ENABLED:"false"});
      const denied = await fetch(disabled.base+request);
      assert.equal(denied.status,503);
      assert.deepEqual(await denied.json(),{error:"preview_unavailable"});
    } finally {
      try { await Promise.all(instances.map(instance=>instance.stop())); }
      finally { fixture.close(); removeClosedFixture(t,fixture.directory); }
    }
  });
  assert.match(await startRejectedUi({ ...settings, LEADERBOARD_ENABLED:"false" }),/Leaderboard SSR requires the native leaderboard API/);
  const tampered = join(directory,"tampered");
  mkdirSync(join(tampered,browser.hash),{recursive:true});
  writeFileSync(join(tampered,"manifest.json"),JSON.stringify(browser));
  writeFileSync(join(tampered,browser.hash,"leaderboard.js"),Buffer.alloc(browser.bytes));
  assert.match(await startRejectedUi({ ...settings, RUST_LEADERBOARD_UI_ASSETS:tampered }),/Leaderboard browser asset checksum mismatch/);
});
