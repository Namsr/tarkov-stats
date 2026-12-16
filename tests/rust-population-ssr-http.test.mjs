import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { assertIndependentClientRoot, pageAssets } from "./fixtures/rust-ssr-assets.mjs";
import test from "node:test";
import { raw, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";
import { createPopulationFixture, syntheticPopulationRows } from "./fixtures/rust-population-data.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("Rust population documents retain the old paths, scoped Seasonal behavior, and the Arena page", { timeout: 35000 }, async t=>{
  const assets = pageAssets(t, "population");
  const browser = JSON.parse(readFileSync(join(assets,"manifest.json"),"utf8"));
  const dictionary = JSON.parse(readFileSync("lib/i18n/messages.json","utf8"));
  const fixture = await createPopulationFixture("rust-population-ssr-");
  const servers = [];
  t.after(async () => {
    try {
      const results = await Promise.allSettled(servers.map(server => server.stop()));
      const failed = results.find(result => result.status === "rejected");
      if (failed) throw failed.reason;
    } finally { await fixture.close(); }
  });
  for (const mode of ["regular","pve","arena"]) fixture.seed(syntheticPopulationRows(90,{mode}),mode);
  const settings = { NODE_ENV:"test", AVERAGE_PUBLICATIONS_ENABLED:"false", SEASONAL_ENABLED:"false",
    ARENA_UI_UPSTREAM:"web:3001", RUST_POPULATION_SSR_ENABLED:"true", RUST_POPULATION_UI_ASSETS:assets,
    RUST_SITE_ENTRY_ENABLED:"false" };
  const start = async extra=>{
    const server = await startRustBackend({ ...settings,...extra });
    servers.push(server);
    return server;
  };
  const disabled = await start({RUST_POPULATION_SSR_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/population/pve")).status,404);
  assert.equal((await raw(disabled.base,"/population/arena")).status,200);
  const native = await start({});
  const stem = `/_rust/client/population/${browser.hash}/`;
  const page = async (server,path,lang,testLabel)=>{
    const result = await raw(server.base,path,{headers:{cookie:"lang="+lang}});
    assert.equal(result.status,200,path);
    assert.equal(result.headers["cache-control"],"no-store");
    assert.equal(result.headers.vary,"Cookie, Accept-Language");
    const html = result.body.toString("utf8");
    assert.ok(html.includes('lang="'+lang+'"')&&html.includes('id="rust-population-client"'));
    assertIndependentClientRoot(html, "population");
    assert.ok(html.includes(dictionary[lang][testLabel]));
    assert.ok(html.includes(stem+"population.js"));
    assert.ok(html.split("</head>")[0].includes(stem+"population.css"));
    assert.ok(!html.includes("/_next/"));
    return JSON.parse(/<script[^>]*id="rust-population-initial"[^>]*>([^]*?)<\/script>/.exec(html)[1]);
  };
  for (const [path,lang,label,mode,levelBands] of [
    ["/population","ru","nav.population","regular",false],
    ["/average","en","nav.average","regular",false],
    ["/population/pve?statistic=median","en","nav.population","pve",true],
    ["/average/regular","ru","nav.average","regular",true],
    ["/average/pve","ru","nav.average","pve",true],
    ["/population/pvp-season","ru","seasonal.unavailable","seasonal",true],
  ]) {
    assert.deepEqual(await page(native,path,lang,label),{mode,levelBands,nativeArena:true});
  }
  const legacyArena = await raw(native.base,"/average/arena?limit=5");
  assert.equal(legacyArena.status,308);
  assert.equal(legacyArena.headers.location,"/population/arena?limit=5");
  assert.equal(legacyArena.headers.refresh,undefined,"the standalone Arena pilot keeps its old response");
  assert.equal((await raw(native.base,"/population/pve/?statistic=median")).headers.location,"/population/pve?statistic=median");
  assert.equal((await raw(native.base,"/population/arena")).status,200);
  assert.equal((await raw(native.base,"/population/unknown")).status,404);
  const head = await raw(native.base,"/population/regular",{method:"HEAD"});
  assert.equal(head.status,200);
  assert.equal(head.body.length,0);
  assert.equal((await raw(native.base,stem+"other.js")).status,404);
  for (const name of Object.keys(browser.files)) {
    const asset = await raw(native.base,stem+name);
    assert.equal(asset.status,200);
    assert.equal(asset.headers["cache-control"],"public, max-age=31536000, immutable");
    assert.deepEqual(asset.body,readFileSync(join(assets,browser.hash,name)));
    assert.equal((await raw(native.base,stem+name,{headers:{"if-none-match":asset.headers.etag}})).status,304);
  }
  const active = await start({SEASONAL_ENABLED:"true",SEASONAL_CYCLE_ID:"pvp-population",
    SEASONAL_STARTS_AT:"2020-01-01",SEASONAL_UPSTREAM_CONTRACT:"direct_profile",
    SEASONAL_COLLECTION_SOURCE:"operator",SEASONAL_PROFILE_URL_TEMPLATE:"https://players.tarkov.dev/pvp-season/{aid}.json"});
  for (const [query,valid] of [["",true],["?cycle=pvp-population",true],["?cycle=other",false],["?cycle=pvp-population&cycle=pvp-population",false]]) {
    const found = await page(active,"/population/pvp-season"+query,"en",valid?"nav.population":"seasonal.unavailable");
    assert.equal(found.cycleId,valid?"pvp-population":undefined);
  }
  for(const mode of ["regular","pve"]) {
    const response = await fetch(native.base+`/api/average?mode=${mode}&dimension=hours&metric=players&statistic=median&period=all`);
    const value = await response.json();
    assert.equal(response.status,200,JSON.stringify(value));
    assert.equal(value.mode,mode);
    assert.ok(value.averages.n>0);
  }
  assert.match(await startRejectedUi({...settings,ARENA_UI_UPSTREAM:"web:3000"}),
    /Population SSR needs the existing native Arena document/);

  await active.stop();
  const integrated = await start({RUST_SITE_ENTRY_ENABLED:"true"});
  for (const [method, path, location] of [
    ["GET","/average?mode=pve&x=1&x=2","/population?mode=pve&x=1&x=2"],
    ["GET","/average/pve?x=1&x=2","/population/pve?x=1&x=2"],
    ["GET","/average/arena?x=one%20two&x=3","/population/arena?x=one%20two&x=3"],
    ["HEAD","/average/arena?x=1&x=2","/population/arena?x=1&x=2"],
    ["POST","/average/arena?x=1&x=2","/population/arena?x=1&x=2"],
  ]) {
    const response = await raw(integrated.base,path,{method});
    assert.equal(response.status,308,`${method} ${path}`);
    assert.equal(response.headers.location,location,path);
    assert.equal(response.headers.refresh,`0;url=${location}`,path);
    assert.equal(response.body.toString("utf8"),method==="HEAD"?"":location,path);
  }
  const slash = await raw(integrated.base,"/average/arena/?x=1&x=2");
  assert.equal(slash.status,308);
  assert.equal(slash.headers.location,"/average/arena?x=1&x=2");
  assert.equal((await raw(integrated.base,"/population/arena")).status,200);
  assert.equal((await raw(integrated.base,"/average/arena/extra")).status,404);
});
