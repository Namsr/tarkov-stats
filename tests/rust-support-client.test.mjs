import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp,readFile,rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const exec = promisify(execFile);

test("the support bundle has the existing widgets but loads all actual payment data from the public endpoint", {timeout: 20000}, async()=>{
  const directory = await mkdtemp(join(tmpdir(),"rust-support-client-"));
  const build = async()=>{
    await exec(process.execPath,["scripts/build-rust-support-client.mjs",directory]);
    return JSON.parse(await readFile(join(directory,"manifest.json"),"utf8"));
  };
  try {
    const manifest = await build();
    const body = await readFile(join(directory,manifest.hash,"support.js"));
    assert.deepEqual(manifest,{version:1,hash:createHash("sha256").update(body).digest("hex"),bytes:body.length});
    const js = body.toString("utf8");
    for (const endpoint of ["/api/support","/api/support/payment","/api/admin/support-payment"]) {
      assert.ok(js.includes(endpoint),`existing support endpoint: ${endpoint}`);
    }
    const { DEFAULT_SUPPORT_PAYMENT: defaults } = await import("../lib/support-payment.ts");
    for (const value of [
      defaults.bank.number,...defaults.donations.map(item=>item.href),...defaults.crypto.map(item=>item.address),
    ]) {
      assert.ok(!value||!js.includes(value),"must not embed a default payment destination");
    }
    assert.ok(!/\/_next\/|node:fs|node:sqlite/u.test(js));
    assert.deepEqual(await build(),manifest);
  } finally { try { await rm(directory,{force:true,recursive:true}); } catch { } }
});
