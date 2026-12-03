import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { distribution } from "./benchmark-rust-http.mjs";

const directory = process.argv[2];
const payloads = new Map();
const comparison = [];
const resources = [];
const groups = [1, 4, 8].flatMap(sizeMiB => ["miss", "hit"].map(mode => ({ sizeMiB, mode })));

for (const round of [1, 2]) {
  const compared = {};
  for (const backend of ["typescript", "rust"]) {
    const report = JSON.parse(readFileSync(join(directory, `${round}-${backend}.json`), "utf8"));
    assert.equal(report.backend, backend);
    assert.equal(report.smoke, false);
    assert.equal(report.reports.length, groups.length);
    assert.ok(report.resources.available, report.resources.reason);
    assert.equal(report.resources.memory.maxBytes, 512 * 1024 ** 2);
    assert.equal(report.resources.memory.swapMaxBytes, 0);
    assert.equal(report.resources.cpu.quotaUs / report.resources.cpu.periodUs, 0.5);
    assert.equal(report.resources.memoryEvents.oomKill, 0);
    resources.push({ round, backend, cpuUs: report.resources.cpu.usageUs, peakBytes: report.resources.memory.peakBytes });
    compared[backend] = report.reports.map((group, i) => {
      const expected = groups[i];
      assert.deepEqual({ sizeMiB: group.sizeMiB, mode: group.mode }, expected);
      assert.ok(group.payloadBytes >= group.sizeMiB * 1024 ** 2);
      assert.equal(group.samples.length, 32);
      for (const sample of [group.first, ...group.samples]) {
        assert.match(sample.hash, /^[a-f0-9]{64}$/);
        assert.equal(sample.hash, group.first.hash);
        assert.ok(Number.isFinite(sample.elapsedMs) && sample.elapsedMs > 0);
      }
      const signature = [group.first.hash, group.payloadBytes];
      if (!payloads.has(group.sizeMiB)) payloads.set(group.sizeMiB, signature);
      assert.deepEqual(signature, payloads.get(group.sizeMiB));
      const latency = distribution(group.samples.map(row => row.elapsedMs));
      assert.deepEqual(latency, group.readLatency);
      return { initialMs: group.first.elapsedMs, ...latency };
    });
  }
  for (const [i, group] of groups.entries()) {
    comparison.push({ round, ...group, typescript: compared.typescript[i], rust: compared.rust[i] });
  }
}
process.stdout.write(JSON.stringify({ comparison, resources }, null, 2) + "\n");
