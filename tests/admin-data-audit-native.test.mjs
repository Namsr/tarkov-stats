import assert from "node:assert/strict";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { AUDIT_LEASE_MS, compareAuditCounts, createDataAuditStore, runDataAudit } from "../lib/admin/data-audit.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "fixture only long dummy audit key";
async function cookie(sub = "audit-admin") {
  const token = await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h")
    .sign(new TextEncoder().encode(secret));
  return "session=" + token;
}
function privateResponse(answer) {
  assert.equal(answer.headers.get("cache-control"), "no-store");
  assert.equal(answer.headers.get("x-robots-tag"), "noindex");
  assert.equal(answer.headers.get("referrer-policy"), "no-referrer");
}
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "rust-admin-audit-"));
  const path = join(dir, "admin.db");
  let db;
  let server;
  t.after(async () => {
    try { await server?.stop(); } finally {
      try { db?.close(); } finally { removeClosedFixture(t, dir); }
    }
  });
  server = await startRustBackend({
    PATH: "", RUST_COHORT_BIN: join(dir, "missing"), ADMIN_ANALYTICS_SQLITE_PATH: path,
    SQLITE_PATH: join(dir, "players.db"), PROGRESSION_SQLITE_PATH: join(dir, "progress.db"),
    ADMIN_GOOGLE_SUB: "audit-admin", AXIS_GOOGLE_SUBS: "axis-editor", NODE_ENV: "production", AUTH_SECRET: secret,
    SEASONAL_CYCLE_ID: "", PUBLIC_BASE_URL: "https://fixture.example.test",
  });
  const read = async (raw = undefined) => fetch(server.base + "/api/admin/data-audit", {
    ...(raw ? { headers: { cookie: raw } } : {}), signal: AbortSignal.timeout(3000),
  });
  const post = (headers) => fetch(server.base + "/api/admin/data-audit", {
    method: "POST", headers, body: "{}", signal: AbortSignal.timeout(5000),
  });
  return { dir, path, read, post, database: () => (db ??= new DatabaseSync(path)) };
}

test("native audit read is private and never initializes the analytics database", async (t) => {
  const { read, path } = await fixture(t);
  for (const [raw, status] of [[undefined, 401], ["session=invalid", 401], [await cookie("axis-editor"), 403]]) {
    const answer = await read(raw);
    assert.equal(answer.status, status);
    privateResponse(answer);
    assert.deepEqual(await answer.json(), { error: "admin_access_denied" });
  }
  const answer = await read(await cookie());
  assert.equal(answer.status, 200);
  privateResponse(answer);
  assert.deepEqual(await answer.json(), {
    available: true, running: false, runId: null, startedAt: null, error: null, snapshot: null,
  });
  assert.equal(existsSync(path), false);
});

test("native audit exposes the same current/expired state and compatible snapshots as the legacy store", async (t) => {
  const { read, database } = await fixture(t);
  const token = await cookie();
  const db = database();
  const legacy = createDataAuditStore(db);
  const now = Date.now();
  const start = now - 30_000;
  legacy.start("fixture-audit-1", start);
  async function compare() {
    const result = await read(token);
    assert.equal(result.status, 200);
    privateResponse(result);
    assert.deepEqual(await result.json(), legacy.read(now));
  }
  await compare();
  const report = {
    version: 2, runId: "fixture-audit-1", status: "success", startedAt: start, finishedAt: now,
    datasets: [compareAuditCounts("regular", "index", 124, 119, now)],
  };
  legacy.finish(report.runId, report);
  await compare();
  assert.equal(legacy.start("fixture-audit-2", now - 1).started, true);
  await compare();
  db.prepare("UPDATE admin_data_audit_state SET started_at=?").run(now - AUDIT_LEASE_MS);
  await compare();
  db.prepare("UPDATE admin_data_audit_state SET result_json=?").run('{"version":1,"datasets":[]}');
  await compare();
  db.prepare("UPDATE admin_data_audit_state SET result_json=?").run("broken");
  await compare();
  db.prepare("UPDATE admin_data_audit_state SET result_json=?").run(
    JSON.stringify({ version: 2, datasets: [], oversized: "x".repeat(263_000) }),
  );
  assert.equal((await (await read(token)).json()).snapshot, null);
});

test("broken or unavailable analytics does not leak private path details", async (t) => {
  const { read, path } = await fixture(t);
  writeFileSync(path, "this is not sqlite");
  const answer = await read(await cookie());
  assert.equal(answer.status, 200);
  privateResponse(answer);
  assert.deepEqual(await answer.json(), {
    available: false, running: false, snapshot: null, error: "storage_unavailable",
  });
});

function createdSources(dir) {
  const players = new DatabaseSync(join(dir, "players.db"));
  const progression = new DatabaseSync(join(dir, "progress.db"));
  try {
    players.exec(`
      CREATE TABLE player_index (aid INTEGER PRIMARY KEY);
      CREATE TABLE pve_player_index (mode TEXT, aid INTEGER PRIMARY KEY);
      CREATE TABLE arena_player_index (mode TEXT, aid INTEGER PRIMARY KEY);
      CREATE TABLE players (aid INTEGER PRIMARY KEY, fetched_at INTEGER);
      CREATE TABLE mode_players (mode TEXT, aid INTEGER, fetched_at INTEGER, PRIMARY KEY(mode,aid));
      INSERT INTO player_index VALUES (1);
      INSERT INTO pve_player_index VALUES ('pve',1);
      INSERT INTO arena_player_index VALUES ('arena',1),('arena',2),('arena',3),('not-arena',4);
      INSERT INTO players VALUES(1,101),(2,102);
      INSERT INTO mode_players VALUES ('pve',1,201),('arena',1,301),('arena',2,302);
    `);
    for (const [table, count, fromFallback] of [
      ["player_index_meta", 3200, false], ["pve_player_index_meta", 2, false], ["arena_player_index_meta", 2, true],
    ]) {
      players.exec(`CREATE TABLE ${table}(key TEXT PRIMARY KEY, value TEXT)`);
      players.prepare(`INSERT INTO ${table} VALUES (?,?),('synced_at','1000')`)
        .run(fromFallback ? "row_count" : "source_rows", String(count));
    }
    for (const [table, count] of [
      ["regular_profile_sync_meta", 2], ["pve_profile_sync_meta", "3"], ["arena_profile_sync_meta", 2],
    ]) {
      players.exec(`CREATE TABLE ${table}(key TEXT PRIMARY KEY, value TEXT)`);
      players.prepare(`INSERT INTO ${table} VALUES ('last_summary',?),('last_poll_at','1200'),('last_feed_max_updated_at','1300')`)
        .run(JSON.stringify({ sourceEntries: count }));
    }
    progression.exec(`
      CREATE TABLE season_cycles (cycle_id TEXT PRIMARY KEY, enabled INTEGER, starts_at INTEGER);
      CREATE TABLE seasonal_player_index (cycle_id TEXT, aid INTEGER, PRIMARY KEY (cycle_id, aid));
      CREATE TABLE seasonal_player_index_meta (cycle_id TEXT, key TEXT, value TEXT, PRIMARY KEY (cycle_id, key));
      CREATE TABLE player_profiles (mode TEXT, cycle_id TEXT, aid INTEGER, last_access_at INTEGER, PRIMARY KEY (mode, cycle_id, aid));
      CREATE TABLE seasonal_profile_sync_meta (cycle_id TEXT, key TEXT, value TEXT, PRIMARY KEY (cycle_id, key));
      INSERT INTO season_cycles VALUES ('older', 0, 4), ('current', 1, 5);
      INSERT INTO seasonal_player_index VALUES ('current',1),('current',2),('older',1);
      INSERT INTO seasonal_player_index_meta VALUES ('current','source_rows','3'),('current','synced_at','1400'),('current','last_poll_at','1500');
      INSERT INTO player_profiles VALUES ('seasonal','current',1,401),('seasonal','older',1,402);
      INSERT INTO seasonal_profile_sync_meta VALUES ('current','last_summary','{"sourceEntries":2}'),
        ('current','last_poll_at','1600'),('current','last_feed_max_updated_at','1700');
    `);
  } finally { players.close(); progression.close(); }
}

test("native manual run checks all eight sources, retains the current lease, and accepts only the admin and same origin", async (t) => {
  const { dir, path, post, read, database } = await fixture(t);
  const token = await cookie();
  const header = { cookie: token, origin: "https://fixture.example.test", "content-type": "application/json" };
  for (const [headers, status, error] of [
    [{ ...header, cookie: "" }, 401, "Unauthorized"],
    [{ ...header, cookie: await cookie("axis-editor") }, 403, "Forbidden"],
    [{ ...header, "content-type": "text/plain" }, 415, "Content-Type must be application/json"],
    [{ ...header, origin: "https://untrusted.example.test", "x-forwarded-host": "fixture.example.test" }, 403, "Invalid origin"],
    [{ ...header, origin: "" }, 403, "Invalid origin"],
  ]) {
    const reply = await post(headers);
    assert.equal(reply.status, status);
    privateResponse(reply);
    assert.deepEqual(await reply.json(), { error });
  }
  assert.equal(existsSync(path), false);
  createdSources(dir);
  const db = database();
  const old = createDataAuditStore(db);
  const begun = Date.now();
  assert.equal(old.start("existing-active-audit", begun).started, true);
  const held = await post(header);
  assert.equal(held.status, 409);
  assert.deepEqual(await held.json(), old.read(begun));
  db.prepare("UPDATE admin_data_audit_state SET started_at=?").run(begun - AUDIT_LEASE_MS - 1);

  const response = await post(header);
  assert.equal(response.status, 200);
  privateResponse(response);
  const state = await response.json();
  assert.equal(state.snapshot.status, "success");
  assert.match(state.snapshot.runId, /^[0-9a-f-]{36}$/);
  assert.deepEqual(await (await read(token)).json(), state);
  const compared = state.snapshot.datasets;
  assert.equal(compared.length, 8);

  // Re-execute the old TypeScript algorithm over the same immutable source files.
  const previous = [process.env.SQLITE_PATH, process.env.PROGRESSION_SQLITE_PATH, process.env.SEASONAL_CYCLE_ID];
  const oracle = new DatabaseSync(":memory:");
  try {
    process.env.SQLITE_PATH = join(dir, "players.db");
    process.env.PROGRESSION_SQLITE_PATH = join(dir, "progress.db");
    delete process.env.SEASONAL_CYCLE_ID;
    const result = await runDataAudit({ store: createDataAuditStore(oracle), now: () => begun });
    assert.deepEqual(compared.map(({ lastCheckedAt, ...row }) => [lastCheckedAt >= begun, row]),
      result.state.snapshot.datasets.map(({ lastCheckedAt, ...row }) => [lastCheckedAt >= begun, row]));
    assert.equal(compared[0].coveragePercent, 0.0313, "exact floating tie rounds like JS");
  } finally {
    oracle.close();
    for (const [i, key] of ["SQLITE_PATH", "PROGRESSION_SQLITE_PATH", "SEASONAL_CYCLE_ID"].entries()) {
      if (previous[i] === undefined) delete process.env[key];
      else process.env[key] = previous[i];
    }
  }
});

test("manual data audit publishes explicit unknown counters without creating missing source databases", async (t) => {
  const { dir, post } = await fixture(t);
  const response = await post({
    cookie: await cookie(), origin: "https://fixture.example.test", "content-type": "application/json; charset=utf-8",
  });
  assert.equal(response.status, 200);
  const body = await response.json();
  assert.equal(body.snapshot.status, "error");
  assert.equal(body.error, "sync_metadata_unavailable");
  assert.equal(body.snapshot.datasets.length, 8);
  assert.ok(body.snapshot.datasets.every((d) => d.status === "unavailable" && d.upstreamRecordCount === null));
  assert.equal(existsSync(join(dir, "players.db")), false);
  assert.equal(existsSync(join(dir, "progress.db")), false);
});
