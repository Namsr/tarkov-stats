import assert from "node:assert/strict";
import { mkdirSync, rmSync, rmdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import test from "node:test";
import { ARENA_TEST_MODES, createArenaSeasonalFixture, syntheticArenaRows, assertNativeParity } from "./fixtures/rust-arena-seasonal-data.mjs";
import { rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";
import { reference } from "./fixtures/rust-arena-http-launch.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

// Keep these requests independent of the population parity suite above: this
// endpoint has per-aid identities and no standard-publication fast path.
test("Arena cohort opt-in matches the TypeScript GET and shares its durable cache", { timeout: 60000 }, async (t) => {
  const fixture = await createArenaSeasonalFixture("rust-arena-cohort-http-");
  for (const mode of ARENA_TEST_MODES) fixture.seedArena(syntheticArenaRows(100, { arenaMode: mode }));
  fixture.playersDb.exec("CREATE TABLE IF NOT EXISTS arena_profile_sync_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)");
  const setVersion = fixture.playersDb.prepare("INSERT INTO arena_profile_sync_meta VALUES('dynamic_cache_version',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value");
  setVersion.run("3");
  const env = {
    ARENA_COHORT_API_UPSTREAM: "web:3001", ARENA_UI_UPSTREAM: "web:3000", ARENA_COHORT_HTTP_REFERENCE: "true",
    ARENA_COHORT_BACKEND: "typescript", RUST_COHORT_BIN: rustCohortBinary(), OBSERVABILITY_SAMPLE_RATE: "0",
    ADMIN_ANALYTICS_SQLITE_PATH: fixture.directory, NODE_ENV: "production", AVERAGE_PUBLICATIONS_ENABLED: "false",
  };
  const servers = [];
  t.after(async () => {
    for (const server of servers) await server.stop();
    fixture.close();
    assert.equal(dirname(resolve(fixture.directory)), resolve(tmpdir()));
    assert.ok(basename(fixture.directory).startsWith("rust-arena-cohort-http-"));
    try { rmSync(fixture.directory, { recursive: true, force: true }); } catch { /* Windows fixture handles can outlive close. */ }
  });
  async function start(factory, extra = {}) {
    const server = await factory({ ...env, ...extra });
    servers.push(server);
    return server;
  }
  const route = "/api/average/cohort";
  const basic = "mode=arena&aid=1&arenaMode=lastHero";
  const get = async (server, query) => {
    const reply = await fetch(`${server.base}${route}?${query}`, { signal: AbortSignal.timeout(18000) });
    return { status: reply.status, headers: reply.headers, body: await reply.json() };
  };
  const compare = async (query, native, legacy) => {
    const actual = await get(native, query), expected = await get(legacy, query);
    assert.equal(actual.status, expected.status, query);
    assertNativeParity(actual.body, expected.body, query);
    for (const key of ["content-type", "cache-control", "x-statistics-stale", "retry-after"]) {
      assert.equal(actual.headers.get(key), expected.headers.get(key), `${query}: ${key}`);
    }
    assert.match(actual.headers.get("server-timing") ?? "", /(?:^|, )total;dur=\d+$/);
    if (expected.headers.has("x-statistics-generated-at")) {
      assert.match(actual.headers.get("x-statistics-generated-at") ?? "", /^\d+$/);
    } else assert.equal(actual.headers.has("x-statistics-generated-at"), false);
    return actual;
  };
  const legacyCache = join(fixture.directory, "cohort-next.db");
  const nativeCache = join(fixture.directory, "cohort-rust.db");
  const legacy = await start(reference, { AVERAGE_PUBLICATION_SQLITE_PATH: legacyCache });
  const native = await start(startRustBackend, { AVERAGE_PUBLICATION_SQLITE_PATH: nativeCache });
  const disabled = await start(startRustBackend, { ARENA_COHORT_API_UPSTREAM: "web:3000" });
  assert.equal((await fetch(`${disabled.base}${route}?${basic}`)).status, 404);
  assert.equal((await fetch(`${native.base}${route}/batch?${basic}`)).status, 404);
  assert.equal((await fetch(`${native.base}${route}?${basic}`, { method: "HEAD" })).status, 200);
  assert.equal((await fetch(`${native.base}${route}?${basic}`, { method: "OPTIONS" })).headers.get("allow"), "GET, HEAD, OPTIONS");
  assert.equal((await fetch(`${native.base}${route}?${basic}`, { method: "POST" })).status, 405);
  const slash = await fetch(`${native.base}${route}/?${basic}`, { redirect: "manual" });
  assert.equal(slash.status, 308);
  assert.equal(slash.headers.get("location"), `${route}?${basic}`);
  for (const mode of ARENA_TEST_MODES) {
    for (const statistic of ["median", "trimmed_mean"]) {
      const row = await compare(`mode=arena&aid=1&arenaMode=${mode}&statistic=${statistic}`, native, legacy);
      assert.equal(row.status, 200);
      assert.deepEqual(row.body.identity, { aid: 1, mode: "arena", cycleId: "persistent", arenaMode: mode });
    }
  }
  for (const query of [
    `${basic}&cycle=&period=all`,
    "m%6Fde=%61rena&mode=pve&aid=0x1&aid=bad&arenaMode=lastHero&arenaMode=invalid&cycle=%20persistent%20",
    "mode=arena&aid=9007199254740991&arenaMode=overall",
  ]) assert.equal((await compare(query, native, legacy)).status, 200);
  for (const query of [
    `${basic}&period=90d`, `${basic}&dimension=`, `${basic}&center=0`, `${basic}&excludeAid=2`,
    `${basic}&statistic=mean`, `${basic}&cycle=%20`, `${basic}&cycle=Persistent`,
    "mode=arena&aid=9007199254740992&arenaMode=overall", "mode=arena&aid=0&arenaMode=overall",
    "mode=arena&aid=1&arenaMode=invalid", "mode=arena&aid=1",
  ]) assert.equal((await compare(query, native, legacy)).status, 400);

  // A fresh cache hit must not launch a worker, even after switching either way.
  const missingWorker = join(fixture.directory, "missing-worker");
  const rustFromNext = await start(startRustBackend, { AVERAGE_PUBLICATION_SQLITE_PATH: legacyCache, RUST_COHORT_BIN: missingWorker });
  const nextFromRust = await start(reference, { AVERAGE_PUBLICATION_SQLITE_PATH: nativeCache, ARENA_COHORT_BACKEND: "rust", RUST_COHORT_BIN: missingWorker });
  const tsWarm = await get(legacy, basic), rustWarm = await get(native, basic);
  for (const [server, expected] of [[rustFromNext, tsWarm], [nextFromRust, rustWarm]]) {
    const response = await get(server, basic);
    assert.equal(response.status, 200);
    assertNativeParity(response.body, expected.body);
    assert.equal(response.headers.get("x-statistics-generated-at"), expected.headers.get("x-statistics-generated-at"));
    assert.equal(response.headers.get("x-statistics-stale"), "0");
  }
  setVersion.run("4");
  const stale = await get(rustFromNext, basic);
  assert.equal(stale.status, 200);
  assert.equal(stale.headers.get("x-statistics-stale"), "1");
  assert.equal(stale.headers.get("retry-after"), "5");
  assert.equal(stale.headers.get("x-statistics-generated-at"), tsWarm.headers.get("x-statistics-generated-at"));
  const broken = await compare("mode=arena&aid=2&arenaMode=overall", rustFromNext, nextFromRust);
  assert.equal(broken.status, 503);
  assert.equal(broken.body.error, "Failed to compute Arena comparison cohort");

  // Next bootstraps missing SQLite files, so temporarily place a directory at
  // the DB path to force both processes to fail their initial open.
  const blockedPath = join(fixture.directory, "players-not-yet-available.db");
  mkdirSync(blockedPath);
  const missing = { SQLITE_PATH: blockedPath, AVERAGE_PUBLICATION_SQLITE_PATH: join(fixture.directory, "uncached.db") };
  const retryNative = await start(startRustBackend, missing);
  const retryLegacy = await start(reference, missing);
  const unavailable = await compare(basic, retryNative, retryLegacy);
  assert.equal(unavailable.status, 503);
  assert.equal(unavailable.body.error, "Arena comparison storage is unavailable");
  rmdirSync(blockedPath);
  // The legacy handler bootstraps the DB. Neither runtime may cache the null
  // as a success or impose a cooldown on the next cold attempt.
  const bootstrapped = await get(retryLegacy, basic);
  assert.equal(bootstrapped.status, 200);
  assert.equal(bootstrapped.body.reason, "target_unavailable");
  const recovered = await compare(basic, retryNative, retryLegacy);
  assert.equal(recovered.status, 200);
  assert.equal(recovered.headers.get("x-statistics-stale"), "0");
});
