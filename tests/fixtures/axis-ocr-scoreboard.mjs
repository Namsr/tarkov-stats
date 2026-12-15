import assert from "node:assert/strict";
import sharp from "sharp";

export async function axisScoreboardFrame({ width = 1200, height = 425, foreground = "#e3e1df", offset = 0 } = {}) {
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
export function compareRecognition(actual, expected, path = "", confidenceTolerance = 0.000025) {
  if (typeof expected === "number" && (path.includes("Confidence") || path.endsWith("confidence"))) {
    assert.equal(typeof actual, "number", path);
    assert.ok(Math.abs(actual - expected) < confidenceTolerance, path + " " + actual + " vs " + expected);
    return;
  }
  if (expected !== null && typeof expected === "object") {
    assert.deepEqual(Object.keys(actual).sort(), Object.keys(expected).sort(), path);
    for (const [k,v] of Object.entries(expected)) compareRecognition(actual[k], v, path + "." + k, confidenceTolerance);
  } else assert.equal(actual, expected, path);
}
