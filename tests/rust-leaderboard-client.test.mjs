import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const exec = promisify(execFile);
test("leaderboard widget builds reproducibly without Next and without the legacy contact data", { timeout: 15000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "rust-leaderboard-client-"));
  const build = async () => {
    await exec(process.execPath, ["scripts/build-rust-leaderboard-client.mjs", directory]);
    const manifest = JSON.parse(await readFile(join(directory, "manifest.json"), "utf8"));
    assert.deepEqual(Object.keys(manifest).sort(), ["bytes", "hash", "version"]);
    assert.equal(manifest.version, 1);
    assert.match(manifest.hash, /^[a-f0-9]{64}$/);
    const script = await readFile(join(directory, manifest.hash, "leaderboard.js"));
    assert.equal(script.length, manifest.bytes);
    assert.equal(createHash("sha256").update(script).digest("hex"), manifest.hash);
    const text = script.toString("utf8");
    assert.ok(text.includes("/api/leaderboard?"));
    assert.ok(text.includes("/api/leaderboard/preview"));
    assert.ok(!text.includes("/_next/"));
    const dictionary = JSON.parse(await readFile("lib/i18n/messages.json", "utf8"));
    for (const language of Object.values(dictionary)) {
      assert.ok(!text.includes(language["about.contact.email"]), "legacy address label is not bundled");
    }
    return manifest;
  };
  try { assert.deepEqual(await build(), await build()); }
  finally { try { await rm(directory, { recursive: true, force: true }); } catch { } }
});
