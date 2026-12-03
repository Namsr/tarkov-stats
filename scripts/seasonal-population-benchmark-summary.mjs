import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { compareSeasonalRuns, buildSeasonalPopulationPlan } from "./seasonal-population-benchmark-plan.mjs";

const output = process.argv[2];
assert.ok(output, "Specify the container benchmark output directory");
const read = file => JSON.parse(readFileSync(join(output, file), "utf8"));
const { SEASONAL_TEST_CYCLE, assertSeasonalPopulationParity } =
  await import("./payload/tests/fixtures/rust-seasonal-population-data.mjs");
const plan = buildSeasonalPopulationPlan(SEASONAL_TEST_CYCLE);
const results = [1, 2].map(round => {
  const reports = ["typescript", "rust"].map(backend => {
    const stem = "seasonal-round" + round + "-" + backend;
    const run = read(stem + ".json");
    const container = read(stem + ".inspect.json");
    assert.equal(container.sourceRevision, run.revision);
    assert.equal(container.imageId, run.imageId);
    assert.equal(container.exitCode, 0);
    assert.equal(container.oomKilled, false);
    assert.equal(container.network, "none");
    assert.equal(container.readOnly, true);
    assert.equal(container.nanoCpus, 500000000);
    assert.equal(container.memory, 896 * 1024 ** 2);
    assert.equal(container.memorySwap, container.memory);
    return run;
  });
  const [next, rust] = reports;
  return { round, revision: next.revision, imageId: next.imageId, fixtureSha256: next.fixtureSha256,
    results: compareSeasonalRuns(plan, next, rust, assertSeasonalPopulationParity) };
});
for (const key of ["revision", "imageId", "fixtureSha256"]) assert.equal(results[0][key], results[1][key]);
console.log(JSON.stringify({ planSha256: plan.sha256, results }, null, 2));
