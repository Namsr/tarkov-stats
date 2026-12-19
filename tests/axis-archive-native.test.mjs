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

async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-archive-"));
  const path = join(dir, "analytics.db");
  let db;
  let server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", RUST_COHORT_BIN: join(dir, "no-worker"),
    ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), RUST_AXIS_PROBABILITY_BIN: join(dir, "no-auxiliary-binary"),
  });
  return {
    path,
    read: (q = "", init = {}) => fetch(server.base + "/api/axis-league/history" + q, {
      signal: AbortSignal.timeout(5000), ...init,
    }),
    db: () => (db ??= new DatabaseSync(path)),
  };
}
const idA = "101", idB = "102";
function match(number, time, { winner = 0, maps = ["Bowl"], queueId = AXIS_CHANNEL_ID } = {}) {
  return {
    number, time, queueId, queue: "Blastgang", winner, maps,
    teams: [{ name: "Alpha", players: [{ id: idA, name: "First", avatarUrl: null, mmr: 1100, change: 12, profile: null }] },
      { name: "Bravo", players: [{ id: idB, name: "Second", avatarUrl: null, mmr: 1000, change: -12, profile: null }] }],
  };
}
function comparable(value) {
  const copy = JSON.parse(JSON.stringify(value));
  if (!copy.matches) return copy;
  const round = (p) => p && { ...p, a: Number(p.a.toFixed(14)), b: Number(p.b.toFixed(14)) };
  for (const m of copy.matches) m.winProbability = round(m.winProbability);
  if (copy.summary) copy.summary.averageWinProbability = round(copy.summary.averageWinProbability);
  return copy;
}

test("native AXIS archive serves pages, filters, summary and decorations from the same legacy SQLite", async (t) => {
  const f = await fixture(t);
  const sql = f.db();
  const old = createAxisLeagueStore(sql);
  const now = Date.now();
  const rows = [
    match(1, AXIS_CURRENT_SEASON_START - 20_000, { maps: ["Other season"] }),
    ...Array.from({ length: 27 }, (_, i) => match(i + 2, AXIS_CURRENT_SEASON_START + i * 100,
      { maps: i < 17 ? ["Bowl", "Bowl"] : ["Bowl", "Air Pit"], winner: i % 2 })),
    match(29, AXIS_CURRENT_SEASON_START + 5_000, { winner: -2, maps: ["Air Pit"] }),
    match(30, AXIS_CURRENT_SEASON_START + 6_000, { winner: -1, maps: ["Cancelled"] }),
    match(31, null, { maps: [] }),
    match(32, AXIS_CURRENT_SEASON_START + 10_000, { queueId: "other", maps: ["Other queue"] }),
  ];
  old.publishArchive({ page: 1, pages: 1, total: rows.length, matches: rows }, now);
  sql.prepare("INSERT INTO axis_league_profiles (discord_id,aid,mode) VALUES(?,?,?)").run(idA, 500, "arena");
  sql.prepare("INSERT INTO axis_match_kda (match_number,discord_id,kills,deaths,assists) VALUES(?,?,?,?,?)")
    .run(28, idA, 12, 6, 2);
  sql.prepare("INSERT INTO axis_match_rounds (match_number,team_a,team_b) VALUES(?,?,?)").run(28, 3, 1);
  sql.prepare("INSERT INTO axis_match_edits (match_number,google_sub,name,edited_at) VALUES(?,?,?,?)")
    .run(28, "private-google-subject", "Fixture editor", 25);
  sql.prepare("DELETE FROM axis_match_predictions WHERE number=?").run(28);
  const get = async (search, status, expected) => {
    const response = await f.read(search);
    assert.equal(response.status, status);
    assert.equal(response.headers.get("cache-control"), "no-store");
    const result = await response.json();
    assert.deepEqual(comparable(result), comparable(expected));
    assert.doesNotMatch(JSON.stringify(result), /private-google-subject/);
    return result;
  };
  // Historical edit compatibility may need this row, but neither public path reads it.
  sql.prepare("INSERT INTO axis_history_pages(page,payload,updated_at) VALUES(?,?,?)")
    .run(1, JSON.stringify({ page: 1, pages: 1, total: 1,
      matches: [match(20000, AXIS_CURRENT_SEASON_START + 1_000)] }), now);
  await get("", 200, old.readSeasonHistory(1, "all", now));
  await get("?match=20000&season=all", 404, old.readMatchHistory(20000, now));
  await get("?page=2&season=current", 200, old.readSeasonHistory(2, "current", now));
  await get("?season=current&map=Air+Pit", 200, old.readSeasonHistory(1, "current", now, "Air Pit"));
  await get("?season=match-1", 200, old.readSeasonHistory(1, "match-1", now));
  const one = await get("?match=28", 200, old.readMatchHistory(28, now));
  assert.deepEqual(one.matches[0].teams[0].players[0].kda, { kills: 12, deaths: 6, assists: 2 });
  assert.deepEqual(one.matches[0].rounds, { a: 3, b: 1 });
  assert.deepEqual(one.matches[0].edited, { name: "Fixture editor", at: 25 });
  assert.ok(one.matches[0].winProbability);
  await get("?match=987", 404, old.readMatchHistory(987, now));
  await get("?season=match-987", 400, { error: "invalid_season" });
  // Update the prepared archive from the legacy writer after the cache was filled.
  old.publishArchive({ page: 1, pages: 2, total: 100,
    matches: [match(33, AXIS_CURRENT_SEASON_START + 12_000, { winner: 1 })] }, now + 10);
  const incomplete = await get("?season=current", 200, old.readSeasonHistory(1, "current", now + 10));
  assert.equal(incomplete.archiveComplete, false);
  assert.equal(incomplete.seasons.length, 1);
  old.failArchiveRefresh();
  const stale = await get("", 200, old.readSeasonHistory(1, "all", now + 10));
  assert.equal(stale.stale, true);
});

test("native archive fails closed on cold/unprepared SQLite without initializing it or fetching", async (t) => {
  const f = await fixture(t);
  for (const [q, cause] of [["?map=%20", "invalid_map"], ["?match=2&map=Bowl", "invalid_map"],
    ["?match=0", "invalid_match"], ["?match=2&page=2", "invalid_match"], ["?match=2&season=current", "invalid_match"],
    ["?page=00", "invalid_page"], ["?page=100001", "invalid_page"], ["?season=arbitrary", "invalid_page"]]) {
    const reply = await f.read(q);
    assert.equal(reply.status, 400);
    assert.deepEqual(await reply.json(), { error: cause });
  }
  const cold = await f.read("");
  assert.equal(cold.status, 503);
  assert.deepEqual(await cold.json(), { error: "axis_history_unavailable" });
  assert.equal(existsSync(f.path), false);
  createAxisLeagueStore(f.db());
  const absent = await f.read("?match=1");
  assert.equal(absent.status, 503);
  assert.equal((await absent.json()).available, false);
});
