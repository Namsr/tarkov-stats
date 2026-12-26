import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { assertIndependentClientRoot, pageAssets } from "./fixtures/rust-ssr-assets.mjs";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { seedComparePageFixture } from "./fixtures/rust-compare-page-snapshot.mjs";
import { readWorkerEvents, startRustBackend, waitForCondition } from "./fixtures/rust-seasonal-http.mjs";

test("opt-in Rust serves public profile documents, respects Seasonal scope and only loads stored overview data", { timeout: 35000 }, async t=>{
  const assets = pageAssets(t, "player");
  const messages = JSON.parse(readFileSync(new URL("../lib/i18n/messages.json", import.meta.url), "utf8"));
  const browser = JSON.parse(readFileSync(join(assets, "manifest.json"), "utf8"));
  const fixture = await seedComparePageFixture(t);
  const settings = { ...fixture.env, RUST_COMPARE_SSR_ENABLED:"false", RUST_PLAYER_SSR_ENABLED:"true", RUST_PLAYER_UI_ASSETS: assets };
  const servers = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(servers.map(server => server.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { await fixture.close(); }
  });
  const adversarialNickname = "<Fixture & Label>";
  const unselectedValue = "private-fixture-only-witness";
  const db = new DatabaseSync(fixture.env.PROGRESSION_SQLITE_PATH);
  try {
    db.prepare(`UPDATE progression_snapshots SET stats_json=json_set(stats_json,'$.nickname',?,'$.pvpStatsKnown',json('false'),'$.regularRiskInputs.survived',null,'$.unselectedField',?)
      WHERE mode='regular' AND cycle_id='persistent' AND aid=2101`).run(adversarialNickname,unselectedValue);
  } finally { db.close(); }
  const start = async extra=>{
    const server = await startRustBackend({ ...settings, ...extra });
    servers.push(server);
    return server;
  };
  const disabled = await start({RUST_PLAYER_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/player/regular/2100")).status,404);
  const native = await start({});
  const stem = `/_rust/client/player/${browser.hash}/`;
  const parse = html => JSON.parse(/<script[^>]*id="rust-player-initial"[^>]*>([^]*?)<\/script>/.exec(html)[1]);
  const page = async (server, path, lang = "ru")=>{
    const result = await raw(server.base,path,{headers:{cookie:"lang="+lang}});
    assert.equal(result.status,200,path);
    assert.equal(result.headers["cache-control"],"no-store");
    assert.equal(result.headers.vary,"Cookie, Accept-Language");
    const html = result.body.toString("utf8");
    assert.ok(html.includes('lang="'+lang+'"') && html.includes('id="rust-player-client"'));
    assertIndependentClientRoot(html, "player");
    const initial = parse(html);
    const unavailable = initial.mode === "seasonal" && initial.cycleId === null;
    assert.equal(html.includes(stem+"player.js"), !unavailable);
    if (unavailable) {
      // The common site shell remains live; the profile-specific React module
      // is not needed to display the unavailable message and its back link.
      const content = /<main\b[^>]*>([^]*?)<\/main>/.exec(html)?.[1];
      assert.ok(content, "missing seasonal fallback");
      assert.ok(content.includes(messages[lang]["common.back"]));
      assert.match(content, /<a href="\/"[^>]*>/);
      assert.ok(!content.includes('role="status"'));
    }
    // A real mode switch is available before React, including an unavailable
    // seasonal cycle. Geometry uses the same compact masthead as the client.
    const modeNav = /<nav\b[^>]*\bclass="mode-switch"[^>]*>([\s\S]*?)<\/nav>/.exec(html)?.[1];
    assert.ok(modeNav, `${path}: ${html.match(/<nav[^>]*mode-switch[^>]*>/)?.[0] ?? "missing nav"}`);
    assert.equal((modeNav.match(/class="mode-switch__item"/g) ?? []).length, 4, path);
    assert.equal((modeNav.match(/aria-current="page"/g) ?? []).length, 1, path);
    assert.ok(html.includes('class="profile-summary__toolbar"') && html.includes('class="profile-header__bar"'), path);
    assert.ok(html.split("</head>")[0].includes(stem+"player.css"));
    assert.ok(!html.includes("/_next/"));
    return [initial, html];
  };
  for (const url of ["/player/2100","/player/regular/2100?statistic=median"]) {
    const [regular, html] = await page(native,url);
    assert.equal(regular.mode,"regular");
    assert.equal(regular.aid,"2100");
    assert.equal(regular.initialOverview.nickname,"Fixture regular 2100");
    assert.deepEqual(Object.keys(regular.initialOverview).sort(), ["hoursPlayed","nickname","pmcKdRatio","pmcRaids","pmcSurvivalRate"]);
    assert.match(html,/class="page-title"[^>]*>Fixture regular 2100<\/h1>/);
  }
  const [untrusted, body] = await page(native,"/player/regular/2101","en");
  assert.equal(untrusted.initialOverview.nickname, adversarialNickname);
  assert.equal(untrusted.initialOverview.pmcKdRatio, null);
  assert.equal(untrusted.initialOverview.pmcSurvivalRate, null);
  assert.ok(!body.includes(adversarialNickname));
  assert.ok(!body.includes(unselectedValue));
  assert.ok(!Object.hasOwn(untrusted.initialOverview,"unselectedField"));
  const [pve] = await page(native,"/player/pve/2100");
  assert.deepEqual(pve,{mode:"pve",aid:"2100"});
  const [arena] = await page(native,"/player/arena/2100");
  assert.deepEqual(arena,{mode:"arena",aid:"2100"});
  const [ended] = await page(native,"/player/pvp-season/2100");
  assert.deepEqual(ended,{mode:"seasonal",aid:"2100",cycleId:null});
  await page(native,"/player/pvp-season/2100","en");
  const catalogPath = fixture.env.PROGRESSION_SQLITE_PATH + ".archive";
  const catalog = new DatabaseSync(catalogPath);
  try {
    catalog.exec(`CREATE TABLE season_cycles(mode,cycle_id,starts_at,ends_at,enabled);
      CREATE TABLE player_profiles(mode,cycle_id,aid);
      INSERT INTO season_cycles VALUES('seasonal','older',1,5,1),('seasonal','latest-saved',5,NULL,1),('seasonal','hidden',9,NULL,0);
      INSERT INTO player_profiles VALUES('seasonal','older',42),('seasonal','latest-saved',42),
        ('seasonal','hidden',42),('seasonal','pvp-fixture',43),('seasonal','older',43);`);
  } finally { catalog.close(); }
  const ready = await start({
    PROGRESSION_SQLITE_PATH:catalogPath,
    SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:"pvp-fixture",SEASONAL_STARTS_AT:"2020-01-01",
    SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    SEASONAL_COLLECTION_SOURCE:"operator",
    SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json",
  });
  for (const [path, expected] of [["42","pvp-fixture"],["43","pvp-fixture"],["42?cycle=latest-saved","latest-saved"],["42?cycle=older","older"],
    ["42?cycle=hidden",null],["42?cycle=pvp-fixture","pvp-fixture"]]) {
    const [initial] = await page(ready,"/player/pvp-season/"+path);
    assert.equal(initial.cycleId,expected,path);
  }
  for (const [query, cycle] of [["","pvp-fixture"],["?cycle=pvp-fixture","pvp-fixture"],["?cycle=other",null],
    ["?cycle=other&cycle=second","pvp-fixture"],["?cycle=","pvp-fixture"]]) {
    const [s] = await page(ready,"/player/pvp-season/2100"+query);
    assert.equal(s.cycleId,cycle,query);
  }
  for (const bad of ["/player","/player/seasonal/2100","/player/regular/0","/player/pve/x","/player/regular/1234567890123456", "/player/regular/2100/child"]) {
    assert.equal((await raw(native.base,bad)).status,404,bad);
  }
  assert.equal((await raw(native.base,"/player/2100/?statistic=median")).headers.location,"/player/2100?statistic=median");
  const head = await raw(native.base,"/player/regular/2100",{method:"HEAD"});
  assert.equal(head.status,200);
  assert.equal(head.body.length,0);
  assert.equal((await raw(native.base,stem+"other.js")).status,404);
  for (const file of Object.keys(browser.files)) {
    const result = await raw(native.base,stem+file);
    assert.equal(result.status,200);
    assert.equal(result.headers["cache-control"],"public, max-age=31536000, immutable");
    assert.deepEqual(result.body,readFileSync(join(assets,browser.hash,file)));
    assert.equal((await raw(native.base,stem+file,{headers:{"if-none-match":result.headers.etag}})).status,304);
  }
  assert.match(await startRejectedUi({...settings,RUST_PVE_PROFILE_API_ENABLED:"false"}),
    /Player SSR requires native profile, cohort, risk and progression APIs/);
  await t.test("an expired SSR overview does not send a stored snapshot frame", async () => {
    const events = join(fixture.directory, "queued-overview-events.jsonl");
    const release = join(fixture.directory, "release-queued-overview");
    const worker = `
      import { appendFileSync, existsSync } from "node:fs";
      import { createInterface } from "node:readline";
      import { setTimeout as sleep } from "node:timers/promises";
      const [events, release] = process.argv.slice(1);
      for await (const line of createInterface({ input: process.stdin })) {
        const { id, args: [{ kind, args: [aid, mode, statistic] }] } = JSON.parse(line);
        appendFileSync(events, JSON.stringify({ kind, aid, pid: process.pid }) + "\\n");
        let result;
        if (kind === "arena") {
          while (!existsSync(release)) await sleep(10);
          result = { aid, mode, statistic, quality: "sufficient" };
        } else if (kind === "stored_pvp_snapshot_v2") {
          const now = Date.now();
          result = { id: 1, aid, mode: "regular", upstreamUpdatedAt: now, capturedAt: now,
            seriesId: 1, stats: { nickname: "Stored fixture", profileUpdatedAt: now,
              pvpStatsParserVersion: 999 }, achievementIds: [] };
        } else {
          throw new Error("Unexpected worker job: " + kind);
        }
        process.stdout.write(JSON.stringify({ id, result }) + "\\n");
      }
    `;
    const held = await start({
      RUST_REQUIRE_COHORT_CONTRACT: "false",
      RUST_COHORT_BIN: process.execPath,
      RUST_COHORT_ARGS: JSON.stringify(["--input-type=module", "--eval", worker, "--", events, release]),
    });
    const cohort = raw(held.base, "/api/average/cohort?mode=arena&arenaMode=overall&aid=2200");
    let document;
    try {
      await waitForCondition(() => readWorkerEvents(events).some(job => job.kind === "arena"), "Arena job started");
      [document] = await page(held, "/player/2100");
      assert.equal(document.initialOverview, undefined);
    } finally {
      writeFileSync(release, "");
      await cohort;
    }
    assert.equal((await cohort).status, 200);
    const profile = await raw(held.base, "/api/player/profile?mode=regular&aid=2101");
    assert.equal(profile.status, 200, held.logs());
    assert.equal(JSON.parse(profile.body).stats.nickname, "Stored fixture");
    const jobs = readWorkerEvents(events);
    assert.ok(!jobs.some(job => job.kind === "stored_pvp_snapshot_v2" && job.aid === 2100),
      "the worker received a snapshot frame after its SSR caller had returned");
    const live = jobs.find(job => job.kind === "stored_pvp_snapshot_v2" && job.aid === 2101);
    assert.equal(live?.pid, jobs[0].pid, "the next profile still uses the existing session");
  });
});
