import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import test from "node:test";
import sharp from "sharp";
import { normalizeAxisPhoto } from "../lib/axis-photo-upload.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const library = process.env.RUST_AXIS_TEST_VIPS_LIBRARY;
const needsVips = { skip: library ? false : "requires explicitly supplied libvips 8.18.7 and the axis-ocr-vips feature" };
function normalize(input, path = resolve(library)) {
  return spawnSync(rustBackendBinary(), ["normalize-axis-photo", path], {
    input, env: { ...process.env, PATH: "" }, encoding: "utf8", timeout: 10000, maxBuffer: 16 * 1024 * 1024,
  });
}
function pattern() {
  const width = 151, height = 87, rgba = Buffer.alloc(width * height * 4);
  for (let i = 0; i < width * height; i++) {
    rgba[4 * i] = i * 19 % 255;
    rgba[4 * i + 1] = i * 31 % 255;
    rgba[4 * i + 2] = i * 67 % 255;
    rgba[4 * i + 3] = 100 + i * 53 % 156;
  }
  return sharp(rgba, { raw: { width, height, channels: 4 } });
}
test("native libvips preserves the exact PNG revision for every accepted photo format", needsVips, async () => {
  const samples = [
    ["rgba", await pattern().png().toBuffer()], ["palette", await pattern().png({ palette: true }).toBuffer()],
    ["progressive", await pattern().png({ progressive: true }).toBuffer()],
    ["webp", await pattern().webp({ lossless: true }).toBuffer()],
    ["jpeg", await pattern().jpeg({ quality: 85 }).toBuffer()],
    ["orientation", await pattern().withMetadata({ orientation: 6 }).jpeg().toBuffer()],
    ["greyscale", await pattern().greyscale().toColourspace("b-w").jpeg().toBuffer()],
    ["cmyk", await pattern().toColourspace("cmyk").jpeg().toBuffer()],
    ["16-bit", await pattern().toColourspace("rgb16").png().toBuffer()],
  ];
  for (const [label, input] of samples) {
    const encoded = input.toString("base64"), expected = await normalizeAxisPhoto(encoded);
    const cmd = normalize(encoded);
    assert.equal(cmd.status, 0, label + ": " + cmd.stderr);
    const photo = JSON.parse(cmd.stdout);
    assert.deepEqual(photo, { data: expected.data.toString("base64"), revision: expected.revision,
      width: expected.width, height: expected.height }, label);
  }
});
test("native photo normalization fails closed on unsupported, damaged, oversized and unconfigured input", needsVips, async () => {
  const raw = await pattern().jpeg().toBuffer();
  const valid = raw.toString("base64");
  const malformed = Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>').toString("base64");
  for (const input of ["", "AA", "url-safe_==", malformed, raw.subarray(0, 130).toString("base64")])
    assert.notEqual(normalize(input).status, 0);
  assert.match(normalize("A".repeat(4 * Math.ceil(10 * 1024 * 1024 / 3) + 1)).stderr, /exceeds byte limit/);
  const animationPixels = Buffer.concat([Buffer.alloc(24 * 24 * 3, 32), Buffer.alloc(24 * 24 * 3, 122)]);
  const animation = await sharp(animationPixels, { raw: { width: 24, height: 48, channels: 3, pageHeight: 24 } })
    .webp({ lossless: true }).toBuffer();
  assert.equal((await sharp(animation, { animated: true }).metadata()).pages, 2);
  assert.notEqual(normalize(animation.toString("base64")).status, 0);
  const bytes = await sharp({ create: { width: 5001, height: 4800, channels: 3, background: "#111" } })
    .png().toBuffer();
  assert.match(normalize(bytes.toString("base64")).stderr, /invalid AXIS match photo/);
  assert.match(normalize(valid, "./libvips.so").stderr, /unavailable/);
});
