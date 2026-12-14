import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID, parseAxisProfile } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "AXIS fixture dedicated dummy JWT key";
const origin = "https://tarkovstats.online";
async function cookie(sub, expiration = "1h") {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime(expiration)
    .sign(new TextEncoder().encode(secret));
}
function player(id) {
  return { id, name: "Player " + id, position: 1, avatarUrl: null, mmr: 1000, peakMmr: 1100, games: 12,
    wins: 9, losses: 3, winrate: 0.75, streak: 3, peakStreak: 7, profile: null };
}
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-profile-link-")), path = join(dir, "axis.db");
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
  return { path, db: () => (db ??= new DatabaseSync(path)),
    read: (aid) => fetch(server.base + "/api/axis-league/player?aid=" + aid, { signal: AbortSignal.timeout(6000) }),
    post: async (body, raw, extra = {}) => {
      const headers = { origin, "content-type": "application/json; charset=utf-8", ...extra };
      if (raw) headers.cookie = raw;
      const response = await fetch(server.base + "/api/axis-league/profiles", {
        method: "POST", headers, body: typeof body === "string" ? body : JSON.stringify(body), signal: AbortSignal.timeout(6000),
      });
      assert.equal(response.headers.get("cache-control"), "no-store");
      assert.equal(response.headers.get("x-robots-tag"), "noindex");
      assert.equal(response.headers.get("referrer-policy"), "no-referrer");
      return { status: response.status, data: await response.json() };
    } };
}
function prepare(db) {
  const store = createAxisLeagueStore(db), now = Date.now();
  store.publish([player("102"), player("103")], now);
  store.preparePlayerProfiles();
  store.publishArchive({ total: 1, page: 1, pages: 1,
    matches: [{ number: 1, time: AXIS_CURRENT_SEASON_START + 1000, queueId: AXIS_CHANNEL_ID, queue: "AXIS",
      winner: 0, maps: ["Bowl"], teams: [{ name: null, players: [player("102")] }, { name: null, players: [player("103")] }] }] }, now);
  return store;
}
test("native profile link matches the TS response and invalidates public AXIS identity without Node", async t => {
  const f = await fixture(t), sql = f.db(), old = prepare(sql), editor = await cookie("legacy-editor");
  sql.prepare("INSERT INTO axis_kda_editors(google_sub) VALUES(?)").run("legacy-editor");
  const urls = ["500", "/player/arena/501", "https://tarkov.dev/players/pve/600?x=1",
    "https://www.tarkovstats.online/player/pvp-season/701/", "http://localhost:3000/player/regular/711", null];
  for (const raw of urls) {
    const expected = raw === null ? null : parseAxisProfile(raw);
    assert.ok(raw === null || expected, raw);
    const reply = await f.post({ discordId: "102", profile: raw }, editor);
    assert.equal(reply.status, 200);
    assert.deepEqual(reply.data, JSON.parse(JSON.stringify({ ok: true, data: old.read() })));
    assert.deepEqual(reply.data.data.players[0].profile, expected);
    if (expected) assert.equal((await f.read(expected.aid)).status, 200);
  }
  assert.equal((await f.read(711)).status, 404);
  assert.equal((await f.post({ discordId: "102", profile: "777" }, editor,
    { origin: "https://www.tarkovstats.online" })).status, 200);
  assert.equal(old.read().players[0].profile.aid, 777);
  sql.prepare("DELETE FROM axis_kda_editors WHERE google_sub=?").run("legacy-editor");
  assert.deepEqual(await f.post({ discordId: "102", profile: "888" }, editor), { status: 403, data: { error: "Forbidden" } });
});
test("native link demands an authenticated moderator, validates mutations and does not create cold storage", async t => {
  const f = await fixture(t), admin = await cookie("site-admin"), member = await cookie("ordinary-player");
  const body = { discordId: "102", profile: "500" };
  assert.deepEqual(await f.post(body), { status: 401, data: { error: "Unauthorized" } });
  assert.equal((await f.post(body, await cookie("site-admin", "0s"))).status, 401);
  assert.equal((await f.post(body, admin)).status, 503);
  assert.equal(existsSync(f.path), false);
  const old = prepare(f.db());
  old.setAxisRole("ordinary-player", "player");
  assert.equal((await f.post(body, member)).status, 403);
  assert.equal((await f.post(body, admin, { "content-type": "text/plain" })).status, 415);
  assert.equal((await f.post(body, admin, { origin: "https://example.test" })).status, 403);
  for (const profile of ["0", "https://example.test/player/arena/500", "https://example.test/players/arena/500",
    "https://user@tarkov.dev/players/arena/500", "https://tarkovstats.ru/player/PVE/500", "0".repeat(401), {}]) {
    assert.equal((await f.post({ ...body, profile }, admin)).status, 400, JSON.stringify(profile));
  }
  assert.equal((await f.post({ discordId: "999", profile: "500" }, admin)).status, 400);
  assert.equal((await f.post({ discordId: "102" }, admin)).status, 400);
  assert.equal((await f.post(" ".repeat(20 * 1024), admin)).status, 400);
  assert.equal(old.read().players[0].profile, null);
  const moderator = await cookie("moderator");
  old.setAxisRole("moderator", "moderator");

  // A real busy writer supplies an unambiguous unavailable response, not a
  // duplicate result or a successful link. Release it before the two contenders.
  const held = new DatabaseSync(f.path);
  try {
    held.exec("BEGIN IMMEDIATE");
    try {
      assert.deepEqual(await f.post(body, admin), { status: 503, data: { error: "axis_league_unavailable" } });
    } finally { held.exec("ROLLBACK"); }
  } finally { held.close(); }

  const requests = [{ body, session: moderator }, { body: { ...body, discordId: "103" }, session: admin }];
  const concurrent = await Promise.all(requests.map(({ body, session }) => f.post(body, session)));
  const successful = concurrent.flatMap((reply, index) => reply.status === 200 ? [index] : []);
  assert.equal(successful.length, 1, JSON.stringify(concurrent.map(({ status, data }) => [status, data.error])));
  const [winner] = successful;
  const loser = 1 - winner;
  const linked = () => old.read().players.filter(p => p.profile?.aid === 500).map(p => p.id);
  assert.deepEqual(linked(), [requests[winner].body.discordId]);
  let rejected = concurrent[loser];
  if (rejected.status === 503) {
    // CI can exhaust the bounded SQLite window. Once both original responses
    // are settled and the receipt proves the loser did not commit, the same
    // request must still be rejected specifically as a duplicate.
    assert.deepEqual(rejected.data, { error: "axis_league_unavailable" });
    rejected = await f.post(requests[loser].body, requests[loser].session);
  }
  assert.deepEqual(rejected, { status: 400, data: { error: "invalid_or_duplicate_profile" } });
  assert.deepEqual(linked(), [requests[winner].body.discordId]);
});
