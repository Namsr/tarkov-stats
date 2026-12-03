// Place alongside the existing benchmark scripts in the isolated production image.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as pause } from "node:timers/promises";
import { openBenchmarkObservers } from "./benchmark-rust-http.mjs";
import { diagnosticStream, stopOwnedChild, validateIsolation } from "./benchmark-rust-persistent-http.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";
import { buildSeasonalPopulationPlan, validateSeasonalGroup } from "./seasonal-population-benchmark-plan.mjs";

async function until(check, abortIfExited, message, ms) {
  const end = performance.now() + ms;
  while (performance.now() < end) {
    abortIfExited();
    if (await check()) return;
    await pause(25);
  }
  assert.fail(message);
}

async function run(backend) {
  assert.match(backend, /^(typescript|rust)$/);
  assert.equal(process.platform, "linux");
  assert.equal(process.env.BENCHMARK_RUST_SEASONAL_POPULATION_ISOLATED, "1");
  assert.equal(process.env.NODE_ENV, "production");
  assert.ok(existsSync("/.dockerenv") && existsSync("server.js"));
  validateIsolation(snapshotContainerResources());

  const revision = process.env.BENCHMARK_SOURCE_REVISION;
  const imageId = process.env.BENCHMARK_IMAGE_ID;
  assert.match(revision, /^[a-f0-9]{40}$/);
  assert.match(imageId, /^sha256:[a-f0-9]{64}$/);

  const { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE: cycle, assertSeasonalPopulationParity } =
    await import("../tests/fixtures/rust-seasonal-population-data.mjs");
  const fixture = await createSeasonalPopulationFixture("rust-seasonal-population-benchmark-");
  const seed = Array.from(seasonalPopulationRows(30000, 1767225600000),
    row => ({ ...row, lifetime_pvp_hours: row.lifetime_pvp_hours + 100 }));
  const fixtureSha256 = createHash("sha256").update(JSON.stringify(seed)).digest("hex");
  try { fixture.seed(seed, 1767225600000); }
  finally { fixture.close(); }

  const { getAnalyticsStore } = await import("../lib/admin/analytics-db.ts");
  const { writeStatisticsResponse } = await import("../lib/average-publication.ts");
  assert.ok(await getAnalyticsStore(), "analytics initialization failed");
  await writeStatisticsResponse("benchmark-initialize", {}, Date.now());
  const { analytics, cache } = openBenchmarkObservers(DatabaseSync, process.env.ADMIN_ANALYTICS_SQLITE_PATH,
    process.env.AVERAGE_PUBLICATION_SQLITE_PATH);
  const plan = buildSeasonalPopulationPlan(cycle);

  const native = backend === "rust";
  const env = {
    ...process.env, PORT: "3000", HOSTNAME: "127.0.0.1", RUST_API_BIND: "127.0.0.1:3001",
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: cycle, SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SEASONAL_COLLECTION_SOURCE: "operator",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
    SEASONAL_API_UPSTREAM: "web:3000", SEASONAL_COHORT_BACKEND: "typescript",
    SEASONAL_POPULATION_API_UPSTREAM: native ? "web:3001" : "web:3000",
    PERSISTENT_POPULATION_API_UPSTREAM: "web:3000", ARENA_UI_UPSTREAM: "web:3000",
    HOME_SHOWCASE_API_UPSTREAM: "web:3000", AXIS_STATISTICS_API_UPSTREAM: "web:3000",
    WEB_BACKGROUND_WORKERS: "false", AVERAGE_PUBLICATIONS_ENABLED: "false", OBSERVABILITY_SAMPLE_RATE: "0",
    TRUSTED_IP_HEADER: "x-benchmark-client",
  };
  delete env.SEASONAL_ENDS_AT;
  const child = spawn(process.execPath, ["scripts/start-web.mjs"], { env, stdio: ["ignore", "pipe", "pipe"] });
  const record = { child, exited: false, error: null, startup: [], jobs: [] };
  record.closed = new Promise(done => {
    child.once("error", error => { record.error = error; });
    child.once("close", (code, signal) => { record.exited = true; done({ code, signal }); });
  });
  for (const stream of [child.stdout, child.stderr]) {
    const collect = diagnosticStream(record);
    stream.on("data", chunk => { process.stderr.write(chunk); collect(chunk); });
  }

  const cancellation = new AbortController();
  const cancel = () => cancellation.abort();
  process.on("SIGTERM", cancel);
  process.on("SIGINT", cancel);
  const check = () => {
    cancellation.signal.throwIfAborted();
    assert.ifError(record.error);
    assert.ok(!record.exited, "production supervisor exited");
  };
  try {
    for (const port of native ? [3000, 3001] : [3000]) {
      await until(async () => {
        try {
          const response = await fetch("http://127.0.0.1:" + port + "/healthz", { signal: AbortSignal.timeout(1000) });
          await response.body?.cancel();
          return response.status === 200;
        } catch { return false; }
      }, check, "production listener did not become ready: " + port, 60000);
    }

    assert.equal(cache.prepare("SELECT COUNT(*) AS n FROM statistics_response_cache").get().n, 1);
    const latest = analytics.prepare("SELECT COALESCE(MAX(id), 0) AS id FROM request_events");
    const subsequent = analytics.prepare("SELECT operation,mode,outcome,status,source,cache,latency_ms FROM request_events WHERE id > ? ORDER BY id LIMIT 2");
    const stored = cache.prepare("SELECT payload_json FROM statistics_response_cache WHERE cache_key=?");
    const base = native ? "http://127.0.0.1:3001" : "http://127.0.0.1:3000";

    async function request(input, expectedCache) {
      check();
      const lastId = latest.get().id;
      const cacheKey = "statistics-v1:" + input.key;
      assert.equal(Boolean(stored.get(cacheKey)), expectedCache === "hit", "unexpected cache state before " + input.path);
      const signal = AbortSignal.any([cancellation.signal, AbortSignal.timeout(35000)]);
      const started = performance.now();
      const response = await fetch(base + input.path, { headers: { "x-benchmark-client": "synthetic-" + input.id }, signal });
      const body = await response.json();
      const totalMs = performance.now() - started;
      assert.equal(response.status, 200, JSON.stringify(body).slice(0, 1024));
      assert.equal(response.headers.get("x-average-source"), "dynamic");
      assert.equal(response.headers.get("x-statistics-stale"), "0");
      assert.equal(response.headers.get("x-seasonal-average-cache"), "next-data");
      const generation = response.headers.get("x-statistics-generated-at");
      let events;
      await until(() => (events = subsequent.all(lastId)).length > 0, check, "missing analytics for " + input.path, 10000);
      assert.equal(events.length, 1);
      const row = stored.get(cacheKey);
      assert.ok(row, "durable cache write missing for " + input.path);
      const saved = JSON.parse(row.payload_json);
      assert.equal(saved.value.status, "ready");
      assert.equal(String(saved.generatedAt), generation);
      return { path: input.path, status: response.status, generation, totalMs, event: events[0], body,
        durableKey: saved.key, durableBody: saved.value.result };
    }

    const groups = [];
    for (const group of plan.groups) {
      const prime = await request(group.prime, "miss");
      const hits = [], misses = [];
      for (const input of group.hits) hits.push(await request(input, "hit"));
      for (const input of group.misses) misses.push(await request(input, "miss"));
      const output = { prime, hits, misses };
      validateSeasonalGroup(group, output, assertSeasonalPopulationParity);
      groups.push(output);
    }
    return { backend, revision, imageId, fixtureSha256, planSha256: plan.sha256, groups };
  } finally {
    try { await stopOwnedChild(record); }
    finally {
      process.off("SIGTERM", cancel);
      process.off("SIGINT", cancel);
      analytics.close();
      cache.close();
    }
  }
}

const report = await run(process.argv[2]);
console.log(JSON.stringify(report));
