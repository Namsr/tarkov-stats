import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { axisOcrRegions, detectAxisScoreboard, isAxisScoreboardCandidate } from "../lib/axis-ocr-layout.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function render(width, height, { left = 0, top = 0, panel = width, seam = 1, horizontal = true,
  rows = true, alpha = 255, margin = 0 } = {}) {
  const scale = panel / 1584, data = Buffer.alloc(width * height * 4);
  const px = (x, y, rgb, a = alpha) => {
    if (x < 0 || y < 0 || x >= width || y >= height) return;
    data.set([...rgb, a], (y * width + x) * 4);
  };
  for (let i = 0; i < data.length; i += 4) {
    data[i] = 15; data[i + 1] = 20; data[i + 2] = 22; data[i + 3] = 255;
  }
  const rule = Math.round(top + 160 * scale);
  if (horizontal) for (let x = left; x < left + panel + margin; x++) {
    for (let dy = -1; dy <= 1; dy++) px(x, rule + dy, [136, 138, 140]);
    px(x, rule + Math.round(32 * scale), [135, 136, 139]);
  }
  const x = Math.round(left + panel / 2);
  for (let y = rule + 2; y < Math.ceil(top + 513 * scale); y++) {
    if (y % 10 >= seam * 10) continue;
    px(x, y, [52, 52, 52]);
  }
  if (rows) for (const center of [243, 303, 363, 423, 483]) for (const start of [110, 640, 940, 1490]) {
    const rectX = Math.round(left + start * scale), rectY = Math.round(top + (center - 7) * scale);
    for (let dx = 0; dx < Math.round(26 * scale); dx++) for (let dy = 0; dy < Math.round(20 * scale); dy++)
      px(rectX + dx, rectY + dy, [220, 221, 225]);
  }
  return { width, height, data };
}
function exact(image) {
  const cmd = spawnSync(rustBackendBinary(), ["axis-ocr-layout"], {
    input: JSON.stringify({ width: image.width, height: image.height, rgba: image.data.toString("base64") }),
    encoding: "utf8", env: { ...process.env, PATH: "" }, timeout: 5000,
  });
  assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
  const crop = detectAxisScoreboard(image);
  assert.deepEqual(JSON.parse(cmd.stdout), { crop, candidate: isAxisScoreboardCandidate(image),
    regions: crop ? axisOcrRegions(crop) : null });
  return { crop, candidate: isAxisScoreboardCandidate(image) };
}
test("native scoreboard crop and 42 Paddle regions match TypeScript across scales and margins", () => {
  for (const [width, height, p] of [
    [800, 390, { left: 21, top: 8, panel: 730 }],
    [990, 420, { left: 55, top: 45, panel: 862, margin: 4 }],
    [1560, 670, { left: 108, top: 95, panel: 1280, margin: 3 }],
    [1220, 610, { left: 75, top: 130, panel: 1110, seam: 0.6 }],
  ]) assert.ok(exact(render(width, height, p)).crop, JSON.stringify(p));
});
test("native layout retains only the same faint candidates and rejects blank or unrelated images", () => {
  for (const options of [{ seam: 0.2 }, { rows: false }, { alpha: 50 }, { horizontal: false }, { panel: 220 }])
    exact(render(820, 420, options));
  assert.deepEqual(exact({ width: 100, height: 100, data: Buffer.alloc(40_000, 32) }), { crop: null, candidate: false });
  assert.deepEqual(exact({ width: 17, height: 17, data: Buffer.alloc(1) }), { crop: null, candidate: false });
});
