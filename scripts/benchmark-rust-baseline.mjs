import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { createCohortFixture, rustCohortBinary, syntheticCohortRows } from "../tests/fixtures/rust-cohort-data.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";

const variant = process.argv[2];
const backend = variant === "rust-filter" ? "rust" : variant;
const smoke = process.argv[3] === "--smoke";
assert.ok(["typescript", "rust"].includes(backend), "select one backend per process");
assert.ok(smoke || process.platform === "linux", "run measurements in isolated Linux containers");
const rows = smoke ? 500 : 30_000;
const iterations = smoke ? 2 : 32;
const pauseMs = smoke ? 0 : 125;
const modes = ["regular", "pve", "arena"];
const ranges = [{ minHours: "100", maxHours: "200" }, { minHours: "500", maxHours: "4500" }];
process.env.BASELINE_COHORT_BACKEND = backend;
process.env.RUST_COHORT_BIN = rustCohortBinary();
process.env.OBSERVABILITY_SAMPLE_RATE = "0";
process.env.AVERAGE_PUBLICATIONS_ENABLED = "true";
process.env.TRUSTED_IP_HEADER = "x-real-ip";

const fixture = await createCohortFixture("rust-baseline-benchmark-");
for (const [index, mode] of modes.entries()) {
  fixture.seed(syntheticCohortRows(rows), 1_790_000_000_000, mode);
  const statement = mode === "regular"
    ? fixture.db.prepare("UPDATE players SET pmc_kills_per_raid = kills_per_raid")
    : fixture.db.prepare("UPDATE mode_players SET pmc_kills_per_raid = kills_per_raid * ? WHERE mode = ?");
  if (mode === "regular") statement.run();
  else statement.run(index + 1, mode);
}
const { GET } = await import("../app/api/baseline/route.ts");
const { NextRequest } = await import("next/server");
const { resetDynamicAverageCacheForTests } = await import("../lib/average-dynamic-cache.ts");
const { stopCohortWorkersForTests } = await import("../lib/cohort-worker.ts");
const { getAnalyticsStore } = await import("../lib/admin/analytics-db.ts");
const { writeStatisticsResponse } = await import("../lib/average-publication.ts");
await getAnalyticsStore();
await writeStatisticsResponse("benchmark-initialize", {}, Date.now());
const cacheDb = new DatabaseSync(process.env.AVERAGE_PUBLICATION_SQLITE_PATH);

function clearResponseCache() {
  resetDynamicAverageCacheForTests();
  cacheDb.exec("DELETE FROM statistics_response_cache");
}

const jobs = [];
const oldInfo = console.info;
const oldLog = console.log;
const realFetch = globalThis.fetch;
// Any unexpected external IO is a failure, even in the local functional smoke.
globalThis.fetch = () => { throw new Error("baseline must use the private fixture"); };
console.log = (...args) => console.error(...args);
console.info = (line, ...rest) => {
  if (typeof line !== "string" || !line.startsWith('{"event":"cohort_job_v1"')) {
    console.error(line, ...rest);
    return;
  }
  jobs.push(JSON.parse(line));
};

let requestCount = 0;
const server = createServer(async (request, response) => {
  try {
    const octet = requestCount++;
    const clientIp = `198.18.${Math.floor(octet / 250)}.${1 + octet % 250}`;
    const result = await GET(new NextRequest(`http://127.0.0.1${request.url}`, {
      headers: { "x-real-ip": clientIp },
    }));
    response.writeHead(result.status, Object.fromEntries(result.headers));
    response.end(Buffer.from(await result.arrayBuffer()));
  } catch (error) {
    response.writeHead(500).end(String(error));
  }
});

function sorted(value) {
  if (Array.isArray(value)) return value.map(sorted);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(Object.keys(value).sort().map(key => [key, sorted(value[key])]));
  }
  return value;
}

function percentile(values, fraction) {
  const ordered = [...values].sort((a, b) => a - b);
  return ordered[Math.ceil(ordered.length * fraction) - 1];
}

const cases = [];
try {
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  async function request(mode, range, expectCompute, expectedHash) {
    const before = jobs.length;
    const url = `${origin}/api/baseline?${new URLSearchParams({ mode, ...range })}`;
    const start = performance.now();
    const response = await realFetch(url);
    const body = await response.json();
    const elapsedMs = performance.now() - start;
    assert.equal(response.status, 200, JSON.stringify(body));
    assert.match(response.headers.get("content-type") ?? "", /^application\/json\b/);
    const cacheControl = response.headers.get("cache-control");
    assert.equal(cacheControl, "no-store");
    assert.equal(response.headers.get("x-statistics-stale"), "0");
    assert.match(response.headers.get("x-statistics-generated-at") ?? "", /^\d+$/);
    assert.ok(Number.isInteger(body.n) && body.n > 0 && body.metrics.pmc_kills_per_raid.n > 0, `empty fixture for ${mode}: ${JSON.stringify(body)}`);
    const hash = createHash("sha256").update(JSON.stringify(sorted(body))).digest("hex");
    if (expectedHash) assert.equal(hash, expectedHash);
    assert.equal(jobs.length - before, Number(expectCompute));
    const job = expectCompute ? jobs[before] : undefined;
    if (job) {
      assert.equal(job.kind, "baseline");
      assert.equal(job.outcome, "success");
      assert.equal(job.backend, backend);
      assert.equal(job.fallback_from, undefined);
    }
    return { hash, cacheControl, elapsedMs: smoke ? null : elapsedMs, workerMs: smoke ? null : job?.worker_ms };
  }

  for (const mode of modes) for (const range of ranges) {
    if (!smoke) stopCohortWorkersForTests();
    clearResponseCache();
    const first = await request(mode, range, true);
    for (const cache of ["miss", "hit"]) {
      // Warmup separates the first worker request from steady-state measurements.
      clearResponseCache();
      await request(mode, range, true, first.hash);
      const samples = [];
      for (let i = 0; i < iterations; i++) {
        await delay(pauseMs);
        if (cache === "miss") clearResponseCache();
        const sample = await request(mode, range, cache === "miss", first.hash);
        assert.equal(sample.cacheControl, first.cacheControl);
        samples.push(sample);
      }
      const elapsed = samples.map(sample => sample.elapsedMs);
      cases.push({ mode, range, cache, first, samples,
        p50Ms: smoke ? null : percentile(elapsed, 0.50),
        p95Ms: smoke ? null : percentile(elapsed, 0.95) });
    }
  }
} finally {
  stopCohortWorkersForTests();
  await new Promise(resolve => server.close(resolve));
  cacheDb.close();
  fixture.db.close();
  globalThis.fetch = realFetch;
  console.info = oldInfo;
  console.log = oldLog;
}
process.stdout.write(JSON.stringify({ backend, variant, smoke, rows, iterations, pauseMs, cases,
  containerResources: smoke ? null : snapshotContainerResources() }, null, 2) + "\n");
