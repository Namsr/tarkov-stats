import assert from "node:assert/strict";
import { createHash } from "node:crypto";

export function buildSeasonalPopulationPlan(cycle, iterations = 20) {
  assert.ok(typeof cycle === "string" && cycle.trim() === cycle && cycle.length > 0);
  assert.ok(Number.isInteger(iterations) && iterations >= 20 && iterations <= 40);
  let serial = 0;
  const make = scope => {
    const id = ++serial;
    const min = (scope === "selected" ? 2000 : 0) + id / 10000;
    const max = scope === "selected" ? 6000 : null;
    const params = new URLSearchParams({
      cycle, statistic: "trimmed_mean", period: "all", dimension: "hours", metric: "players", min: String(min),
    });
    if (max !== null) params.set("max", String(max));
    return {
      id, path: "/api/seasonal/average?" + params,
      key: JSON.stringify(["seasonal", cycle, "all", "trimmed_mean", "hours", "players", min, max]),
    };
  };
  const groups = ["selected", "context"].map(scope => {
    const prime = make(scope);
    return { scope, prime, misses: Array.from({ length: iterations }, () => make(scope)),
      hits: Array.from({ length: iterations }, () => prime) };
  });
  const distinct = groups.flatMap(({ prime, misses }) => [prime, ...misses]);
  assert.equal(new Set(distinct.map(input => input.key)).size, distinct.length);
  return { groups, sha256: createHash("sha256").update(JSON.stringify(groups)).digest("hex") };
}

function timing(samples) {
  assert.ok(samples.length >= 20);
  const values = samples.map(sample => sample.totalMs);
  assert.ok(values.every(value => Number.isFinite(value) && value >= 0));
  values.sort((left, right) => left - right);
  return { n: values.length, p50Ms: values[Math.ceil(values.length * .50) - 1],
    p95Ms: values[Math.ceil(values.length * .95) - 1] };
}

export function validateSeasonalGroup(plan, output, assertParity) {
  const { prime, misses, hits } = output;
  const requests = [[plan.prime, prime, "miss"],
    ...plan.misses.map((input, i) => [input, misses[i], "miss"]),
    ...plan.hits.map((input, i) => [input, hits[i], "hit"])];
  assert.equal(misses.length, plan.misses.length);
  assert.equal(hits.length, plan.hits.length);
  for (const [input, sample, cache] of requests) {
    assert.equal(sample.path, input.path);
    assert.equal(sample.status, 200);
    assert.match(sample.generation, /^[1-9]\d*$/);
    assert.equal(sample.event.operation, "average");
    assert.equal(sample.event.mode, "seasonal");
    assert.equal(sample.event.status, 200);
    assert.equal(sample.event.outcome, "success");
    assert.equal(sample.event.source, "dynamic");
    assert.equal(sample.event.cache, cache);
    assert.equal(sample.body.mode, "seasonal");
    assert.equal(sample.body.cycleId, JSON.parse(input.key)[1]);
    assert.ok(sample.body.averages?.n > 20);
    assert.equal(sample.durableKey, JSON.stringify([input.key, 0]));
    assertParity(sample.durableBody, sample.body);
    if (cache === "hit") {
      assert.equal(sample.generation, prime.generation);
      assertParity(sample.body, prime.body);
    }
  }
  return { misses: timing(misses), hits: timing(hits) };
}

export function compareSeasonalRuns(plan, next, rust, assertParity) {
  assert.equal(next.backend, "typescript");
  assert.equal(rust.backend, "rust");
  assert.equal(next.revision, rust.revision);
  assert.equal(next.imageId, rust.imageId);
  assert.match(next.revision, /^[a-f0-9]{40}$/);
  assert.match(next.imageId, /^sha256:[a-f0-9]{64}$/);
  assert.equal(next.fixtureSha256, rust.fixtureSha256);
  assert.match(next.fixtureSha256, /^[a-f0-9]{64}$/);
  assert.equal(next.planSha256, plan.sha256);
  assert.equal(rust.planSha256, plan.sha256);
  assert.equal(next.groups.length, plan.groups.length);
  assert.equal(rust.groups.length, plan.groups.length);
  return plan.groups.map((group, i) => {
    const [ts, native] = [next.groups[i], rust.groups[i]];
    const before = validateSeasonalGroup(group, ts, assertParity);
    const after = validateSeasonalGroup(group, native, assertParity);
    assertParity(native.prime.body, ts.prime.body);
    for (const key of ["misses", "hits"]) {
      for (let j = 0; j < ts[key].length; j++) assertParity(native[key][j].body, ts[key][j].body);
    }
    return { scope: group.scope, before, after };
  });
}
