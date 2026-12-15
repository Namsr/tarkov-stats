import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { createSupportStore } from "../lib/admin/support-db.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function run(file,body){
  return new Promise((resolve,reject)=>{
    const child=spawn(rustBackendBinary(),["test-support-payment-edit",file],
      {env:{PATH:""},stdio:["pipe","pipe","pipe"],timeout:5_000});
    let stdout="",stderr="";
    child.stdout.on("data",chunk=>{stdout+=chunk;});
    child.stderr.on("data",chunk=>{stderr+=chunk;});
    child.on("error",reject);
    child.on("close",code=>{
      if(code===0){try{resolve(JSON.parse(stdout));}catch(error){reject(error);}}
      else reject(new Error(stderr));
    });
    // The Rust fixture may reject a missing DB before it reads stdin. The
    // authoritative error is the child's exit and stderr, not the input pipe.
    child.stdin.on("error",error=>{if(error.code!=="EPIPE")reject(error);});
    child.stdin.end(JSON.stringify(body));
  });
}
test("native support config edits remain atomic and match the original store",{
  skip:process.env.RUST_NATIVE_PAYMENT_FIXTURE!=="1" && "debug-only fixture command",
},async(t)=>{
  const dir=mkdtempSync(join(tmpdir(),"rust-payment-editor-"));
  t.after(() => removeClosedFixture(t, dir));
  const file=join(dir,"fresh.db");
  const no=join(dir,"not-existing.db");
  let db,ts;
  try{
    db=new DatabaseSync(file);
    ts=new DatabaseSync(join(dir,"legacy.db"));
    const legacy=createSupportStore(ts);
    await assert.rejects(run(no,{action:"update_bank"}),/explicit existing fixture/);
    await assert.rejects(run(file,{action:"update_bank",number:3}),/Invalid support payment request/);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM sqlite_schema WHERE name='support_settings'").get().n,0);
    const apply=async(body,operation)=>{
      const expected=operation();
      const actual=await run(file,body);
      assert.deepEqual(actual,expected,body.action);
      return actual;
    };
    const text={number:" 0000 1111 ",details:" Synthetic recipient "};
    const initial=await apply({action:"update_bank",...text},()=>legacy.updateBankCard(text));
    const donation={name:" Fixture help ",href:" https://example.invalid/synthetic "};
    const created=await apply({action:"create_donation",...donation},()=>legacy.createDonation(donation));
    const receipt=created.donations.at(-1).id;
    const updated={name:"Fixture amended",href:"/fixture-help"};
    await apply({action:"update_donation",id:receipt,...updated},()=>legacy.updateDonation(receipt,updated));
    await apply({action:"delete_donation",id:receipt},()=>legacy.deleteDonation(receipt));
    const firstSeed=initial.donations[0];
    if(firstSeed){
      await apply({action:"delete_donation",id:firstSeed.id},()=>legacy.deleteDonation(firstSeed.id));
    }
    await apply({action:"set_section_visibility",section:"crypto",visible:false},()=>legacy.setSectionVisible("crypto",false));
    const testing={asset:" TEST ",network:" Fixture Chain ",address:" synthetic-test-address "};
    const withCrypto=await apply({action:"create_crypto",...testing},()=>legacy.createCrypto(testing));
    const crypto=withCrypto.crypto.at(-1).id;
    const change={network:"New fixture chain"};
    await apply({action:"update_crypto",id:crypto,...change},()=>legacy.updateCrypto(crypto,change));
    for(const same of [db,ts]){
      same.prepare("UPDATE support_crypto_methods SET qr_src=?,qr_mime=?,qr_data=?,qr_revision=? WHERE id=?")
        .run("/legacy-fixture.svg","image/webp",Buffer.from("fake test bytes"),"fixture-revision",crypto);
    }
    const kept=await apply({action:"update_crypto",id:crypto,asset:"SECOND"},()=>legacy.updateCrypto(crypto,{asset:"SECOND"}));
    assert.match(kept.crypto.at(-1).qrSrc,/fixture-revision$/);
    const removed=await apply({action:"update_crypto",id:crypto,removeQr:true},()=>legacy.updateCrypto(crypto,{qr:null}));
    assert.equal(removed.crypto.at(-1).qrSrc,null);
    assert.equal(db.prepare("SELECT qr_data FROM support_crypto_methods WHERE id=?").get(crypto).qr_data,null);
    await apply({action:"delete_crypto",id:crypto},()=>legacy.deleteCrypto(crypto));
    await assert.rejects(run(file,{action:"delete_donation",id:receipt}),/donation service not found/);
    await assert.rejects(run(file,{action:"create_donation",name:"bad",href:"//example.invalid"}),/invalid link/);
    await assert.rejects(run(file,{action:"create_donation",name:"bad",href:"http://example.invalid"}),/https URL/);
    await assert.rejects(run(file,{action:"create_crypto",...testing,qr:"synthetic malformed data"}),/invalid_qr/);
    assert.ok(!db.prepare("SELECT 1 FROM support_donation_links WHERE id=?").get(firstSeed.id));
    const numbers=()=>db.prepare("SELECT number,details FROM support_bank_card WHERE id=1").get();
    const before=numbers();
    db.exec("CREATE TRIGGER stop_bank BEFORE UPDATE ON support_bank_card BEGIN SELECT RAISE(ABORT,'rollback fixture'); END");
    await assert.rejects(run(file,{action:"update_bank",number:"should not publish"}),/Support content failed/);
    assert.deepEqual(numbers(),before);
    const other=created.donations.length+3;
    const concurrent=await Promise.allSettled(Array.from({length:other},(_,i)=>
      run(file,{action:"create_donation",name:"Fixture "+i,href:"/support-test"})));
    assert.ok(concurrent.some(result=>result.status==="fulfilled"));
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM support_donation_links").get().n<=12,true);
    assert.equal(db.prepare("SELECT COUNT(DISTINCT sort_order) AS n FROM support_donation_links WHERE name LIKE 'Fixture %'").get().n,
      db.prepare("SELECT COUNT(*) AS n FROM support_donation_links WHERE name LIKE 'Fixture %'").get().n);
  }finally{try { ts?.close(); } finally { db?.close(); }}
});
