import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createUiFixture, raw, readBuiltAssets, startRejectedUi } from "./fixtures/rust-arena-ui.mjs";

test("startup-rejection fixture distinguishes a nonzero exit from a logged error followed by a hang", async () => {
  const diagnostic = "synthetic invalid configuration";
  const print = `console.error(${JSON.stringify(diagnostic)});`;
  const binary = process.execPath;
  assert.match(await startRejectedUi({}, { binary, args: ["-e", print + "process.exit(2)"] }), /synthetic invalid configuration/);
  await assert.rejects(startRejectedUi({}, {
    binary, args: ["-e", print + "setInterval(() => {}, 1000)"], timeoutMs: 2000,
  }), /timed out instead of rejecting startup:[\s\S]*synthetic invalid configuration/);
});

test("opt-in Rust site entry serves original brand files and localized document-only 404s", {timeout:30000}, async t=>{
  const assets = readBuiltAssets();
  const fixture = await createUiFixture({prefix:"rust-site-entry-",rows:24});
  t.after(()=>fixture.closeAll());
  const htmlAccept = {accept:"text/html,application/xhtml+xml,*/*;q=0.8"};
  const config = {ARENA_UI_UPSTREAM:"web:3000",RUST_ABOUT_SSR_ENABLED:"false"};
  const disabled = await fixture.start({...config,RUST_SITE_ENTRY_ENABLED:"false"});
  assert.equal((await raw(disabled.base,"/favicon.ico")).status,404);
  assert.ok(!(await raw(disabled.base,"/missing-page",{headers:htmlAccept})).body.includes("<html"));
  const native = await fixture.start({...config,RUST_SITE_ENTRY_ENABLED:"true"});
  for (const [method, path, location] of [
    ["GET","/average?mode=pve&x=1&x=2","/population?mode=pve&x=1&x=2"],
    ["GET","/average/pve?x=1&x=2","/population/pve?x=1&x=2"],
    ["GET","/average/unknown?x=1","/population/unknown?x=1"],
    ["GET","/average/arena/?x=1","/average/arena?x=1"],
    ["GET","/admin/?tab=support","/admin?tab=support"],
    ["POST","/average/pve","/population/pve"],
    ["HEAD","/average/regular?range=all","/population/regular?range=all"],
  ]) {
    const row=await raw(native.base,path,{method});
    assert.equal(row.status,308,path);
    assert.equal(row.headers.location,location,path);
    if(method==="HEAD") assert.equal(row.body.length,0);
  }
  assert.equal((await raw(disabled.base,"/average")).status,404);
  assert.equal((await raw(native.base,"/average/deeper/still",{headers:htmlAccept})).status,404);
  const dict = JSON.parse(readFileSync("lib/i18n/messages.json","utf8"));
  for (const [lang,path] of [["ru","/missing-page"],["en","/axis-league/archived"]]) {
    const page = await raw(native.base,path,{headers:{...htmlAccept,cookie:"lang="+lang}});
    assert.equal(page.status,404);
    assert.equal(page.headers["content-type"],"text/html; charset=utf-8");
    assert.equal(page.headers["cache-control"],"no-store");
    assert.equal(page.headers["x-robots-tag"],"noindex");
    assert.equal(page.headers.vary,"Accept, Cookie, Accept-Language");
    const text = page.body.toString("utf8");
    assert.ok(text.includes('lang="'+lang+'"')&&text.includes(dict[lang]["notFound.title"]));
    assert.ok(text.includes(dict[lang]["notFound.description"])&&!text.includes("/_next/"));
    const packagePath = "/_rust/arena/" + assets.manifest.hash;
    for (const [file, bytes] of assets.bodies) {
      // Hydration references are backed by the same checksummed release package.
      if (file !== "tarkov_ui_bg.wasm") assert.ok(text.includes(packagePath + "/" + file), file);
      const asset = await raw(native.base, packagePath + "/" + file);
      assert.equal(asset.status, 200, file);
      assert.deepEqual(asset.body, bytes, file);
    }
  }
  const head = await raw(native.base,"/missing-page",{method:"HEAD",headers:htmlAccept});
  assert.equal(head.status,404);
  assert.equal(head.headers["content-type"],"text/html; charset=utf-8");
  assert.equal(head.body.length,0);
  for (const [method,path,accept] of [
    ["GET","/api/missing","text/html"],["GET","/api","text/html"],["GET","/a%70i/missing","text/html"],
    ["GET","/_rust/missing","text/html"],["GET","/_next/missing","text/html"],["GET","/missing-icon.svg/","text/html"],
    ["GET","/missing-page","text/html;q=0,*/*;q=1"],["GET","/missing-page","application/json"],
    ["POST","/missing-page","text/html"],
  ]) {
    const page=await raw(native.base,path,{method,headers:{accept}});
    assert.equal(page.status,404,path);
    assert.ok(!page.body.includes("<html"),path);
  }
  const health = await raw(native.base,"/healthz",{headers:htmlAccept});
  assert.equal(health.status,200);
  assert.equal(JSON.parse(health.body).service,"rust-api");
  for (const [file,mime] of [["favicon.ico","image/x-icon"],["icon.svg","image/svg+xml"],["tarkovstats-logo.svg","image/svg+xml"],["header-icons.svg","image/svg+xml"],["untar-perks-v1.webp","image/webp"]]) {
    const item = await raw(native.base,"/"+file+"?v=fixture");
    assert.equal(item.status,200,file);
    assert.equal(item.headers["content-type"],mime);
    assert.equal(item.headers["cache-control"],"public, max-age=3600");
    const directory = ["favicon.ico","icon.svg"].includes(file) ? "app/" : "public/";
    assert.deepEqual(item.body,readFileSync(directory+file));
    assert.equal((await raw(native.base,"/"+file,{method:"HEAD"})).body.length,0);
  }
});
