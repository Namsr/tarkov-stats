import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const exec = promisify(execFile);
test("comparison builds independently of Next while keeping its original page stylesheet", {timeout: 15000}, async () => {
  const directory = await mkdtemp(join(tmpdir(),"rust-compare-client-"));
  const build = async () => {
    await exec(process.execPath, ["scripts/build-rust-compare-client.mjs",directory]);
    const manifest = JSON.parse(await readFile(join(directory,"manifest.json"),"utf8"));
    assert.equal(manifest.version,2);
    assert.deepEqual(Object.keys(manifest.files),["compare.js","compare.css"]);
    const combined = createHash("sha256");
    for (const [name,info] of Object.entries(manifest.files)) {
      const file = await readFile(join(directory,manifest.hash,name));
      assert.equal(file.length,info.bytes);
      const digest=createHash("sha256").update(file).digest("hex");
      assert.equal(digest,info.sha256);
      combined.update(name).update("\0").update(digest).update("\0");
      const content = file.toString("utf8");
      if (name.endsWith(".js")) {
        assert.match(content, /\/api\/favorites\?all=1/u);
        assert.match(content, /\/api\/player\/profile/u);
        assert.match(content, /\/api\/average\/cohort/u);
        assert.ok(!content.includes("/_next/"));
        assert.ok(!content.includes("node:fs"));
        const dictionary = JSON.parse(await readFile("lib/i18n/messages.json","utf8"));
        for (const language of Object.values(dictionary)) {
          assert.ok(!content.includes(language["about.contact.email"]), "legacy address label is not bundled");
        }
      } else {
        assert.match(content, /\.dossier-/u);
        assert.match(content, /\.profile-chart-line/u);
      }
    }
    assert.equal(combined.digest("hex"),manifest.hash);
    return manifest;
  };
  try { assert.deepEqual(await build(),await build()); }
  finally { try { await rm(directory,{recursive:true,force:true}); } catch { } }
});
