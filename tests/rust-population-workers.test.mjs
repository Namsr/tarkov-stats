import assert from "node:assert/strict";
import test from "node:test";
import { rustCohortBinary, syntheticCohortRows } from "./fixtures/rust-cohort-data.mjs";
import { assertSeasonalPopulationParity, createSeasonalPopulationFixture, seasonalPopulationRows,
  SEASONAL_TEST_CYCLE as cycle } from "./fixtures/rust-seasonal-population-data.mjs";

test("Next GETs dispatch population jobs to the selected worker without changing responses", async t => {
  const prior = { ...process.env };
  const fixture = await createSeasonalPopulationFixture();
  const { stopCohortWorkersForTests } = await import("../lib/cohort-worker.ts");
  t.after(async () => {
    stopCohortWorkersForTests();
    await fixture.cleanup();
    for (const key of Object.keys(process.env)) if (!(key in prior)) delete process.env[key];
    Object.assign(process.env, prior);
  });
  const now = Date.now();
  fixture.seed(seasonalPopulationRows(61, now), now);
  for (const mode of ["regular", "pve"]) fixture.seedPlayers(syntheticCohortRows(61), now, mode);
  Object.assign(process.env, {
    NODE_ENV: "test", AVERAGE_PUBLICATIONS_ENABLED: "false", RUST_COHORT_BIN: rustCohortBinary(),
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: cycle, SEASONAL_STARTS_AT: "2020-01-01",
    SEASONAL_ENDS_AT: "", SEASONAL_COLLECTION_SOURCE: "operator", SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/pvp-season/{aid}.json",
  });
  const { NextRequest } = await import("next/server");
  const { resetDynamicAverageCacheForTests } = await import("../lib/average-dynamic-cache.ts");
  const { GET: average } = await import("../app/api/seasonal/average/route.ts");
  const { GET: metrics } = await import("../app/api/average/metrics/route.ts");
  const jobs = [];
  t.mock.method(console, "info", line => {
    if (typeof line !== "string" || !line.includes('"cohort_job_v1"')) return;
    jobs.push(JSON.parse(line));
  });
  async function compare(get, path, kind) {
    const read = async backend => {
      process.env.AVERAGE_METRICS_BACKEND = process.env.SEASONAL_AVERAGE_BACKEND = backend;
      resetDynamicAverageCacheForTests();
      const before = jobs.length;
      const response = await get(new NextRequest("https://tarkovstats.ru" + path));
      assert.equal(response.status, 200, path);
      assert.equal(response.headers.get("x-average-source"), "dynamic");
      assert.equal(jobs.length, before + 1);
      assert.equal(jobs.at(-1).kind, kind);
      assert.equal(jobs.at(-1).backend, backend);
      assert.equal(jobs.at(-1).outcome, "success");
      return response.json();
    };
    const expected = await read("typescript");
    assertSeasonalPopulationParity(await read("rust"), expected, path);
  }
  for (const statistic of ["median", "trimmed_mean"]) for (const period of ["all", "90d"]) {
    const query = "statistic=" + statistic + "&period=" + period;
    for (const mode of ["regular", "pve", "seasonal"]) {
      const suffix = mode === "seasonal" ? "&cycle=" + cycle : "";
      await compare(metrics, "/api/average/metrics?mode=" + mode + suffix + "&" + query, "average_metrics");
    }
    await compare(average, "/api/seasonal/average?cycle=" + cycle + "&min=10&metric=kd_ratio&" + query, "seasonal_average");
  }
});
