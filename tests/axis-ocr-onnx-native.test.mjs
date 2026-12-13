import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { axisScoreboardFrame, compareRecognition } from "./fixtures/axis-ocr-scoreboard.mjs";
import { recognizeAxisPhoto } from "../lib/server-axis-ocr.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const library = process.env.RUST_AXIS_TEST_ONNX_LIBRARY;
const assets = resolve("assets", "axis-ocr");
const requiresLibrary = { skip: library ? false : "requires an explicitly supplied official native ONNX Runtime library and axis-ocr-onnx feature" };
function run(image, files = assets) {
  return spawnSync(rustBackendBinary(), ["recognize-axis-ocr", resolve(library), files], {
    input: JSON.stringify({ width: image.width, height: image.height, rgba: image.raw.toString("base64") }),
    env: { ...process.env, PATH: "" }, encoding: "utf8", timeout: 15000, maxBuffer: 8 * 1024 * 1024,
  });
}
test("native Rust ONNX matches the existing server OCR across all regions of synthetic scoreboards", requiresLibrary, async () => {
  for (const p of [{}, { width: 1400, height: 495, offset: 7, foreground: "#ccd2db" }]) {
    const image = await axisScoreboardFrame(p);
    const old = await recognizeAxisPhoto(image);
    const cmd = run(image);
    assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
    const actual = JSON.parse(cmd.stdout);
    compareRecognition(actual, old);
    assert.equal(actual.rows.length, 10);
    assert.ok(actual.rows.some(row => row.nickname.length > 3));
    assert.ok(actual.rows.some(row => typeof row.kills === "number"));
  }
});
test("native OCR fails closed on blank images and tampered assets", requiresLibrary, t => {
  const blank = { width: 64, height: 64, raw: Buffer.alloc(64 * 64 * 4) };
  const blankResult = run(blank);
  assert.notEqual(blankResult.status, 0);
  assert.match(blankResult.stderr, /detect the Axis scoreboard/);
  const tampered = mkdtempSync(join(tmpdir(), "axis-onnx-tampered-"));
  t.after(() => { try { rmSync(tampered, { recursive: true, force: true }); } catch { } });
  writeFileSync(join(tampered, "model.onnx"), "not the project OCR model");
  const bad = run(blank, tampered);
  assert.notEqual(bad.status, 0);
  assert.match(bad.stderr, /unrecognized OCR asset/);
});
