import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const shim = (name) => ({ shortCircuit: true, url: pathToFileURL(resolve(`tests/fixtures/${name}`)).href });

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "@/lib/operator-auth") return shim("operator-auth-shim.mjs");
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const { GET: getStatus } = await import("../app/api/operator/seasonal/status/route.ts");

const BASE_ENV = {
  SEASONAL_CYCLE_ID: "test-cycle",
  SEASONAL_STARTS_AT: "2020-01-01T00:00:00Z",
  SEASONAL_UPSTREAM_CONTRACT: "game_mode",
  SEASONAL_ENABLED: "true",
  SEASONAL_PROFILE_URL_TEMPLATE: "https://players.tarkov.dev/{mode}/{aid}.json",
  SEASONAL_COLLECTION_SOURCE: "operator",
};

const status = (cycleId) => getStatus(new Request(
  `http://localhost/api/operator/seasonal/status?cycleId=${encodeURIComponent(cycleId)}`,
));

// `store.status` only validates the cycle-id syntax and reads rows for whatever
// cycle it is handed, so the route has to pin the configured cycle the way the
// run/refresh/profile routes do. A well-formed foreign cycle is a 409 conflict
// and a malformed one is a 400, not a 503 outage.
test("the operator seasonal status route refuses a cycle that is not the active one", async () => {
  Object.assign(process.env, BASE_ENV);
  const response = await status("other-cycle");
  assert.equal(response.status, 409);
  assert.deepEqual(await response.json(), { error: "Seasonal cycle changed" });
  assert.equal(response.headers.get("cache-control"), "no-store");
});

test("the operator seasonal status route reports a malformed cycleId as a 400", async () => {
  Object.assign(process.env, BASE_ENV);
  for (const cycleId of ["not a cycle", "../seasons", "!", "-"]) {
    const response = await status(cycleId);
    assert.equal(response.status, 400, cycleId);
    assert.deepEqual(await response.json(), { error: "Invalid cycleId" });
  }
});

test("the operator seasonal status route still requires a cycleId", async () => {
  Object.assign(process.env, BASE_ENV);
  const response = await getStatus(new Request("http://localhost/api/operator/seasonal/status"));
  assert.equal(response.status, 400);
  assert.deepEqual(await response.json(), { error: "cycleId is required" });
});

test("Rust Seasonal operator status is read-only and matches the current SQLite view", async t => {
  const { DatabaseSync } = await import("node:sqlite");
  const { mkdtempSync, existsSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { initializeSeasonalSchema } = await import("../lib/seasonal/storage.ts");
  const { createSqliteSeasonalOperatorStore } = await import("../lib/seasonal/operator.ts");
  const directory = mkdtempSync(join(tmpdir(), "rust-operator-status-"));
  t.after(() => removeClosedFixture(t, directory));
  const path = join(directory, "progression.db");
  const missing = join(directory, "missing.db");
  const secret = "local-operator-fixture-key-0123456789-abcdefghijk";
  const cycle = BASE_ENV.SEASONAL_CYCLE_ID;
  const env = { ...BASE_ENV, PROFILE_REFRESH_SECRET:secret, PROGRESSION_SQLITE_PATH:path };
  const db = new DatabaseSync(path);
  const now = Date.now();
  initializeSeasonalSchema(db);
  const old = createSqliteSeasonalOperatorStore(db);
  const member = db.prepare("INSERT INTO scan_members(mode,cycle_id,aid,joined_at) VALUES ('seasonal',?,?,?)");
  member.run(cycle, 11, now - 60_000);
  member.run("archive", 12, now - 60_000);
  const run = db.prepare("INSERT INTO scan_runs(mode,cycle_id,owner,state,consecutive_errors,started_at,updated_at,finished_at) " +
    "VALUES ('seasonal',?,?,?,0,?,?,NULL)");
  run.run(cycle, "fixture-owner", "running", now - 60_000, now - 30_000);
  run.run("archive", "old-owner", "running", now - 60_000, now - 30_000);
  const task = db.prepare("INSERT INTO scan_tasks(mode,cycle_id,aid,kind,priority,state,available_at,created_at,updated_at,leased_until) " +
    "VALUES ('seasonal',?,?,?,?,?,?,?,?,?)");
  const a = task.run(cycle,11,"panel",10,"queued",now - 60_000,now - 60_000,now - 30_000,null);
  task.run(cycle,12,"ban_check",50,"leased",now + 60_000,now - 60_000,now - 30_000,now - 10_000);
  task.run(cycle,13,"focus",20,"queued",now + 60_000,now - 60_000,now - 30_000,null);
  task.run("archive",14,"panel",10,"queued",now - 60_000,now - 60_000,now - 30_000,null);
  const event = db.prepare("INSERT INTO scan_task_outcomes(run_id,task_id,attempt,outcome,detail,created_at) VALUES (1,?,?,?,?,?)");
  event.run(a.lastInsertRowid,1,"schema_error","fixture invalid profile",now - 30_000);
  event.run(a.lastInsertRowid,2,"completed",null,now - 25_000);
  const snapshot = db.prepare("INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date) " +
    "VALUES ('seasonal',?,11,?,?,?,'2026-01-01')");
  const x = snapshot.run(cycle,now - 30_000,now - 60_000,now - 30_000);
  const y = snapshot.run(cycle,now - 20_000,now - 40_000,now - 20_000);
  db.prepare("INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status," +
    "experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc) " +
    "VALUES ('seasonal',?,11,?,?,?,'2026-01-01',1,'valid',300,1,0,1,0,2,1)")
    .run(cycle,x.lastInsertRowid,y.lastInsertRowid,now - 10_000);
  db.prepare("INSERT INTO progression_materializations(mode,cycle_id,generation,materialized_at) VALUES ('seasonal',?,5,?)")
    .run(cycle,now - 8000);
  const before = db.prepare("PRAGMA data_version").get().data_version;
  let runtime;
  try {
    runtime = await startRustBackend(env);
    const endpoint = runtime.base + "/api/operator/seasonal/status";
    const get = (search = "", authorization = "Bearer " + secret) => fetch(endpoint + search, {
      headers: { authorization }, redirect: "manual",
    });
    const check = async (response, code, error) => {
      assert.equal(response.status, code);
      assert.equal(response.headers.get("cache-control"), "no-store");
      assert.equal(response.headers.get("referrer-policy"), "no-referrer");
      if (error) assert.deepEqual(await response.json(), { error });
    };
    await check(await get("?cycleId=" + cycle, ""), 401, "Unauthorized");
    await check(await get("?cycleId=" + cycle, "bearer " + secret), 401, "Unauthorized");
    await check(await get("?cycleId=" + cycle, "Bearer " + secret + "invalid"), 401, "Unauthorized");
    await check(await get(), 400, "cycleId is required");
    await check(await get("?cycleId=%20" + cycle), 400, "Invalid cycleId");
    await check(await get("?cycleId=archive"), 409, "Seasonal cycle changed");
    const result = await get("?cycleId=" + cycle);
    await check(result, 200);
    const expected = JSON.parse(JSON.stringify(old.status(cycle, now)));
    assert.deepEqual(await result.json(), expected);
    assert.deepEqual(expected.coverage, { panel:1,captured:1 });
    assert.equal(expected.progression.unprocessedRaidIntervals, 1);
    assert.equal(expected.progression.generation, 5);
    assert.equal(expected.errors.length, 1);
    assert.equal(expected.community[0].aid, 13);
    assert.equal(expected.banQueue[0].aid, 12);
    assert.equal(db.prepare("PRAGMA data_version").get().data_version, before);
    const slash = await get("/?cycleId=" + cycle);
    assert.equal(slash.status, 308);
    assert.equal(slash.headers.get("location"), "/api/operator/seasonal/status?cycleId=" + cycle);
  } finally { try { await runtime?.stop(); } finally { db.close(); } }
  const absent = await startRustBackend({ ...env, PROGRESSION_SQLITE_PATH:missing });
  try {
    const reply = await fetch(absent.base + "/api/operator/seasonal/status?cycleId=" + cycle,
      { headers:{authorization:"Bearer " + secret} });
    assert.equal(reply.status, 503);
    assert.equal(existsSync(missing), false);
  } finally { await absent.stop(); }
});
