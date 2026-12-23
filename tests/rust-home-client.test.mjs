import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";
import sharp from "sharp";

const exec = promisify(execFile);

test("home builds without Next and seals responsive hero images with its own scripts and styles", { timeout: 30000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "rust-home-client-"));
  const build = async () => {
    await exec(process.execPath, ["scripts/build-rust-home-client.mjs", directory]);
    return JSON.parse(await readFile(join(directory, "manifest.json"), "utf8"));
  };
  try {
    const manifest = await build();
    assert.equal(manifest.version, 2);
    assert.deepEqual(Object.keys(manifest.files), [
      "home.js", "home.css", "hero-480.webp", "hero-768.webp", "hero-1280.webp", "hero-1920.webp",
    ]);
    const combined = createHash("sha256");
    for (const [file, info] of Object.entries(manifest.files)) {
      const body = await readFile(join(directory, manifest.hash, file));
      const digest = createHash("sha256").update(body).digest("hex");
      assert.deepEqual(info, { bytes: body.length, sha256: digest });
      combined.update(file).update("\0").update(digest).update("\0");
      if (file.endsWith(".webp")) {
        const { format, width, height } = await sharp(body).metadata();
        assert.equal(format, "webp");
        assert.equal(width, Number(file.split("-")[1].split(".")[0]));
        assert.equal(height, Math.round(width * 1546 / 2400));
      } else if (file.endsWith(".css")) {
        assert.match(body.toString(), /\.home-hero-art/u);
        // The dashboard portrait and other positioned descendants must not paint
        // over the hero's isolated search menus. Assert it in the shipped CSS.
        assert.match(body.toString(), /\.home-search-hero\{[^}]*z-index:10(?:;|\})/u);
      } else {
        const js = body.toString();
        assert.match(js, /\/api\/home\/showcase/u);
        assert.match(js, /\/api\/home\/coverage/u);
        assert.match(js, /\/api\/player\/profile/u);
        assert.doesNotMatch(js, /\/_next\/|node:fs/u);
      }
    }
    assert.equal(combined.digest("hex"), manifest.hash);
    assert.ok(manifest.files["hero-480.webp"].bytes < 40000);
    assert.ok(manifest.files["hero-1280.webp"].bytes < 150000);
    assert.deepEqual(await build(), manifest);
  } finally {
    try { await rm(directory, { recursive: true, force: true }); } catch { }
  }
});
