import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { ARENA_MODE_KEYS } from "../types/arena.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "local signed session test for AXIS OCR context";
async function cookie(sub) {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-ocr-context-"));
  const path = join(dir, "axis.db"), playersPath = join(dir, "players.db");
  let db, players, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { try { players?.close(); } finally { removeClosedFixture(t, dir); } } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: playersPath,
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), NODE_ENV: "production",
    AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: "site-admin",
  });
  const request = async (q = "?match=1", auth) => {
    const headers = auth ? { cookie: auth } : {};
    const answer = await fetch(server.base + "/api/admin/axis-league/ocr-context" + q, {
      headers, signal: AbortSignal.timeout(6000),
    });
    assert.equal(answer.headers.get("cache-control"), "no-store");
    assert.equal(answer.headers.get("x-robots-tag"), "noindex");
    assert.equal(answer.headers.get("referrer-policy"), "no-referrer");
    return { status: answer.status, data: await answer.json() };
  };
  return { path, playersPath, db: () => (db ??= new DatabaseSync(path)),
    players: () => (players ??= new DatabaseSync(playersPath)), request, admin: await cookie("site-admin") };
}
const roster = Array.from({ length: 10 }, (_, i) => ({ id: String(100 + i), name: "Historic " + i,
  avatarUrl: null, mmr: 1000, change: 5, profile: null }));
const entry = { number: 1, time: AXIS_CURRENT_SEASON_START + 1000, queueId: AXIS_CHANNEL_ID, queue: "AXIS",
  winner: 0, maps: ["Bowl"], teams: [{ name: null, players: roster.slice(0, 5) }, { name: null, players: roster.slice(5) }] };
function prepare(db) {
  const old = createAxisLeagueStore(db);
  old.publishArchive({ total: 1, page: 1, pages: 1, matches: [entry] });
  const set = db.prepare("INSERT INTO axis_league_profiles (discord_id,aid,mode) VALUES(?,?,?)");
  for (let i = 0; i < 7; i++) set.run(String(100 + i), 500 + i, i ? "arena" : "regular");
  return old;
}
test("native private OCR context exposes only the archived roster and complete visible Arena aliases", async t => {
  const f = await fixture(t), old = prepare(f.db()), sql = f.players();
  sql.exec("CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT); CREATE TABLE mode_players(aid INTEGER,mode TEXT,nickname TEXT); CREATE TABLE excluded_players(aid INTEGER)");
  const names = sql.prepare("INSERT INTO mode_players(aid,mode,nickname) VALUES(?,'arena',?)");
  const mode = sql.prepare("INSERT INTO arena_mode_stats(aid,arena_mode) VALUES(?,?)");
  ["  Current alias  ", "Incomplete alias", "Unknown", "Not visible", "Другой ник", null, "  "].forEach((nick, i) => {
    names.run(500 + i, nick);
    for (const key of ["overall", ...ARENA_MODE_KEYS]) if (i !== 1 || key !== "checkpoint") mode.run(500 + i, key);
  });
  sql.prepare("INSERT INTO excluded_players(aid) VALUES(?)").run(503);
  const known = new Map([["100", "Current alias"], ["104", "Другой ник"]]);
  const expected = old.readMatchHistory(1).matches[0].teams.flatMap((team, teamIndex) => team.players.map(p => ({
    discordId: p.id, teamIndex, historyName: p.name, arenaNickname: known.get(p.id) ?? null,
  })));
  const reply = await f.request("?match=1", f.admin);
  assert.deepEqual(reply, { status: 200, data: { matchNumber: 1, participants: expected } });
});
test("private OCR context rejects invalid matches and unsupported rosters before Arena access", async t => {
  const f = await fixture(t);
  assert.equal((await f.request()).status, 401);
  assert.equal((await f.request("?match=1", f.admin)).status, 503);
  assert.equal(existsSync(f.path), false);
  const db = f.db(), old = prepare(db);
  const player = await cookie("player"), moderator = await cookie("mod");
  old.setAxisRole("player", "player");
  old.setAxisRole("mod", "moderator");
  assert.equal((await f.request("?match=1", player)).status, 403);
  for (const q of ["", "?match=0", "?match=01", "?match=1&match=1", "?match=1000000000"])
    assert.equal((await f.request(q, moderator)).status, 400, q);
  assert.equal((await f.request("?match=2", moderator)).status, 404);
  const malformed = structuredClone(entry);
  malformed.teams[0].players[1].id = malformed.teams[0].players[0].id;
  db.prepare("UPDATE axis_archive_matches SET payload=? WHERE number=1").run(JSON.stringify(malformed));
  assert.deepEqual(await f.request("?match=1", moderator), { status: 422, data: { error: "unsupported_roster" } });
  assert.equal(existsSync(f.playersPath), false);
  db.prepare("UPDATE axis_archive_matches SET payload=? WHERE number=1").run(JSON.stringify(entry));
  const noAlias = await f.request("?match=1", moderator);
  assert.equal(noAlias.status, 200);
  assert.ok(noAlias.data.participants.every(entry => entry.arenaNickname === null));
  assert.equal(existsSync(f.playersPath), false);
});
