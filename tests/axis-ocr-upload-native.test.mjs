import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import test from "node:test";
import sharp from "sharp";
import { recognizeAxisPhotoUpload } from "../lib/server-axis-ocr.ts";
import { axisScoreboardFrame, compareRecognition } from "./fixtures/axis-ocr-scoreboard.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const vips = process.env.RUST_AXIS_TEST_VIPS_LIBRARY, onnx = process.env.RUST_AXIS_TEST_ONNX_LIBRARY;
const external = { skip: vips && onnx ? false : "requires explicit libvips and ONNX libraries and both native OCR features" };
const assets = resolve("assets", "axis-ocr");
function run(data) {
  return spawnSync(rustBackendBinary(), ["recognize-axis-upload", resolve(vips), resolve(onnx), assets], {
    input: data.toString("base64"), env: { ...process.env, PATH: "" }, encoding: "utf8", timeout: 15000,
    maxBuffer: 16 * 1024 * 1024,
  });
}
test("native encoded AXIS upload keeps the exact revision and all OCR output across PNG, JPEG and WebP", external, async () => {
  const frame = await axisScoreboardFrame({ width: 1200, height: 440, offset: 3 });
  const fixtures = [frame.data, await sharp(frame.data).jpeg({ quality: 91 }).toBuffer(),
    await sharp(frame.data).webp({ lossless: true }).toBuffer()];
  for (const encoded of fixtures) {
    const expected = await recognizeAxisPhotoUpload(encoded.toString("base64"));
    const cmd = run(encoded);
    assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
    const actual = JSON.parse(cmd.stdout);
    assert.deepEqual(actual.photo, { ...expected.photo, data: expected.photo.data.toString("base64") });
    // Byte/tensor diagnostics localized the largest observed delta (0.000207)
    // to the CPU/WASM confidence output. Values and text still compare exactly.
    compareRecognition(actual.result, expected.result, "", 0.00025);
  }
});
test("native encoded OCR rejects images that have no scoreboard instead of inventing statistics", external, async () => {
  const bytes = await sharp({ create: { width: 700, height: 400, channels: 3, background: "#28282a" } }).png().toBuffer();
  const cmd = run(bytes);
  assert.notEqual(cmd.status, 0);
  assert.match(cmd.stderr, /detect the Axis scoreboard/);
  assert.equal(cmd.stdout, "");
});
