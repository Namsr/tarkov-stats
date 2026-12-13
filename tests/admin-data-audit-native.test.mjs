import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { SignJWT } from "jose";
import { AUDIT_LEASE_MS, compareAuditCounts, createDataAuditStore } from "../lib/admin/data-audit.ts";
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
  t.after(async () => { db?.close(); await server?.stop(); rmSync(dir, { recursive: true, force: true }); });
  server = await startRustBackend({
    PATH: "", RUST_COHORT_BIN: join(dir, "missing"), ADMIN_ANALYTICS_SQLITE_PATH: path,
    SQLITE_PATH: join(dir, "players.db"), PROGRESSION_SQLITE_PATH: join(dir, "progress.db"),
    ADMIN_GOOGLE_SUB: "audit-admin", AXIS_GOOGLE_SUBS: "axis-editor", NODE_ENV: "production", AUTH_SECRET: secret,
    PUBLIC_BASE_URL: "https://fixture.example.test",
  });
  const read = async (raw = undefined) => fetch(server.base + "/api/admin/data-audit", {
    ...(raw ? { headers: { cookie: raw } } : {}), signal: AbortSignal.timeout(3000),
  });
  return { path, read, database: () => (db ??= new DatabaseSync(path)) };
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
