import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { axisScoreboardFrame } from "./fixtures/axis-ocr-scoreboard.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const vips = process.env.RUST_AXIS_TEST_VIPS_LIBRARY, onnx = process.env.RUST_AXIS_TEST_ONNX_LIBRARY;
const external = { skip: vips && onnx ? false : "requires explicit libvips and ONNX libraries and both native OCR features" };
const origin = "https://tarkovstats.online";
const secret = "local signed session test for AXIS moderator stats";
async function cookie(sub) {
  return "session=" + await new SignJWT({ sub, name: "Fixture Moderator", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
async function fixture(t, enabled = true) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-moderation-")), path = join(dir, "axis.db");
  let db, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), NODE_ENV: "production",
    AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: "site-admin", PUBLIC_BASE_URL: origin,
    RUST_AXIS_MATCH_STATS_API_ENABLED: enabled ? "true" : "false",
    AXIS_NATIVE_VIPS_LIBRARY: resolve(vips), AXIS_NATIVE_ONNX_LIBRARY: resolve(onnx),
    AXIS_NATIVE_OCR_ASSETS: resolve("assets", "axis-ocr"),
  });
  const url = server.base + "/api/admin/axis-league/match-stats";
  return { url, db: () => (db ??= new DatabaseSync(path)),
    send: (body, auth, override = {}) => fetch(url, { method: "POST", body: JSON.stringify(body),
      headers: { origin, "content-type": "application/json", ...(auth ? { cookie: auth } : {}), ...override },
      signal: AbortSignal.timeout(15000) }),
  };
}
function prepare(db) {
  const store = createAxisLeagueStore(db);
  const players = (team, start) => Array.from({ length: 5 }, (_, i) => ({
    id: String(100 + (team === "PLAYER" ? i : 5 + i)), name: team + "_" + (start + i), profile: null,
    mmr: 1000, change: 5, avatarUrl: null,
  }));
  const record = { number: 1, queueId: AXIS_CHANNEL_ID, queue: "AXIS", maps: ["Bowl"],
    time: AXIS_CURRENT_SEASON_START + 1000, winner: 0,
    teams: [{ name: null, players: players("PLAYER", 7) }, { name: null, players: players("TEST", 12) }] };
  store.publishArchive({ total: 1, page: 1, pages: 1, matches: [record] });
  store.setAxisRole("ax-regular-player", "player");
  store.setAxisRole("ax-moderator", "moderator");
  return store;
}
test("native AXIS moderator route keeps manually selected K/D/A separate from photo OCR", external, async t => {
  const f = await fixture(t), db = f.db(), store = prepare(db);
  const moderator = await cookie("ax-moderator"), player = await cookie("ax-regular-player");
  const kda = { kills: 18, deaths: 7, assists: 2 };
  const proposal = { matchNumber: 1, players: [{ discordId: "100", kda, expected: null }] };
  assert.equal((await f.send(proposal)).status, 401);
  assert.equal((await f.send(proposal, player)).status, 403);
  assert.equal((await f.send(proposal, moderator, { origin: "https://evil.test" })).status, 403);
  const trailing = await fetch(f.url + "/?check=1", { method: "POST", redirect: "manual" });
  assert.equal(trailing.status, 308);
  assert.equal(trailing.headers.get("location"), "/api/admin/axis-league/match-stats?check=1");
  const saved = await f.send(proposal, moderator, { origin: "https://www.tarkovstats.ru" });
  assert.equal(saved.status, 200);
  assert.equal(saved.headers.get("cache-control"), "no-store");
  assert.equal(saved.headers.get("x-robots-tag"), "noindex");
  assert.deepEqual((await saved.json()).players, [{ discordId: "100", kda }]);
  assert.equal((await f.send(proposal, moderator)).status, 409);
  const frame = await axisScoreboardFrame({ width: 1400, height: 495, offset: 7 });
  const photo = { data: frame.data.toString("base64"), expected: null };
  const attached = await f.send({ matchNumber: 1, players: [], photo }, moderator);
  assert.equal(attached.status, 200);
  const body = await attached.json();
  assert.equal(body.players.length, 0);
  assert.equal(body.photo.width, 1400);
  assert.equal(body.edited.name, "Fixture Moderator");
  assert.equal(store.readMatchKda(1).size, 1);
  assert.equal(store.readMatchKda(1).get("100").kills, 18);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_match_submissions").get().n, 1);
  assert.equal(store.readAxisMatchReview(1).submissions[0].nameRows.length, 10);
  assert.equal((await f.send({ matchNumber: 1, players: [], photo }, moderator)).status, 409);
  const removed = await f.send({ matchNumber: 1, players: [], photo: { expected: body.photo.revision, data: null } }, moderator);
  assert.equal(removed.status, 200);
  assert.equal((await removed.json()).photo, null);
  assert.equal(store.readMatchPhotoMetadata(1), null);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_match_submissions").get().n, 1);
});
test("moderator endpoint is never selected by default", external, async t => {
  const f = await fixture(t, false);
  assert.equal((await f.send({ matchNumber: 1, players: [] }, await cookie("site-admin"))).status, 404);
});
