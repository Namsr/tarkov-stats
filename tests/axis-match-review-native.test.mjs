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
import { recheckAxisMatchReviewNames } from "../lib/axis-match-submission.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { ARENA_MODE_KEYS } from "../types/arena.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "local signed session test for AXIS review batch";
async function cookie(sub) {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h").sign(new TextEncoder().encode(secret));
}
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-review-"));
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
    const answer = await fetch(server.base + "/api/admin/axis-league/match-review" + q, {
      headers: auth ? { cookie: auth } : {}, signal: AbortSignal.timeout(6000),
    });
    assert.equal(answer.headers.get("cache-control"), "no-store");
    assert.equal(answer.headers.get("x-robots-tag"), "noindex");
    assert.equal(answer.headers.get("referrer-policy"), "no-referrer");
    return { status: answer.status, data: await answer.json() };
  };
  return { path, playersPath, db: () => (db ??= new DatabaseSync(path)),
    players: () => (players ??= new DatabaseSync(playersPath)), request, admin: await cookie("site-admin") };
}
const roster = Array.from({ length: 10 }, (_, i) => ({ id: String(100 + i), name: "Player" + i,
  avatarUrl: null, mmr: 1000, change: 5, profile: null }));
const entry = { number: 1, time: AXIS_CURRENT_SEASON_START + 1000, queueId: AXIS_CHANNEL_ID, queue: "AXIS",
  winner: 0, maps: ["Bowl"], teams: [{ name: null, players: roster.slice(0, 5) }, { name: null, players: roster.slice(5) }] };
function prepare(db) {
  const old = createAxisLeagueStore(db);
  const unsupported = structuredClone(entry);
  unsupported.number = 4;
  unsupported.teams[0].players.pop();
  old.publishArchive({ total: 4, page: 1, pages: 1,
    matches: [entry, { ...entry, number: 2 }, { ...entry, number: 3 }, unsupported] });
  const photo = "a".repeat(64), legacy = "b".repeat(64);
  const rows = roster.map((p, i) => ({ id: "ocr-" + i, side: i < 5 ? "left" : "right",
    nickname: i === 9 ? "NewAlias" : p.name, matchedDiscordId: i === 9 ? null : p.id }));
  const names = rows.map(r => r.nickname);
  const insert = db.prepare("INSERT INTO axis_match_submissions(match_number,photo_revision,width,height,data,recognized_names,unmatched_names,missing_discord_ids,conflicts,round_conflict,google_sub,uploaded_at) VALUES (?,?,1,1,?,?,?,?,?,?,?,?)");
  for (const n of [1, 4, 887]) {
    insert.run(n, photo, Buffer.from("private-binary"), JSON.stringify(names), '["NewAlias"]', '["109"]',
      JSON.stringify([{ discordId: "100", name: roster[0].name, existing: { kills: 4, deaths: 6, assists: 9 },
        incoming: { kills: 7, deaths: 6, assists: 9 } }]), '{"existing":{"a":1,"b":2},"incoming":{"a":2,"b":1}}', "fixture-uploader", 99);
    db.prepare("INSERT INTO axis_match_submission_name_rows(match_number,photo_revision,name_rows) VALUES(?,?,?)")
      .run(n, photo, JSON.stringify(rows));
  }
  db.prepare("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(?,?,1,1,?)")
    .run(2, legacy, Buffer.from("legacy-binary"));
  db.prepare("INSERT INTO axis_match_kda(match_number,discord_id,kills,deaths,assists) VALUES(?,?,4,6,9)").run(1, "100");
  db.prepare("INSERT INTO axis_league_profiles(discord_id,aid,mode) VALUES('109',500,'arena')").run();
  return old;
}
test("native moderator review matches legacy ordering/evidence, legacy photos and alias warnings", async t => {
  const f = await fixture(t), old = prepare(f.db()), arena = f.players();
  arena.exec("CREATE TABLE arena_mode_stats(aid INTEGER,arena_mode TEXT); CREATE TABLE mode_players(aid INTEGER,mode TEXT,nickname TEXT); CREATE TABLE excluded_players(aid INTEGER)");
  arena.prepare("INSERT INTO mode_players(aid,mode,nickname) VALUES(500,'arena','NewAlias')").run();
  const stats = arena.prepare("INSERT INTO arena_mode_stats(aid,arena_mode) VALUES(500,?)");
  for (const mode of ["overall", ...ARENA_MODE_KEYS]) stats.run(mode);
  const numbers = [2, 1, 3, 4, 887];
  const participants = roster.map((p, team) => ({ discordId: p.id, teamIndex: team < 5 ? 0 : 1,
    historyName: p.name, arenaNickname: p.id === "109" ? "NewAlias" : null }));
  const reviews = old.readAxisMatchReviews(numbers).filter(r => r.submissions.length)
    .map(r => r.matchNumber === 1 ? recheckAxisMatchReviewNames(r, participants) : r);
  const reply = await f.request("?matches=2,1,3,4,887,2", f.admin);
  assert.deepEqual(reply, { status: 200, data: { reviews } });
  assert.doesNotMatch(JSON.stringify(reply), /private-binary|legacy-binary/);
  assert.equal(reply.data.reviews[1].nicknameMismatches.length, 0);
  assert.equal(reply.data.reviews[2].nicknameMismatches[0], "NewAlias");
  assert.deepEqual(reply.data.reviews[1].submissions[0].unmatchedNames, ["NewAlias"]);
});
test("private native AXIS review checks role and rejects invalid or corrupt batches", async t => {
  const f = await fixture(t);
  assert.equal((await f.request()).status, 401);
  assert.equal((await f.request("?match=1", f.admin)).status, 503);
  assert.equal(existsSync(f.path), false);
  const sql = f.db(), old = prepare(sql), player = await cookie("player"), mod = await cookie("mod");
  old.setAxisRole("player", "player");
  old.setAxisRole("mod", "moderator");
  assert.equal((await f.request("?match=1", player)).status, 403);
  for (const q of ["", "?match=0", "?matches=1,-2", "?matches=1,2.1",
    "?matches=" + Array.from({ length: 26 }, (_, i) => i + 1).join(",")]) {
    assert.equal((await f.request(q, mod)).status, 400, q);
  }
  assert.deepEqual(await f.request("?match=203", mod), { status: 200, data: { reviews: [] } });
  sql.prepare("UPDATE axis_match_submission_name_rows SET name_rows='{}' WHERE match_number=1").run();
  assert.equal((await f.request("?match=1", mod)).status, 503);
  assert.equal(existsSync(f.playersPath), false);
});
