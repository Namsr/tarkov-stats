import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import { createCohortFixture, rustCohortBinary } from "./fixtures/rust-cohort-data.mjs";

// The store-served closures are reached from three call sites with two different
// labels. The short-circuit never calls upstream, so it is a hit. The two
// `force && waitForUpstream` fallbacks run only after `getPublicProfile(aid, {
// force: true })` has already bypassed the in-process cache, so they are a
// bypass even though the payload came from the store — and they still report a
// non-zero profile_ms. `origin/main` labelled them `bypass`; a flat `hit` made
// the admin cacheHitRate card count upstream-contacted refreshes as hits.
function assertStoreHitLabelFollowsUpstream(branch, label) {
  const calls = [...branch.matchAll(/storedResponse\(stored\)/g)].map((match) => match.index);
  assert.equal(calls.length, 3, `${label}: expected the short-circuit and both fallbacks`);
  const declared = branch.indexOf("let fetchedUpstream = false;");
  const upstream = branch.indexOf("fetchedUpstream = true;");
  assert.ok(declared >= 0, `${label}: the label needs a flag that starts out unset`);
  assert.ok(declared < calls[0], `${label}: the short-circuit must run before the flag is ever set, so it is a hit`);
  assert.ok(upstream > calls[0], `${label}: the flag is set at the upstream call, after the short-circuit`);
  assert.equal(
    branch.indexOf("fetchedUpstream = true;", upstream + 1),
    -1,
    `${label}: the flag is set exactly once and never reset, so both fallbacks see it`,
  );
  for (const fallback of calls.slice(1)) {
    assert.ok(upstream < fallback, `${label}: every fallback must be reached with the flag already set`);
  }
  const closure = branch.slice(
    branch.indexOf("const storedResponse = async (snapshot:"),
    branch.indexOf("if (stored && !(force && waitForUpstream)) {"),
  );
  assert.match(closure, /cache: fetchedUpstream \? "bypass" : "hit",/);
}

test("regular profile route answers a forced refresh from the store and re-fetches after the response", async () => {
  const source = await readFile("app/api/player/profile/route.ts", "utf8");
  const storedBranch = source.search(/const storedStarted = timing\.now\(\);/);
  const upstreamBranch = source.indexOf("const result = await getPublicProfile(aid, { force });");
  assert.ok(storedBranch >= 0 && upstreamBranch > storedBranch);
  const storedPath = source.slice(storedBranch, upstreamBranch);
  assert.match(storedPath, /getProgressionStore\("regular"\)/);
  assert.match(storedPath, /await progressionStore\.latest\(aid\)/);
  assert.match(storedPath, /profile: null/);
  assert.match(storedPath, /capture: \{ inserted: false, status: "stored" \}/);
  assert.match(storedPath, /after\(\(\) => refreshStoredRegularProfile\(aid\)\)/);
  assert.match(storedPath, /needsPvpStatsParserRefresh\(snapshot\.stats\)/);
  assert.doesNotMatch(storedPath, /await getPublicProfile/);
  // The snapshot is read unconditionally so the forced path can fall back to it,
  // but it only short-circuits the request when the caller did not ask to wait
  // for upstream.
  assert.doesNotMatch(storedPath, /if \(!force\) \{/);
  assert.match(storedPath, /if \(stored && !\(force && waitForUpstream\)\) \{\s*if \(force\) scheduleForcedProfileRefresh\("regular", aid\);\s*return await storedResponse\(stored\);/);
  // The re-fetch is deferred with after(), so the response never blocks on it.
  assert.match(source, /function scheduleForcedProfileRefresh\([^)]*\): void \{[\s\S]{0,200}after\(\(\) => \(mode === "pve"/);
  assert.match(source, /progressionFlightKey\("regular", "persistent", aid\)/);
  assert.match(source, /singleFlight\(regularBackgroundRefreshes, key/);
  assert.match(source, /getPublicProfile\(aid, \{ force: true \}\)/);
});

test("a forced regular refresh degrades to the stored snapshot instead of 404 or 502", async () => {
  const source = await readFile("app/api/player/profile/route.ts", "utf8");
  const fallback = "if (stored) return await storedResponse(stored);";
  const regular = source.slice(source.indexOf("const storedStarted = timing.now();"));

  // An upstream throw is handled in a try scoped to getPublicProfile, so a
  // failure anywhere else in the request still reaches the 502 instead of being
  // logged as a 200 served from the store.
  const upstreamCall = regular.indexOf("const result = await getPublicProfile(aid, { force });");
  const upstreamCatch = regular.indexOf("} catch {", upstreamCall);
  assert.ok(upstreamCall > 0 && upstreamCatch > upstreamCall, "getPublicProfile needs its own try");
  const scoped = regular.slice(upstreamCall, upstreamCatch);
  assert.ok(scoped.includes("await getPublicProfile(aid, { force })"));
  assert.match(
    regular.slice(upstreamCatch, upstreamCatch + 600),
    new RegExp(`${fallback.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\s*profileMs = timing\\.elapsedMs`),
    "the upstream catch falls back to the store before reporting an upstream failure",
  );
  assert.match(regular.slice(upstreamCatch, upstreamCatch + 600), /return profileFailureResponse\(\);/);

  // A null profile is a separate path from a throw, and also degrades.
  const notFound = regular.indexOf('"Profile not found. It may be private');
  assert.ok(regular.lastIndexOf(fallback, notFound) > regular.lastIndexOf("if (!profile) {", notFound),
    "the 404 branch must fall back to the stored snapshot first");

  // The outer catch no longer degrades: it is reached only when there is no
  // stored snapshot to degrade to.
  const failureHandler = regular.indexOf("const profileFailureResponse = () => {");
  assert.ok(failureHandler >= 0);
  assert.match(regular.slice(failureHandler, upstreamCall), /status: 502, headers: noStore/);
  const outerCatch = regular.lastIndexOf("} catch {");
  assert.ok(outerCatch > notFound, "the later enrichment catch must still exist");
  assert.match(regular.slice(outerCatch), /return profileFailureResponse\(\);/);
  assert.doesNotMatch(regular.slice(outerCatch), /storedResponse\(stored\)/);

  // Only the two genuine failure paths report absence.
  assert.equal(regular.split(fallback).length - 1, 2);

  // The measured upstream latency is kept instead of dropped, so the two
  // labels have to be derived from the flag rather than hardcoded.
  assertStoreHitLabelFollowsUpstream(regular, "regular");
  assert.match(regular, /profileMs: profileMs \?\? \(profileStarted === undefined \? undefined : timing\.elapsedMs\(profileStarted\)\)/);
});

test("cached PvE profiles refresh only when their parser generation is old", async () => {
  const source = await readFile("app/api/player/profile/route.ts", "utf8");
  assert.match(source, /if \(stored && !\(force && waitForUpstream\)\) \{\s*if \(force\) \{\s*scheduleForcedProfileRefresh\("pve", aid\);\s*\} else if \(needsPvpStatsParserRefresh\(stored\.stats\)\) \{\s*after\(\(\) => refreshStoredPveProfile\(aid\)\)/);
  // Same store-served labelling as the regular branch: a hit when nothing went
  // upstream, a bypass on the `force && waitForUpstream` fallbacks.
  assertStoreHitLabelFollowsUpstream(
    source.slice(
      source.indexOf('if (mode === "pve") {'),
      source.indexOf("const storedStarted = timing.now();"),
    ),
    "pve",
  );
  assert.match(source, /getPublicProfile\(aid, \{ force: true, mode: "pve" \}\)/);
  assert.match(source, /pveProfileDecision\(profile\)\.state !== "store"/);
  assert.match(source, /\{ mode: "pve", strict: true \}/);
});

test("achievement-heavy SQL is absent from request paths", async () => {
  for (const path of [
    "app/api/player/profile/route.ts",
    "app/api/average/achievements/route.ts",
    "lib/admin/risk-service.ts",
  ]) {
    const source = await readFile(path, "utf8");
    assert.doesNotMatch(source, /json_each\s*\(/i, path);
    assert.doesNotMatch(source, /WITH\s+expanded\s+AS/i, path);
  }
  const averageAchievements = await readFile("app/api/average/achievements/route.ts", "utf8");
  assert.match(averageAchievements, /getPublishedSeasonalAchievementBaseline/);
  assert.doesNotMatch(averageAchievements, /getSeasonalAchievementBaseline/);
});

test("no player profile error response is cacheable", async () => {
  const source = await readFile("app/api/player/profile/route.ts", "utf8");
  // The client requests this URL with cache: "default", so a cacheable 404 or
  // 5xx would be pinned in the browser and CDN after one transient failure.
  // The point is that every error response is noStore, and this test is what
  // keeps it that way. 12 is the exact number of `{ status: <4xx|5xx>,
  // headers: X }` sites in the route: a lower bound let an unrelated subset
  // satisfy the loop while other sites regressed to profileHeaders, and it
  // would not catch a new error response added with cacheable headers.
  const responses = [...source.matchAll(/status:\s*(4\d\d|5\d\d)\s*,\s*headers:\s*([A-Za-z_$][\w$]*)/g)];
  assert.equal(responses.length, 12, `expected all 12 error responses, found ${responses.length}`);
  for (const [, status, headers] of responses) {
    assert.equal(headers, "noStore", `status ${status} must not be cacheable`);
  }
});

registerHooks({
  resolve(specifier, context, nextResolve) {
    // Real NextRequest/NextResponse; collect the scheduled after() callbacks
    // without starting external refresh or background risk writes in this fixture.
    if (specifier === "next/server") return { shortCircuit: true,
      url: pathToFileURL(resolve("tests/fixtures/favorite-stats-next-shim.mjs")).href };
    return nextResolve(specifier, context);
  },
});

test("stored PvP GET and SSR recover corrupt history and read large snapshots without a TS retry", async t => {
  const fixture = await createCohortFixture("rust-stored-pvp-");
  const { ComputeUnavailableError, ComputeWorker } = await import("../lib/compute-worker.ts");
  const { getProgressionStore, readLatestRegularSnapshot } = await import("../lib/progression-db.ts");
  const { state } = await import("./fixtures/favorite-stats-shim.mjs");
  const { GET } = await import("../app/api/player/profile/route.ts");
  const { NextRequest } = await import("next/server");
  const computeObserved = ComputeWorker.prototype.computeObserved;
  const calls = t.mock.method(ComputeWorker.prototype, "computeObserved", async function (args, ...rest) {
    if (args[0]?.kind !== "stored_pvp_snapshot_v2") return computeObserved.call(this, args, ...rest);
    // This fixture checks the persisted data and route, not how quickly a new
    // low-priority child is scheduled by the shared CI runner. Leave the live
    // 180ms deadline intact; native-compute-worker.test.mjs tests real deadlines.
    const options = this.options;
    assert.equal(options.totalTimeoutMs, 180);
    options.totalTimeoutMs = 3000;
    try {
      return await computeObserved.call(this, args, ...rest);
    } finally {
      options.totalTimeoutMs = 180;
    }
  });
  const fetch = t.mock.method(globalThis, "fetch", () => { throw Error("fixture denies all upstream fetch"); });
  t.after(() => {
    for (const worker of new Set(calls.mock.calls.map(call => call.this))) worker.stop();
    fixture.db.close();
  });
  const newest = Date.now() - 1000;
  const store = await getProgressionStore("regular");
  assert.ok(store);
  for (const aid of [31, 32, 33]) {
    const stats = { nickname: "Synthetic", side: "Usec", level: 25, prestige: 0, experience: 10000,
      hoursPlayed: 1000, totalRaids: 30, pmcRaids: 30, scavRaids: 0, survivedRaids: 15, pmcSurvived: 15,
      deaths: 15, pmcDeaths: 15, totalKills: 30, pmcKills: 30, killedPmc: 15, pvpStatsKnown: true,
      pvpStatsVersion: 1, pvpStatsParserVersion: 100, profileUpdatedAt: newest, padding: "fixture".repeat(aid === 33 ? 20000 : 500) };
    const result = await store.recordSnapshot({ aid, stats, achievementIds: ["proof"], capturedAt: newest, upstreamUpdatedAt: newest });
    assert.ok(result.inserted);
  }
  const progression = new DatabaseSync(process.env.PROGRESSION_SQLITE_PATH);
  t.after(() => progression.close());
  progression.exec(`INSERT INTO progression_snapshots
    (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,achievements,stats_json)
    VALUES('regular','persistent',32,${newest+1},${newest+1},${newest+1},'2026-01-01','[]','bad json')`);
  const binary = rustCohortBinary();
  process.env.RUST_COHORT_BIN = binary;
  async function read(aid, backend) {
    process.env.STORED_PVP_PROFILE_BACKEND = backend;
    const response = await GET(new NextRequest("http://local/api/player/profile?mode=regular&aid=" + aid));
    assert.equal(response.status, 200);
    return response.json();
  }
  for (const aid of [31, 32, 33]) {
    const expected = await read(aid, "typescript");
    assert.equal(expected.capture.status, "stored");
    const count = calls.mock.callCount();
    assert.deepEqual(await read(aid, "rust"), expected);
    const native = calls.mock.calls.slice(count).filter(call => call.arguments[0][0].kind === "stored_pvp_snapshot_v2");
    assert.equal(native.length, 1, "read the real native worker once, without retry");
    assert.equal((await native[0].result)?.aid ?? null, aid);
    assert.deepEqual((await readLatestRegularSnapshot(aid))?.stats, expected.stats);
  }
  // A true miss may use the normal upstream lifecycle. Corrupt-only rows,
  // missing indexes and worker failures must not be misclassified as cold.
  const { readNativeStoredPvpSnapshot } = await import("../lib/stored-pvp-worker.ts");
  assert.equal(await readNativeStoredPvpSnapshot(98765), null);
  assert.ok(fetch.mock.calls.every(call => !String(call.arguments[0]).includes("/profile/")));
  fetch.mock.resetCalls();
  const events = [];
  const timingLog = t.mock.method(console, "log", message => {
    try { events.push(JSON.parse(message)); } catch {}
  });
  try {
    const cold = await GET(new NextRequest("http://local/api/player/profile?mode=regular&aid=98765"));
    assert.equal(cold.status, 502);
    assert.equal(cold.headers.get("cache-control"), "no-store");
    assert.deepEqual(await cold.json(), {
      error: "Failed to fetch player profile", identity: { aid: 98765, mode: "regular", cycleId: "persistent" },
    });
    assert.ok(fetch.mock.calls.some(call => String(call.arguments[0]).includes("/profile/98765.json")));
    assert.ok(events.some(event => event.event === "request_timing_v1" && event.aid === 98765 &&
      event.status === 502 && event.outcome === "error" && typeof event.profile_ms === "number"));
  } finally { timingLog.mock.restore(); }
  fetch.mock.resetCalls();
  async function unavailable(aid) {
    const response = await GET(new NextRequest("http://local/api/player/profile?mode=regular&aid=" + aid));
    assert.equal(response.status, 503);
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.equal((await response.json()).error, "Stored profile unavailable");
  }
  progression.exec("UPDATE progression_snapshots SET achievements='[42]' WHERE aid=32");
  await unavailable(32);
  calls.mock.mockImplementationOnce(async () => { throw new ComputeUnavailableError("worker timed out", "deadline"); });
  await unavailable(31);
  calls.mock.mockImplementationOnce(async () => { throw new ComputeUnavailableError("worker timed out", "deadline"); });
  assert.equal(await readLatestRegularSnapshot(31), null);
  calls.mock.mockImplementationOnce(async () => ({ aid: 999, mode: "regular" }));
  await unavailable(31);
  assert.equal((await readLatestRegularSnapshot(31)).aid, 31);
  const invalid = progression.prepare(`INSERT INTO progression_snapshots
    (mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,achievements,stats_json)
    VALUES('regular','persistent',31,?,?,?,'2026-01-01','[]','{"pmcRaids":-1}')`);
  for (let i = 1; i <= 7; i++) invalid.run(newest + i, newest + i, newest + i);
  assert.equal((await readNativeStoredPvpSnapshot(31)).upstreamUpdatedAt, newest);
  invalid.run(newest + 8, newest + 8, newest + 8);
  await unavailable(31);
  progression.exec("DROP INDEX idx_progression_snapshots_identity_time");
  await unavailable(33);
  assert.ok(state.afters.length);
  assert.ok(fetch.mock.calls.every(call => !String(call.arguments[0]).includes("/profile/")), "never query upstream profiles");
});
