import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import test from "node:test";
import { ARENA_TEST_MODES, arenaPopulationJob, createArenaSeasonalFixture, syntheticArenaRows, assertNativeParity } from "./fixtures/rust-arena-seasonal-data.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { reference } from "./fixtures/rust-arena-http-launch.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("Arena batch matches the TS GET across modes, sparse fallback, publication and partial failures", { timeout: 90000 }, async (t) => {
  const fixture = await createArenaSeasonalFixture("rust-arena-batch-");
  const modes = ARENA_TEST_MODES.filter((mode) => mode !== "overall");
  for (const mode of modes) fixture.seedArena(syntheticArenaRows(150, { arenaMode: mode }));
  fixture.seedArena([{ aid: 200, arena_mode: "lastHero", hours: 9999, games_count: 10000 }]);
  const servers = [];
  t.after(async () => {
    for (const server of servers) await server.stop();
    fixture.close();
    assert.equal(dirname(resolve(fixture.directory)), resolve(tmpdir()));
    assert.ok(basename(fixture.directory).startsWith("rust-arena-batch-"));
    try { rmSync(fixture.directory, { recursive: true, force: true }); } catch { /* Windows fixture handles may outlive close. */ }
  });
  const env = {
    ARENA_BATCH_API_UPSTREAM: "web:3001", ARENA_COHORT_API_UPSTREAM: "web:3000",
    ARENA_UI_UPSTREAM: "web:3000", ARENA_COHORT_HTTP_REFERENCE: "batch",
    ARENA_COHORT_BACKEND: "typescript", RUST_COHORT_BIN: rustCohortBinary(), OBSERVABILITY_SAMPLE_RATE: "0",
    ADMIN_ANALYTICS_SQLITE_PATH: fixture.directory, NODE_ENV: "production", AVERAGE_PUBLICATIONS_ENABLED: "false",
  };
  async function start(factory, extra = {}) {
    const server = await factory({ ...env, ...extra });
    servers.push(server);
    return server;
  }
  const route = "/api/average/cohort/batch";
  const basic = "mode=arena&aid=1";
  const get = async (server, query) => {
    const response = await fetch(`${server.base}${route}?${query}`, { signal: AbortSignal.timeout(18000) });
    return { status: response.status, headers: response.headers, body: await response.json() };
  };
  const legacy = await start(reference, { AVERAGE_PUBLICATION_SQLITE_PATH: join(fixture.directory, "next.db") });
  const native = await start(startRustBackend, { AVERAGE_PUBLICATION_SQLITE_PATH: join(fixture.directory, "rust.db") });
  async function compare(query, actualServer = native, expectedServer = legacy) {
    const actual = await get(actualServer, query), expected = await get(expectedServer, query);
    assert.equal(actual.status, expected.status, query);
    assertNativeParity(actual.body, expected.body, query);
    for (const key of ["content-type", "cache-control", "x-statistics-stale", "retry-after"]) {
      assert.equal(actual.headers.get(key), expected.headers.get(key), `${query}: ${key}`);
    }
    assert.match(actual.headers.get("server-timing") ?? "", /(?:^|, )total;dur=\d+$/);
    if (expected.headers.has("x-statistics-generated-at")) assert.match(actual.headers.get("x-statistics-generated-at") ?? "", /^\d+$/);
    else assert.equal(actual.headers.has("x-statistics-generated-at"), false);
    return actual;
  }
  const url = `${native.base}${route}?${basic}`;
  assert.equal((await fetch(`${native.base}/api/average/cohort?${basic}&arenaMode=lastHero`)).status, 404);
  assert.equal((await fetch(url, { method: "HEAD" })).status, 200);
  assert.equal((await fetch(url, { method: "OPTIONS" })).headers.get("allow"), "GET, HEAD, OPTIONS");
  assert.equal((await fetch(url, { method: "POST" })).status, 405);
  const slash = await fetch(`${native.base}${route}/?${basic}`, { redirect: "manual" });
  assert.equal(slash.status, 308);
  assert.equal(slash.headers.get("location"), `${route}?${basic}`);
  for (const statistic of ["trimmed_mean", "median"]) for (const purpose of ["matches", "comparison"]) {
    const row = await compare(`${basic}&statistic=${statistic}&purpose=${purpose}`);
    assert.equal(row.status, 200);
    assert.deepEqual(Object.keys(row.body.cohorts).sort(), [...modes].sort());
    assert.deepEqual(row.body.unavailable, []);
  }
  for (const query of [
    "m%6Fde=%61rena&mode=pve&aid=0x1&aid=bad&arenaModes=%20blastGang,,lastHero,&arenaModes=bad",
    "mode=arena&aid=9007199254740991&arenaModes=checkpoint",
  ]) assert.equal((await compare(query)).status, 200);
  for (const query of ["", "mode=pve&aid=1", "mode=arena&aid=0", "mode=arena&aid=9007199254740992",
    ...["purpose=", "purpose=no", "statistic=mean", "arenaModes=overall", "arenaModes=, ,", "arenaModes=lastHero,lastHero",
      "arenaModes=lastHero,bad"].map((extra) => `${basic}&${extra}`)]) assert.equal((await compare(query)).status, 400);

  const sparse = "mode=arena&aid=200&arenaModes=lastHero,teamFight&statistic=median";
  const fallback = await compare(sparse);
  assert.equal(fallback.body.cohorts.lastHero.strategy, "population");
  assert.equal(fallback.body.cohorts.teamFight.reason, "target_unavailable");
  const { computeCohort } = await import("../lib/cohort-compute.ts");
  const { publishAverageScope, standardArenaVariant } = await import("../lib/average-publication.ts");
  const payload = await computeCohort(arenaPopulationJob());
  payload.sampleN = 321;
  delete payload.averageMatches;
  const old = Date.now() - 24 * 3600000;
  const publish = () => publishAverageScope("arena", new Map([[standardArenaVariant("lastHero", "median"), payload]]), Date.now(), old);
  await publish();
  const pub = { AVERAGE_PUBLICATIONS_ENABLED: "true" };
  const pubNative = await start(startRustBackend, pub), pubLegacy = await start(reference, pub);
  const published = await compare(sparse, pubNative, pubLegacy);
  assert.equal(published.body.cohorts.lastHero.sampleN, 321);
  assert.equal(published.headers.get("x-statistics-stale"), "1");
  assert.equal(published.headers.get("x-statistics-generated-at"), String(old));
  assert.equal((await compare(`${sparse}&purpose=matches`, pubNative, pubLegacy)).body.cohorts.lastHero.sampleN, 151);
  payload.filterIdentity.minMatches = 90;
  await publish();
  assert.equal((await compare(sparse, pubNative, pubLegacy)).body.cohorts.lastHero.sampleN, 151);

  // Only checkpoint is available from the shared durable cache; preserve caller order for misses.
  const path = join(fixture.directory, "partial.db");
  const warm = await start(reference, { AVERAGE_PUBLICATION_SQLITE_PATH: path });
  assert.equal((await get(warm, `${basic}&arenaModes=checkpoint`)).status, 200);
  const brokenEnv = { AVERAGE_PUBLICATION_SQLITE_PATH: path, RUST_COHORT_BIN: join(fixture.directory, "missing-worker"), ARENA_COHORT_BACKEND: "rust" };
  const broken = await start(startRustBackend, brokenEnv), brokenTs = await start(reference, brokenEnv);
  const partial = await compare(`${basic}&arenaModes=teamFight,checkpoint,blastGang`, broken, brokenTs);
  assert.equal(partial.status, 200);
  assert.deepEqual(partial.body.unavailable, ["teamFight", "blastGang"]);
  assert.equal(partial.headers.get("retry-after"), "5");
  assert.equal((await compare("mode=arena&aid=2", broken, brokenTs)).status, 503);
});
