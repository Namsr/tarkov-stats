import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

async function setup(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-player-"));
  const path = join(dir, "analytics.db");
  let db, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), RUST_AXIS_PROBABILITY_BIN: join(dir, "no-model"),
  });
  return { path, read: (query = "?aid=500", init = {}) =>
    fetch(server.base + "/api/axis-league/player" + query, { signal: AbortSignal.timeout(6000), ...init }),
    db: () => (db ??= new DatabaseSync(path)) };
}
function player(id, overrides = {}) {
  return { id, name: "Player " + id, position: Number(id), avatarUrl: null, mmr: 1000 + Number(id),
    peakMmr: 1100, games: 14, wins: 8, losses: 6, winrate: 8 / 14,
    streak: 3, peakStreak: 7, profile: null, ...overrides };
}
function match(i, extra = {}) {
  const team = i % 2, teams = [{ name: null, players: [] }, { name: null, players: [] }];
  const member = id => ({ id, name: "Player " + id, avatarUrl: null, profile: null, mmr: 1100 + i, change: 20 - i });
  teams[team].players = [member("101"), member(i % 4 ? "102" : "103")];
  teams[1 - team].players = [member(i % 4 ? "103" : "102")];
  return { number: 100 + i, time: AXIS_CURRENT_SEASON_START + (i + 1) * 1000, queueId: AXIS_CHANNEL_ID,
    queue: "Blast Gang", maps: i % 5 ? ["Bowl"] : ["Fort", "Air Pit"], teams, winner: i % 3 ? team : 1 - team, ...extra };
}
function comparable(data) {
  function normalize(value) {
    if (typeof value === "number" && !Number.isInteger(value)) return Number(value.toFixed(12));
    if (Array.isArray(value)) return value.map(normalize);
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, normalize(v)]));
    return value;
  }
  return normalize(JSON.parse(JSON.stringify(data)));
}
test("native AXIS player route matches TypeScript for current, archive, filters, pages and shared public decorations", async t => {
  const f = await setup(t), sql = f.db(), old = createAxisLeagueStore(sql), now = Date.now();
  old.publish([player("101"), player("102", { wins: 6, losses: 8, streak: -1 }), player("103"),
    player("104", { mmr: 1900, games: 0, wins: 0, losses: 0, winrate: 0 })], now);
  old.setProfile("101", { aid: 500, mode: "arena" });
  old.setProfile("102", { aid: 501, mode: "regular" });
  old.preparePlayerProfiles();
  const matches = [match(0, { time: AXIS_CURRENT_SEASON_START - 1000 }),
    ...Array.from({ length: 28 }, (_, i) => match(i + 1)),
    match(29, { winner: -2 }), match(30, { winner: -1 }), match(31, { winner: null }),
    match(32, { queueId: "other" }), match(33, { time: null })];
  const publish = (rows, extra = {}) => old.publishArchive({ page: 1, total: rows.length, pages: 1, matches: rows, ...extra }, now);
  publish(matches);
  const kda = (number, discordId, kills) => old.setMatchStats(number,
    [{ discordId, expected: null, kda: { kills, deaths: 2, assists: 3 } }]);
  for (let i = 1; i < 30; i++) if (i % 3) { kda(100 + i, "101", i + 3); kda(100 + i, "102", i + 4); }
  sql.prepare("INSERT INTO axis_match_edits (match_number,google_sub,name,edited_at) VALUES(?,?,?,?)")
    .run(129, "private-google-subject", "Fixture editor", now);
  sql.prepare("DELETE FROM axis_match_predictions WHERE number=?").run(129);
  async function check(season = "current", page = 1, result = "all", aid = 500) {
    const expected = old.readPlayerProfile(aid, season, page, result, now);
    const response = await f.read("?aid=" + aid + "&season=" + season + "&page=" + page + "&result=" + result);
    assert.equal(response.status, expected ? 200 : 404);
    assert.equal(response.headers.get("cache-control"), "no-store");
    const actual = await response.json();
    assert.doesNotMatch(JSON.stringify(actual), /private-google-subject/);
    assert.deepEqual(comparable(actual), comparable(expected ?? { error: "axis_player_not_linked" }));
    return actual;
  }
  await check();
  await check("all");
  await check("match-100");
  await check("current", 2);
  await check("current", 1, "win");
  await check("current", 1, "loss");
  await check("current", 99);
  await check("current", 1, "all", 501);
  await check("current", 1, "all", 999);
  sql.prepare("UPDATE axis_match_kda SET kills=? WHERE match_number=? AND discord_id=?").run(123, 128, "101");
  old.setProfile("103", { aid: 502, mode: "arena" });
  await check();
  publish([match(34)], { pages: 2, total: 100 });
  old.failArchiveRefresh();
  const stale = await check();
  assert.equal(stale.stale, true);
  assert.equal(stale.history.archiveComplete, false);
});
test("native AXIS player route rejects invalid queries and does not initialize unavailable SQLite", async t => {
  const f = await setup(t);
  for (const q of ["", "?aid=0", "?aid=9007199254740992", "?aid=500&page=00", "?aid=500&page=100001",
    "?aid=500&result=draw", "?aid=500&season=match-0", "?aid=500&season=made-up"]) {
    const response = await f.read(q);
    assert.equal(response.status, 400, q);
    assert.deepEqual(await response.json(), { error: "invalid_axis_player" });
  }
  const offline = await f.read();
  assert.equal(offline.status, 503);
  assert.deepEqual(await offline.json(), { error: "axis_player_unavailable" });
  assert.equal(existsSync(f.path), false);
  const old = createAxisLeagueStore(f.db());
  old.publish([player("101")]);
  old.setProfile("101", { aid: 500, mode: "arena" });
  old.preparePlayerProfiles();
  old.publishArchive({ page: 1, pages: 1, total: 1, matches: [match(1)] });
  const unknownSeason = await f.read("?aid=500&season=match-999");
  assert.equal(unknownSeason.status, 400);
  assert.deepEqual(await unknownSeason.json(), { error: "invalid_season" });
  const head = await f.read("?aid=500", { method: "HEAD" });
  assert.equal(head.status, 200);
  assert.equal(await head.text(), "");
});
