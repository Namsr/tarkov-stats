import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { axisOcrDecodeCtc, axisOcrPrepareTensor, parseAxisOcrNumbers } from "../lib/axis-ocr-layout.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

function invoke(input) {
  return spawnSync(rustBackendBinary(), ["axis-ocr-tensor"], {
    input: JSON.stringify(input), encoding: "utf8", env: { ...process.env, PATH: "" },
    maxBuffer: 8 * 1024 * 1024, timeout: 5000,
  });
}
function execute(input) {
  const cmd = invoke(input);
  assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
  return JSON.parse(cmd.stdout);
}
function tensorBytes(array) {
  const buffer = Buffer.alloc(array.length * 4);
  for (let i = 0; i < array.length; i++) buffer.writeFloatLE(array[i], i * 4);
  return buffer;
}
test("native Paddle input matches the TypeScript tensor bit for bit", () => {
  let state = 1799;
  const draw = limit => (state = (Math.imul(state, 1664525) + 1013904223) >>> 0) % limit;
  function verify(width, height, region, fill, kind) {
    const data = Buffer.alloc(width * height * 4);
    for (let i = 0; i < data.length; i += 4) {
      [data[i], data[i + 1], data[i + 2], data[i + 3]] = fill(i / 4);
    }
    const result = execute({ operation: "prepare", kind, width, height, region, rgba: data.toString("base64") });
    const oracle = axisOcrPrepareTensor({ width, height, data }, region, kind);
    assert.deepEqual(result.dims, oracle.dims);
    assert.equal(result.resizedWidth, oracle.resizedWidth);
    assert.deepEqual(result.sourceCrop, oracle.sourceCrop);
    const bytes = Buffer.from(result.tensor, "base64");
    assert.ok(bytes.equals(tensorBytes(oracle.data)), JSON.stringify({ width, height, region, kind }));
  }
  verify(300, 40, { x: 0, y: 0, width: 300, height: 40 }, () => [255, 255, 255, 255], "name");
  verify(400, 5, { x: 0, y: 0, width: 400, height: 5 }, () => [8, 255, 37, 255], "number");
  verify(24, 18, { x: 0, y: 0, width: 24, height: 18 }, i => {
    const x = i % 24, y = Math.floor(i / 24);
    const bright = y === 7 && (x >= 8 && x <= 10 || x >= 21) || x === 14 && y === 5;
    return bright ? [210, 210, 210, 255] : [31, 24, 23, 255];
  }, "name");
  for (let i = 0; i < 10; i++) {
    const width = 15 + draw(36), height = 13 + draw(22);
    const region = { x: 1.25, y: 0.6, width: width - 3, height: height - 2 };
    for (const kind of ["name", "number"])
      verify(width, height, region, () => [draw(255), draw(255), draw(255), draw(255)], kind);
  }
  assert.notEqual(invoke({ operation: "prepare", kind: "number", width: 2, height: 1,
    region: { x: 0, y: 0, width: 3, height: 1 }, rgba: Buffer.alloc(8).toString("base64") }).status, 0);
});
test("native Paddle CTC preserves blank, overlap, confidence, and strict number abstention", () => {
  const dictionary = ["A", "B", "1", "5", "Ж"];
  const classes = dictionary.length + 1;
  for (const winners of [[0, 0, 0], [1, 1, 0, 1, 2, 0], [3, 0, 4], [5, 5, 0, 3], [3]]) {
    const values = new Float32Array(winners.length * classes).fill(0.01);
    winners.forEach((v, i) => { values[i * classes + v] = i / 13 + 0.62; });
    const oracle = axisOcrDecodeCtc(values, winners.length, classes, dictionary);
    const result = execute({ operation: "decode", probabilities: tensorBytes(values).toString("base64"),
      timesteps: winners.length, classes, dictionary });
    assert.deepEqual(result, { ...oracle, counters: parseAxisOcrNumbers(oracle.text, 1) });
  }
  for (const [text, count] of [[" |0\u00a012\u30007| ", 3], ["1:002", 2], ["12O", 1],
    ["12.0", 1], ["10000", 1], ["  ", 1], ["1 1", 1], ["1 1", 2]]) {
    assert.deepEqual(execute({ operation: "counters", text, count }), parseAxisOcrNumbers(text, count));
  }
  const invalid = tensorBytes(new Float32Array([0.3, NaN, 0.1]));
  assert.notEqual(invoke({ operation: "decode", probabilities: invalid.toString("base64"),
    timesteps: 1, classes: 3, dictionary: ["A", "B"] }).status, 0);
});
