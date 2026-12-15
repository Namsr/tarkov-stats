import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { initializeTempoExclusions, readTempoReport, TEMPO_SCHEMA, tempoExclusions } from "../lib/achievement-tempo-store.ts";
import { TEMPO_IDS, TEMPO_TRANSITIONS, TEMPO_TTL_MS, TEMPO_VERSION } from "../lib/achievement-tempo.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "local signed session test for the native achievement tempo API";
const endpoint = "/api/admin/achievement-tempo";
const regular = { mode: "regular", cycleId: "persistent", startsAt: 0, endsAt: null };
const seasonal = { mode: "seasonal", cycleId: "test-season", startsAt: Date.parse("2026-06-01T00:00:00Z"),
  endsAt: Date.parse("2026-12-25T00:00:00Z") };
async function cookie(sub, ttl = "1h") {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime(ttl).sign(new TextEncoder().encode(secret));
}
async function fixture(t, enabled = true, other = {}) {
  const dir = mkdtempSync(join(tmpdir(), "native-achievement-tempo-"));
  const sourcePath = join(dir, "progression.db"), outputPath = join(dir, "achievement-tempo.db");
  let source, output, app;
  t.after(async () => {
    try { await app?.stop(); } finally {
      try { source?.close(); } finally {
        try { output?.close(); } finally { removeClosedFixture(t, dir); }
      }
    }
  });
  const auth = await cookie("tempo-admin");
  app = await startRustBackend({ PATH: "", NODE_ENV: "production", ADMIN_GOOGLE_SUB: "tempo-admin", AUTH_SECRET: secret,
    SQLITE_PATH: join(dir, "players.db"), PROGRESSION_SQLITE_PATH: sourcePath, ACHIEVEMENT_TEMPO_SQLITE_PATH: "",
    SEASONAL_CYCLE_ID: seasonal.cycleId, SEASONAL_STARTS_AT: String(seasonal.startsAt),
    SEASONAL_ENDS_AT: String(seasonal.endsAt), SEASONAL_UPSTREAM_CONTRACT: "direct_profile",
    SEASONAL_COLLECTION_SOURCE: "operator", SEASONAL_ENABLED: enabled ? "true" : "false", ...other });
  const request = (query = "", options = {}) => fetch(app.base + endpoint + query,
    { ...options, headers: { cookie: auth, ...options.headers }, signal: AbortSignal.timeout(6000) });
  return { request, sourcePath, outputPath, prepare() {
    source = new DatabaseSync(sourcePath);
    source.exec(`CREATE TABLE player_profiles(aid INTEGER, confirmed_banned INTEGER);
      CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);`);
    initializeTempoExclusions(source);
    output = new DatabaseSync(outputPath);
    output.exec(TEMPO_SCHEMA);
    return { source, output };
  } };
}

function publication(source, scope, limit, now = Date.now()) {
  const values = Array.from({ length: limit }, (_, i) => [1 + (i >> 1), i + 1]);
  return { version: TEMPO_VERSION, scope, generatedAt: now, exclusions: tempoExclusions(source),
    profiles: Math.max(50, limit), cohorts: TEMPO_TRANSITIONS.map(({ key }, i) => ({
      key, values: i < 3 ? values : [], omitted: { missing_dates: 5, ...(i >= 3 && scope.mode === "seasonal" ? {
        seasonal_prestige_unverified: limit,
      } : {}) },
    })) };
}
function save(output, publication) {
  output.prepare("INSERT OR REPLACE INTO achievement_tempo_publications VALUES(?,?,?)")
    .run(publication.scope.mode, publication.scope.cycleId, JSON.stringify(publication));
}
function sample(output, scope, aid, fractions) {
  const first = Math.max(seasonal.startsAt, scope.startsAt);
  const unlocks = { times: Object.fromEntries(fractions.map((days, i) => [TEMPO_IDS[i], first + days * TEMPO_TTL_MS])),
    invalid: [], malformed: false };
  output.prepare("INSERT INTO achievement_tempo_profiles VALUES(?,?,?,?,?,?)")
    .run(scope.mode, scope.cycleId, aid, 1, first + 12 * TEMPO_TTL_MS, JSON.stringify(unlocks));
}

test("native tempo authentication and input validation happen before read-only storage", async t => {
  const f = await fixture(t, true, { SEASONAL_ENDS_AT: "invalid" });
  assert.equal((await f.request("", { headers: { cookie: "" } })).status, 401);
  assert.equal((await f.request("", { headers: { cookie: await cookie("somebody-else") } })).status, 403);
  assert.equal((await f.request("", { headers: { cookie: await cookie("tempo-admin", "0s") } })).status, 401);
  for (const bad of ["?mode=pve", "?aid=NaN", "?aid=1e2", "?aid=0", "?aid=1234567890123456", "?aid=1%20", "?aid="]) {
    const response = await f.request(bad);
    assert.equal(response.status, 400, bad);
    assert.deepEqual(await response.json(), { error: "invalid_request" });
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.equal(response.headers.get("x-robots-tag"), "noindex");
  }
  assert.deepEqual(await (await f.request("?mode=seasonal")).json(), { available: false, reason: "season_unavailable" });
  const missing = await f.request();
  assert.equal(missing.status, 503);
  assert.deepEqual(await missing.json(), { available: false, reason: "storage_unavailable" });
  assert.equal(existsSync(f.sourcePath), false);
  assert.equal(existsSync(f.outputPath), false);
  const trailing = await f.request("/?mode=regular", { redirect: "manual" });
  assert.equal(trailing.status, 308);
  assert.equal(trailing.headers.get("location"), endpoint + "?mode=regular");
});

test("Axum JSON equals the existing tempo reader for both modes, self exclusion, ties and sample thresholds", async t => {
  const f = await fixture(t);
  const { source, output } = f.prepare();
  for (const scope of [regular, seasonal]) {
    for (const [aid, fractions] of [[1, [1, 3.25, 4.25]], [24, [1, 1.5, 1.75]], [701, [1, 30, 201]]]) {
      sample(output, scope, aid, fractions);
    }
    for (const limit of [0, 99, 100, 101, 499, 500, 501, 700]) {
      save(output, publication(source, scope, limit));
      for (const aid of [null, 1, 24, 701, 788]) {
        const response = await f.request("?mode=" + scope.mode + (aid === null ? "" : "&aid=" + aid));
        assert.equal(response.status, 200);
        const actual = await response.json();
        assert.deepEqual(actual, readTempoReport(source, output, scope, aid), JSON.stringify({ scope, limit, aid }));
        assert.equal("values" in actual.cohorts[0], false);
        assert.equal(actual.affectsPublicRisk, false);
      }
    }
  }
  const bytes = [f.sourcePath, f.outputPath].map(p => readFileSync(p));
  assert.equal((await f.request("?mode=regular&mode=pve&aid=001&aid=2")).status, 200);
  assert.deepEqual([f.sourcePath, f.outputPath].map(p => readFileSync(p)), bytes);
});

test("Axum refuses excluded, obsolete, corrupted and future generations without returning profiles", async t => {
  const f = await fixture(t, false);
  const { source, output } = f.prepare();
  const ask = () => f.request("?aid=1");
  const why = async (reason) => {
    const response = await ask();
    assert.equal(response.status, 200);
    assert.equal((await response.json()).reason, reason);
  };
  await why("not_published");
  save(output, { ...publication(source, regular, 10), version: 1 });
  await why("not_published");
  save(output, publication(source, regular, 10, Date.now() - 3 * TEMPO_TTL_MS));
  await why("publication_expired");
  save(output, publication(source, regular, 10, Date.now() + 60_000));
  await why("publication_expired");
  save(output, publication(source, regular, 10, Date.now() - TEMPO_TTL_MS - 60_000));
  assert.equal((await (await ask()).json()).stale, true);
  source.exec("INSERT INTO excluded_players(aid) VALUES(1)");
  await why("exclusions_changed");
  save(output, publication(source, regular, 10));
  output.exec("UPDATE achievement_tempo_publications SET payload = '{oops}'");
  assert.equal((await ask()).status, 503);
  assert.equal((await (await ask()).json()).reason, "storage_unavailable");
});
