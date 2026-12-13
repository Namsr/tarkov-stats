import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const exec = promisify(execFile);

test("the existing account client builds independently of Next and keeps same-origin favorites and session APIs", { timeout: 20000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "rust-account-client-"));
  const build = async () => {
    await exec(process.execPath, ["scripts/build-rust-account-client.mjs", directory]);
    return JSON.parse(await readFile(join(directory,"manifest.json"),"utf8"));
  };
  try {
    const manifest = await build();
    const body = await readFile(join(directory,manifest.hash,"account.js"));
    assert.deepEqual(manifest,{version:1,hash:createHash("sha256").update(body).digest("hex"),bytes:body.length});
    const js = body.toString("utf8");
    for(const endpoint of ["/api/favorites?all=1","/api/favorites/stats","/api/auth/me","/api/auth/google"]) {
      assert.ok(js.includes(endpoint),`existing same-origin account endpoint ${endpoint}`);
    }
    assert.ok(!/\/_next\/|node:fs|node:sqlite/u.test(js));
    assert.deepEqual(await build(),manifest);
  } finally { try { await rm(directory,{recursive:true,force:true}); } catch { } }
});
