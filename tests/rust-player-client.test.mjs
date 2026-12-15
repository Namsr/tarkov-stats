import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import test from "node:test";

const exec = promisify(execFile);

test("the public player client preserves the real widgets without Next navigation or server profile runtime", { timeout: 25000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "rust-player-client-"));
  const build = async () => {
    await exec(process.execPath, ["scripts/build-rust-player-client.mjs", directory]);
    return JSON.parse(await readFile(join(directory, "manifest.json"), "utf8"));
  };
  try {
    const manifest = await build();
    assert.equal(manifest.version, 2);
    assert.deepEqual(Object.keys(manifest.files), ["player.js", "player.css"]);
    const sha = createHash("sha256");
    for (const [file, info] of Object.entries(manifest.files)) {
      const body = await readFile(join(directory, manifest.hash, file));
      const digest = createHash("sha256").update(body).digest("hex");
      assert.deepEqual(info, { bytes: body.length, sha256: digest });
      sha.update(file).update("\0").update(digest).update("\0");
      if (file.endsWith(".js")) {
        const js = body.toString("utf8");
        assert.match(js, /\/api\/player\/profile/u);
        assert.match(js, /\/api\/player\/risk/u);
        assert.match(js, /\/api\/progression\/timeline/u);
        assert.ok(js.includes("/api/leaderboard/rank"), "profiles keep their leaderboard rank link");
        assert.doesNotMatch(js, /\/_next\/|node:fs|node:sqlite/u);
        assert.match(js, /tarkov-player-query-change/u);
      } else {
        const css = body.toString("utf8");
        assert.ok(css.includes(".profile-page"), "existing account layout styles are present");
        assert.ok(css.includes(".profile-arena-scopes"), "existing Arena profile styles are present");
      }
    }
    assert.equal(sha.digest("hex"), manifest.hash);
    assert.deepEqual(await build(), manifest);
  } finally { try { await rm(directory, { recursive: true, force: true }); } catch { } }
});
