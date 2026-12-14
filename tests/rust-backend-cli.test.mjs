import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

test("unknown worker commands do not start the native HTTP listener", () => {
  for (const args of [["not-a-worker-command"], ["--not-a-server-flag"]]) {
    const run = spawnSync(rustBackendBinary(), args, {
      env: { PATH: "", RUST_API_BIND: "127.0.0.1:0" },
      encoding: "utf8",
      timeout: 5000,
    });
    assert.ifError(run.error);
    assert.equal(run.status, 2);
    assert.equal(run.stdout, "");
    assert.match(run.stderr, /Unknown tarkov-backend command/);
    assert.ok(!run.stderr.includes(args[0]), "invalid arguments are not echoed");
  }
});
