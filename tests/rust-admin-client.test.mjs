import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp,readFile,rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const exec = promisify(execFile);

test("the unchanged admin controls compile without Next or server admin data", {timeout: 20000}, async()=>{
  const directory = await mkdtemp(join(tmpdir(),"rust-admin-client-"));
  const build = async()=>{
    await exec(process.execPath,["scripts/build-rust-admin-client.mjs",directory]);
    return JSON.parse(await readFile(join(directory,"manifest.json"),"utf8"));
  };
  try {
    const manifest = await build();
    const body = await readFile(join(directory,manifest.hash,"admin.js"));
    assert.deepEqual(manifest,{version:1,hash:createHash("sha256").update(body).digest("hex"),bytes:body.length});
    const js = body.toString("utf8");
    for (const endpoint of ["/api/admin/summary","/api/admin/health-signal","/api/admin/accounts","/api/admin/showcase","/api/admin/support","/api/admin/data-audit","/api/admin/data-freshness"]) {
      assert.ok(js.includes(endpoint),`preserves the existing authenticated admin endpoint ${endpoint}`);
    }
    assert.ok(!/\/_next\/|node:fs|node:sqlite|ADMIN_GOOGLE_SUB|AUTH_SECRET/u.test(js));
    assert.deepEqual(await build(),manifest);
  } finally { try { await rm(directory,{force:true,recursive:true}); } catch { } }
});
