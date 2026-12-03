import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { cases, iterations, measure, revision, rowsPerMode } from "./player-search-benchmark.mjs";
import { distribution, validateIsolation } from "./benchmark-rust-persistent-http.mjs";

function summarize(directory) {
  function read(name) {
    return JSON.parse(readFileSync(join(directory, name + ".json"), "utf8"));
  }

  let identity;
  const summary = [];
  const resources = [];
  const expectedHashes = new Map();
  for (const round of [1, 2]) {
    const reports = {};
    for (const backend of ["typescript", "rust"]) {
      const stem = `player-search-round${round}-${backend}`;
      const report = read(stem);
      const container = read(stem + ".inspect");
      assert.equal(report.revision, revision);
      assert.equal(report.backend, backend);
      assert.equal(report.rowsPerMode, rowsPerMode);
      assert.equal(report.iterations, iterations);
      assert.match(report.imageId, /^sha256:[a-f0-9]{64}$/);
      const key = [report.imageId, report.epochMs];
      identity ??= key;
      assert.deepEqual(key, identity);
      assert.deepEqual([container.sourceRevision, container.imageId], [revision, report.imageId]);
      assert.deepEqual([container.exitCode, container.oomKilled, container.network, container.readOnly], [0, false, "none", true]);
      validateIsolation(report.containerResources);
      assert.equal(report.groups.length, cases.length);
      reports[backend] = report;
      resources.push({ round, backend, cpuUs: report.containerResources.cpu.usageUs,
        peakMemoryBytes: report.containerResources.memory.peakBytes });
    }
    for (const [index, input] of cases.entries()) {
      const row = { round, input };
      for (const backend of ["typescript", "rust"]) {
        const group = reports[backend].groups[index];
        assert.deepEqual(group.input, input);
        assert.equal(group.samples.length, iterations);
        if (!expectedHashes.has(index)) expectedHashes.set(index, group.first.hash);
        for (const sample of [group.first, ...group.samples]) {
          assert.match(sample.hash, /^[a-f0-9]{64}$/);
          assert.equal(sample.hash, expectedHashes.get(index), `round ${round} ${input.mode} ${input.kind}`);
          assert.equal(sample.count, input.count);
          assert.ok(Number.isFinite(sample.totalMs) && sample.totalMs > 0);
          assert.ok(Number.isFinite(sample.startedAfterReadyMs) && sample.startedAfterReadyMs >= 0);
          assert.ok(Number.isSafeInteger(sample.throttledPeriods) && sample.throttledPeriods >= 0);
          assert.ok(Number.isSafeInteger(sample.throttledTimeUs) && sample.throttledTimeUs >= 0);
        }
        const http = distribution(group.samples.map(sample => sample.totalMs));
        assert.deepEqual(group.http, http);
        row[backend] = { firstMs: group.first.totalMs, firstThrottledPeriods: group.first.throttledPeriods,
          ...http, throttledSamples: group.samples.filter(value => value.throttledPeriods > 0).length,
          slowestRequests: group.samples.map((value, i) => ({ index: i + 1, totalMs: value.totalMs,
            startedAfterReadyMs: value.startedAfterReadyMs, throttledPeriods: value.throttledPeriods,
            throttledTimeUs: value.throttledTimeUs })).sort((a, b) => b.totalMs - a.totalMs).slice(0, 3) };
      }
      summary.push(row);
    }
  }
  return { revision, imageId: identity[0], rowsPerMode, iterations, summary, resources };
}

const [mode, directory] = process.argv.slice(2);
const result = mode === "--summarize" ? summarize(directory) : await measure(mode);
process.stdout.write(JSON.stringify(result, null, 2) + "\n");
