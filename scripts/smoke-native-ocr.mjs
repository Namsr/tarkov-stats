import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { axisScoreboardFrame } from "../tests/fixtures/axis-ocr-scoreboard.mjs";

const frame = await axisScoreboardFrame({ width: 1200, height: 440, offset: 3 });
const resultProcess = spawnSync("bash", [
  "scripts/ci/isolated.sh", process.argv[2], "ocr", "/usr/bin/env", "PATH=",
  "/app/bin/tarkov-backend", "recognize-axis-upload", "/app/native/libvips-cpp.so.8.18.7",
  "/app/native/libonnxruntime.so.1.30.0", "/app/assets/axis-ocr",
], { input: frame.data.toString("base64"), encoding: "utf8", timeout: 110_000 });
assert.equal(resultProcess.status, 0, resultProcess.error?.message ?? resultProcess.stderr);
const output = resultProcess.stdout;
const { photo, result } = JSON.parse(output);
assert.equal(photo.width, 1200);
assert.equal(photo.height, 440);
assert.match(photo.revision, /^[a-f0-9]{64}$/u);
assert.equal(result.rows.length, 10);
console.log("Non-root release archive executed native ten-row OCR, without Node or networking.");
