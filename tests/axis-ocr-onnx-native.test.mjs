import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import sharp from "sharp";
import { recognizeAxisPhoto } from "../lib/server-axis-ocr.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const library = process.env.RUST_AXIS_TEST_ONNX_LIBRARY;
const assets = resolve("assets", "axis-ocr");
const requiresLibrary = { skip: library ? false : "requires an explicitly supplied official native ONNX Runtime library and axis-ocr-onnx feature" };
async function frame({ width = 1200, height = 425, foreground = "#e3e1df", offset = 0 } = {}) {
  const scale = width / 1584, rect = (x, y, w, h, fill) =>
    "<rect x='" + x + "' y='" + y + "' width='" + w + "' height='" + h + "' fill='" + fill + "'/>";
  const text = (x, y, value, size = 25) => "<text x='" + x + "' y='" + y + "' fill='" + foreground
    + "' font-family='DejaVu Sans' font-size='" + size + "'>" + value + "</text>";
  const min = rect(0, 0, 1584, 600, "#14161a") + rect(0, 160, 1584, 3, "#858687")
    + rect(0, 192, 1584, 2, "#888b8d") + rect(792, 162, 2, 351, "#53575a");
  const glyphs = Array.from({ length: 5 }, (_, ix) => {
    const y = 257 + ix * 60;
    return [text(111, y, "PLAYER_" + (offset + ix)), text(903, y, "TEST_" + (offset + ix + 5)),
      ...[632, 683, 731, 1429, 1477, 1529].map((x, i) => text(x, y, (offset + ix + i * 2) % 17, 26))].join("");
  }).join("");
  const input = Buffer.from("<svg xmlns='http://www.w3.org/2000/svg' width='" + width + "' height='"
    + height + "'><g transform='scale(" + scale + ")'>" + min + glyphs + text(741, 35, "3", 29)
    + text(814, 35, "1", 29) + "</g></svg>");
  const png = await sharp(input).png().toBuffer();
  const raw = await sharp(png).ensureAlpha().raw().toBuffer();
  return { data: png, raw, width, height, revision: "a".repeat(64) };
}
function run(image, files = assets) {
  return spawnSync(rustBackendBinary(), ["recognize-axis-ocr", resolve(library), files], {
    input: JSON.stringify({ width: image.width, height: image.height, rgba: image.raw.toString("base64") }),
    env: { ...process.env, PATH: "" }, encoding: "utf8", timeout: 15000, maxBuffer: 8 * 1024 * 1024,
  });
}
function same(actual, expected, path = "") {
  if (typeof expected === "number" && (path.includes("Confidence") || path.endsWith("confidence"))) {
    assert.equal(typeof actual, "number", path);
    assert.ok(Math.abs(actual - expected) < 0.000025, path + " " + actual + " vs " + expected);
    return;
  }
  if (expected !== null && typeof expected === "object") {
    assert.deepEqual(Object.keys(actual).sort(), Object.keys(expected).sort(), path);
    for (const [k,v] of Object.entries(expected)) same(actual[k], v, path + "." + k);
  } else assert.equal(actual, expected, path);
}
test("native Rust ONNX matches the existing server OCR across all regions of synthetic scoreboards", requiresLibrary, async () => {
  for (const p of [{}, { width: 1400, height: 495, offset: 7, foreground: "#ccd2db" }]) {
    const image = await frame(p);
    const old = await recognizeAxisPhoto(image);
    const cmd = run(image);
    assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
    const actual = JSON.parse(cmd.stdout);
    same(actual, old);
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
  t.after(() => rmSync(tampered, { recursive: true, force: true }));
  writeFileSync(join(tampered, "model.onnx"), "not the project OCR model");
  const bad = run(blank, tampered);
  assert.notEqual(bad.status, 0);
  assert.match(bad.stderr, /unrecognized OCR asset/);
});
