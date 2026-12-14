import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "local signed session test for AXIS admin";
const origin = "https://tarkovstats.online";
async function cookie(sub) {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-admin-")), path = join(dir, "axis.db");
  let db, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), NODE_ENV: "production",
    AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: "site-admin", PUBLIC_BASE_URL: origin,
  });
  const request = async ({ body, auth, override, publicEditor = false } = {}) => {
    const headers = { origin, "content-type": "application/json", ...override };
    if (auth) headers.cookie = auth;
    const url = server.base + (publicEditor ? "/api/axis-league/profiles" : "/api/admin/axis-league");
    const answer = await fetch(url, { method: body === undefined ? "GET" : "POST", headers,
      body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(6000),
    });
    assert.equal(answer.headers.get("cache-control"), "no-store");
    assert.equal(answer.headers.get("x-robots-tag"), "noindex");
    assert.equal(answer.headers.get("referrer-policy"), "no-referrer");
    return { status: answer.status, data: await answer.json() };
  };
  return { path, db: () => (db ??= new DatabaseSync(path)), request, admin: await cookie("site-admin") };
}
test("native admin AXIS GET reads existing standings and POST preserves the admin-only profile action", async t => {
  const f = await fixture(t), mod = await cookie("moderator"), patch = { discordId: "100", profile: "500" };
  assert.deepEqual(await f.request(), { status: 401, data: { error: "admin_access_denied" } });
  assert.deepEqual(await f.request({ body: patch }), { status: 401, data: { error: "Unauthorized" } });
  assert.equal((await f.request({ auth: f.admin })).status, 503);
  assert.equal(existsSync(f.path), false);
  const db = f.db(), legacy = createAxisLeagueStore(db), now = Date.now();
  legacy.publish([{ id: "100", name: "Fixture", position: 1, avatarUrl: null, mmr: 1000, peakMmr: 1100,
    games: 12, wins: 9, losses: 3, winrate: 0.75, streak: 3, peakStreak: 7, profile: null }], now);
  db.prepare("UPDATE axis_league_snapshot SET attempted_at=? WHERE id=1").run(now);
  legacy.setAxisRole("moderator", "moderator");
  assert.deepEqual(await f.request({ auth: mod }), { status: 403, data: { error: "admin_access_denied" } });
  assert.deepEqual(await f.request({ body: patch, auth: mod }), { status: 403, data: { error: "Forbidden" } });
  assert.equal((await f.request({ body: patch, auth: mod, publicEditor: true })).status, 200);
  assert.deepEqual(await f.request({ auth: f.admin }), { status: 200, data: legacy.read() });
  assert.equal((await f.request({ body: patch, auth: f.admin, override: { origin: "https://not-public.test" } })).status, 403);
  const write = await f.request({ body: { ...patch, profile: null }, auth: f.admin });
  assert.deepEqual(write, { status: 200, data: { ok: true, data: legacy.read() } });
  assert.equal(legacy.read().players[0].profile, null);
});
