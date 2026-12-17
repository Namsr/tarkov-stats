import assert from "node:assert/strict";
import { BACKENDS, MEMORY_BYTES, buildOwnerPlan } from "./benchmark-rust-http-hosted.mjs";
import { verifyHosted } from "./seasonal-hosted-admission.mjs";

const SCENARIOS = ["matched", "population"].flatMap((kind) => ["median", "trimmed_mean"].flatMap((statistic) =>
  [["miss", 1], ["miss", 4], ["hit", 4]].map(([cache, concurrency]) => `${kind}/${statistic}/${cache}/${concurrency}`)));
const scenarioKey = (row) => `${row.scenario}/${row.statistic}/${row.cache}/${row.concurrency}`;
function timing(value, samples, label) {
  assert.equal(value.samples, samples, `${label} sample count`);
  if (!samples) { assert.equal(value.p50Ms, null); assert.equal(value.p95Ms, null); assert.equal(value.maxMs, null); return; }
  assert.ok(Number.isFinite(value.p50Ms) && value.p50Ms >= 0, label);
  assert.ok(Number.isFinite(value.p95Ms) && value.p95Ms >= value.p50Ms, label);
  assert.ok(Number.isFinite(value.maxMs) && value.maxMs >= value.p95Ms, label);
}
export function validateRun(report, inspect, backend, repetition) {
  assert.equal(report.formatVersion, 2); assert.equal(report.benchmark, "hosted-seasonal-http");
  assert.equal(report.backend, backend); assert.equal(report.repetition, repetition);
  const workerBackend = backend === "typescript" ? "typescript" : "rust";
  assert.equal(report.workerBackend, workerBackend);
  assert.match(report.environment.sourceRevision, /^[0-9a-f]{40}$/);
  assert.equal(inspect.sourceRevision, report.environment.sourceRevision);
  assert.deepEqual(report.methodology.backendOrder, repetition === 1 ? BACKENDS : [...BACKENDS].reverse());
  assert.equal(report.methodology.upstream, backend === "rust" ? "web:3001" : "web:3000");
  const count = report.methodology.iterations;
  assert.ok(Number.isSafeInteger(count) && count >= 4 && count <= 100);
  const rows = report.fixture.peerAccounts;
  assert.ok(Number.isSafeInteger(rows) && rows >= 5000 && rows <= 1_000_000);
  const plan = buildOwnerPlan(rows, count);
  assert.equal(report.fixture.synthetic, true); assert.equal(report.fixture.owners, plan.owners.length);
  assert.equal(report.fixture.totalAccounts, rows + plan.owners.length);
  assert.equal(report.fixture.ownerPlanSha256, plan.sha256);
  assert.equal(report.diagnostics.requests, 21 + 12 * count);
  assert.equal(report.diagnostics.workerJobs, plan.owners.length);
  assert.equal(report.diagnostics.errorRequests, 0); assert.equal(report.diagnostics.failedJobs, 0);
  assert.deepEqual(report.analytics, { schemaInitializedBeforeServers: true, rows: 21 + 12 * count,
    misses: plan.owners.length, hits: 4 * count, validatedOwnerCacheCounts: true });
  const startup = report.startup;
  assert.equal(startup.filter((event) => event.event === "web_critical_process_v1" && event.name === "Next.js").length, 1);
  assert.equal(startup.filter((event) => event.event === "web_critical_process_v1" && event.name === "Rust API").length, backend === "rust" ? 1 : 0);
  assert.equal(startup.filter((event) => event.event === "rust_api_ready").length, backend === "rust" ? 1 : 0);
  for (const event of startup.filter((event) => event.event === "web_critical_process_v1")) assert.ok(Number.isSafeInteger(event.pid) && event.pid > 0);
  const cold = report.cold;
  assert.equal(cold.cache, "miss"); assert.equal(cold.concurrency, 1); assert.deepEqual(cold.errors, []);
  timing(cold.http, 1, "cold HTTP"); timing(cold.server, 1, "cold server");
  assert.equal(cold.workerJobs, 1); assert.equal(cold.cacheHits, 0); assert.deepEqual(cold.workerBackends, [workerBackend]);
  assert.equal(cold.durableWriteAcknowledged, true); assert.equal(cold.generations[0].aid, plan.cold.aid);
  assert.deepEqual(report.results.map(scenarioKey).sort(), [...SCENARIOS].sort());
  const timedMissIds = new Set([plan.cold.aid]);
  for (const result of report.results) {
    assert.deepEqual(result.errors, []); timing(result.http, count, "HTTP"); timing(result.server, count, "server");
    const miss = result.cache === "miss";
    assert.equal(result.workerJobs, miss ? count : 0); assert.equal(result.cacheHits, miss ? 0 : count);
    assert.deepEqual(result.workerBackends, miss ? [workerBackend] : []);
    // Every successful compute exposes these fields in both real transports.
    timing(result.queue, miss ? count : 0, "queue"); timing(result.worker, miss ? count : 0, "worker");
    assert.equal(result.responseBytes.length, count);
    assert.ok(result.responseBytes.every((bytes) => Number.isSafeInteger(bytes) && bytes > 0));
    assert.equal(result.generations.length, count);
    const group = plan.groups.find(({ kind, statistic }) => kind === result.scenario && statistic === result.statistic);
    const expected = miss ? group[`miss${result.concurrency}`] : Array.from({ length: count }, (_, i) => group.hits[i % 4]);
    const generations = new Map();
    result.generations.forEach(({ aid, generatedAt }, index) => {
      assert.equal(aid, expected[index].aid); assert.match(generatedAt, /^\d+$/); assert.ok(Number(generatedAt) > 0);
      if (miss) { assert.ok(!timedMissIds.has(aid)); timedMissIds.add(aid); }
      else if (generations.has(aid)) assert.equal(generatedAt, generations.get(aid));
      generations.set(aid, generatedAt);
    });
  }
  verifyHosted(report, inspect);
  const resources = report.containerResources;
  assert.ok(resources.available, `cgroup counters unavailable: ${resources.reason}`); assert.equal(resources.version, 2);
  assert.equal(resources.memory.maxBytes, MEMORY_BYTES); assert.equal(resources.memory.maxUnlimited, false);
  assert.equal(resources.memory.swapMaxBytes, 0); assert.equal(resources.memory.swapUnlimited, false);
  assert.equal(resources.cpu.quotaUs / resources.cpu.periodUs, 0.5); assert.equal(resources.cpu.unlimited, false);
  assert.equal(resources.memoryEvents.oomKill, 0);
  assert.ok(Number.isSafeInteger(resources.memory.peakBytes) && resources.memory.peakBytes > 0 && resources.memory.peakBytes <= MEMORY_BYTES);
  for (const field of ["usageUs", "userUs", "systemUs"]) assert.ok(Number.isSafeInteger(resources.cpu[field]) && resources.cpu[field] >= 0);
  return report;
}
const change = (baseline, candidate) => ({ deltaMs: Number((candidate - baseline).toFixed(3)),
  changePercent: baseline > 0 ? Number(((candidate / baseline - 1) * 100).toFixed(2)) : null });
export function comparePair(baseline, candidate) {
  assert.equal(baseline.repetition, candidate.repetition);
  assert.equal(baseline.fixture.ownerPlanSha256, candidate.fixture.ownerPlanSha256);
  return baseline.results.map((before) => {
    const after = candidate.results.find((row) => scenarioKey(row) === scenarioKey(before));
    assert.ok(after);
    return { repetition: baseline.repetition, baseline: baseline.backend, candidate: candidate.backend,
      scenario: scenarioKey(before), baselineP50Ms: before.http.p50Ms, candidateP50Ms: after.http.p50Ms,
      p50: change(before.http.p50Ms, after.http.p50Ms), baselineP95Ms: before.http.p95Ms, candidateP95Ms: after.http.p95Ms,
      p95: change(before.http.p95Ms, after.http.p95Ms) };
  });
}
