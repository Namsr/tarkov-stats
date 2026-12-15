import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { request as httpRequest } from "node:http";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { SignJWT } from "jose";
import sharp from "sharp";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const route="/api/admin/support-payment";
const secret="synthetic key for support config HTTP fixtures";
const bodyLimit=4*Math.ceil(4*1024*1024/3)+64*1024;
async function cookie(sub){
  return "session="+await new SignJWT({sub,name:"Fixture",email:"sample@example.invalid"})
    .setProtectedHeader({alg:"HS256"}).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
test("native support config write is admin-only and QR revisions are published atomically", {timeout:45_000},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-support-payment-http-"));
  const file=join(dir,"admin.db");
  const target="https://tarkovstats.online";
  let native,db;
  t.after(async () => {
    try { await native?.stop(); } finally {
      try { db?.close(); } finally { removeClosedFixture(t, dir); }
    }
  });
  native=await startRustBackend({AUTH_SECRET:secret,ADMIN_GOOGLE_SUB:"fixture-admin",AXIS_GOOGLE_SUBS:"fixture-editor",
    ADMIN_ANALYTICS_SQLITE_PATH:file,APP_ORIGIN:target,NEXT_PUBLIC_SITE_URL:target,PATH:""});
  const admin=await cookie("fixture-admin");
  const editor=await cookie("fixture-editor");
  const request=(body,headers={},stream=false)=>fetch(native.base+route,{
    method:"POST",headers:{cookie:admin,"content-type":"application/json",origin:target,...headers},
    body:stream?body:typeof(body)==="string"?body:JSON.stringify(body),
    ...(stream?{duplex:"half"}:{}),signal:AbortSignal.timeout(10_000),
  });
  const denied=async(url,want,error)=>{
    assert.equal(url.status,want,await url.clone().text());
    assert.equal(url.headers.get("cache-control"),"no-store");
    assert.equal(url.headers.get("x-robots-tag"),"noindex");
    assert.equal(url.headers.get("referrer-policy"),"no-referrer");
    assert.deepEqual(await url.json(),{error});
  };
  const draft={action:"update_bank",number:"0000 synthetic",details:"Fixture only"};
  await denied(await request(draft,{cookie:""}),401,"Unauthorized");
  await denied(await request(draft,{cookie:editor}),403,"Forbidden");
  await denied(await request(draft,{origin:"https://example.invalid"}),403,"Invalid origin");
  await denied(await request(draft,{"content-type":"text/plain"}),415,"Content-Type must be application/json");
  const malformed=await request("{not json}");
  await denied(malformed,400,"invalid_qr");
  async function oversized(streamed){
    return new Promise((resolve,reject)=>{
      const headers={cookie:admin,"content-type":"application/json",origin:target,
        ...(streamed?{"transfer-encoding":"chunked"}:{"content-length":bodyLimit+1})};
      const app=httpRequest(native.base+route,{method:"POST",headers,timeout:10_000},response=>{
        let text="";
        response.on("data",chunk=>{text+=chunk;});
        response.on("end",()=>resolve(new Response(text,{status:response.statusCode,headers:response.headers})));
      });
      app.on("error",reject);
      app.on("timeout",()=>app.destroy(new Error("oversize fixture timed out")));
      if (streamed) {
        const payload=Buffer.alloc(bodyLimit+1,65);
        app.end(payload);
      }else{
        // A 413 from declared length is expected before any request bytes.
        app.flushHeaders();
      }
    });
  }
  await denied(await oversized(false),413,"qr_too_large");
  await denied(await oversized(true),413,"qr_too_large");
  assert.equal(existsSync(file),false);
  const updated=await request(draft);
  assert.equal(updated.status,200,await updated.clone().text());
  const bank=await updated.json();
  assert.equal(bank.ok,true);
  assert.equal(bank.config.bank.number,"0000 synthetic");
  db=new DatabaseSync(file);
  const pattern=Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="160" height="160"><rect width="160" height="160" fill="white"/><rect x="30" y="30" width="70" height="70"/></svg>');
  const png=await sharp(pattern).png().toBuffer();
  const change={action:"create_crypto",asset:"TEST",network:"Fixture",address:"fixture only"};
  const first=await request({...change,qr:png.toString("base64")});
  assert.equal(first.status,200,await first.clone().text());
  const config=(await first.json()).config;
  const active=config.crypto.at(-1);
  assert.ok(active.id>0);
  const firstQr=await fetch(native.base+active.qrSrc);
  assert.equal(firstQr.status,200);
  assert.equal(firstQr.headers.get("content-type"),"image/webp");
  const firstBytes=Buffer.from(await firstQr.arrayBuffer());
  assert.equal(new URL(active.qrSrc,native.base).searchParams.get("v"),createHash("sha256").update(firstBytes).digest("hex"));
  assert.equal((await sharp(firstBytes).metadata()).width,160);
  const publicConfig=await (await fetch(native.base+"/api/support/payment")).json();
  assert.deepEqual(publicConfig,config);
  const patch={action:"update_crypto",id:active.id};
  await denied(await request({...patch,qr:"garbage"}),400,"invalid_qr");
  await denied(await request({...patch,removeQr:true,qr:png.toString("base64")}),400,"Invalid support payment request");
  const replacement=await sharp(png).rotate(90).jpeg().toBuffer();
  const before=db.prepare("SELECT qr_revision FROM support_crypto_methods WHERE id=?").get(active.id).qr_revision;
  db.exec("CREATE TRIGGER no_partial_edit BEFORE UPDATE ON support_crypto_methods BEGIN SELECT RAISE(ABORT,'rollback fixture'); END");
  await denied(await request({...patch,qr:replacement.toString("base64"),network:"Failed"}),503,"Support content failed");
  assert.equal(db.prepare("SELECT qr_revision FROM support_crypto_methods WHERE id=?").get(active.id).qr_revision,before);
  assert.equal((await fetch(native.base+active.qrSrc)).status,200);
  db.exec("DROP TRIGGER no_partial_edit");
  const changed=await request({...patch,qr:replacement.toString("base64"),network:"Updated fixture"});
  assert.equal(changed.status,200,await changed.clone().text());
  const second=(await changed.json()).config.crypto.at(-1);
  assert.notEqual(second.qrSrc,active.qrSrc);
  assert.equal((await fetch(native.base+second.qrSrc)).status,200);
  assert.equal((await fetch(native.base+active.qrSrc)).status,404);
  const removed=await request({...patch,removeQr:true});
  assert.equal(removed.status,200);
  assert.equal((await removed.json()).config.crypto.at(-1).qrSrc,null);
  assert.equal((await fetch(native.base+second.qrSrc)).status,404);
  const network=db.prepare("SELECT network,qr_data,qr_src FROM support_crypto_methods WHERE id=?").get(active.id);
  assert.equal(network.network,"Updated fixture");
  assert.equal(network.qr_data,null);
  const slash=await fetch(native.base+route+"/",{method:"POST",redirect:"manual"});
  assert.equal(slash.status,308);
  assert.equal(slash.headers.get("location"),route);
});

test("four bundled support PNGs are read-only and preserve their exact existing bytes", async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "rust-support-bundled-qr-"));
  const file = join(dir, "absent-admin.db");
  let native;
  t.after(async () => {
    try { await native?.stop(); } finally { removeClosedFixture(t, dir); }
  });
  native = await startRustBackend({ ADMIN_ANALYTICS_SQLITE_PATH: file, PATH: "" });
  const fixtures = [
    "btc-bitcoin.png", "eth-ethereum-erc20.png", "usdt-ethereum-erc20.png", "usdt-ton.png",
  ];
  for (const fixture of fixtures) {
    const expected = readFileSync(new URL("../public/support/qr/" + fixture, import.meta.url));
    const url = native.base + "/support/qr/" + fixture;
    const get = await fetch(url, { signal: AbortSignal.timeout(3000) });
    assert.equal(get.status, 200);
    assert.equal(get.headers.get("content-type"), "image/png");
    assert.equal(get.headers.get("cache-control"), "public, max-age=300");
    const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
    assert.equal(sha(Buffer.from(await get.arrayBuffer())), sha(expected), fixture);
    const head = await fetch(url, { method: "HEAD", signal: AbortSignal.timeout(3000) });
    assert.equal(head.status, 200);
    assert.equal(head.headers.get("content-type"), "image/png");
    assert.equal((await head.arrayBuffer()).byteLength, 0);
  }
  const unknown = native.base + "/support/qr/not-present.png";
  for (const method of ["GET", "HEAD"]) {
    assert.equal((await fetch(unknown, { method, signal: AbortSignal.timeout(3000) })).status, 404);
  }
  assert.equal((await fetch(native.base + "/support/qr/btc-bitcoin.png", {
    method: "POST", signal: AbortSignal.timeout(3000),
  })).status, 405);
  assert.equal(existsSync(file), false);
});
