import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const directory = process.argv[2];
assert.ok(directory, "provide the report directory");
const samples = [];
const resources = [];
const expected = new Set(["regular", "pve", "arena"].flatMap(mode =>
  [[100, 200], [500, 4500]].flatMap(([min, max]) =>
    ["miss", "hit"].map(cache => `${mode}|${min}|${max}|${cache}`))));
const payloads = new Map();

function series(round, backend) {
  const report = JSON.parse(readFileSync(join(directory, `${round}-${backend}.json`), "utf8"));
  assert.equal(report.variant, backend);
  assert.equal(report.backend, backend === "rust-filter" ? "rust" : backend);
  assert.equal(report.smoke, false);
  assert.equal(report.rows, 30_000);
  assert.equal(report.pauseMs, 125);
  assert.equal(report.iterations, 32);
  assert.equal(report.cases.length, expected.size);
  const counters = report.containerResources;
  assert.ok(counters.available, JSON.stringify(counters));
  assert.equal(counters.memoryEvents.oomKill, 0);
  assert.equal(counters.memory.maxBytes, 384 * 1024 ** 2);
  assert.equal(counters.memory.swapMaxBytes, 0);
  assert.equal(counters.cpu.quotaUs / counters.cpu.periodUs, 0.5);
  resources.push({ round, backend, cpuUs: counters.cpu.usageUs, peakBytes: counters.memory.peakBytes });

  const result = new Map();
  for (const group of report.cases) {
    const key = [group.mode, group.range.minHours, group.range.maxHours, group.cache].join("|");
    assert.ok(expected.has(key) && !result.has(key), key);
    assert.equal(group.samples.length, 32);
    for (const item of [group.first, ...group.samples]) {
      assert.match(item.hash, /^[a-f0-9]{64}$/);
      assert.equal(item.hash, group.first.hash);
      assert.equal(item.cacheControl, "no-store");
      assert.ok(Number.isFinite(item.elapsedMs) && item.elapsedMs > 0);
    }
    const identity = key.slice(0, key.lastIndexOf("|"));
    if (!payloads.has(identity)) payloads.set(identity, group.first.hash);
    assert.equal(group.first.hash, payloads.get(identity), key);
    const sorted = group.samples.map(item => item.elapsedMs).sort((a, b) => a - b);
    assert.equal(group.p50Ms, sorted[15]);
    assert.equal(group.p95Ms, sorted[30]);
    result.set(key, { firstMs: group.first.elapsedMs, p50Ms: group.p50Ms, p95Ms: group.p95Ms });
  }
  return result;
}

for (const round of [1, 2]) {
  const ts = series(round, "typescript");
  const rust = series(round, "rust");
  const filter = series(round, "rust-filter");
  for (const key of expected) samples.push({ round, case: key, typescript: ts.get(key), rust: rust.get(key), rustFilter: filter.get(key) });
}
process.stdout.write(JSON.stringify({ samples, resources }, null, 2) + "\n");
