import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { AXIS_SERVER_ID, AXIS_CHANNEL_ID, AXIS_REFRESH_MS, parseAxisPage, parseAxisProfile, axisProfileHref, axisAvatarUrl, sortAxisPlayers, axisKdaRatio, axisMatchHref } from "../lib/axis-league.ts";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { fetchAxisPlayers, refreshAxisLeague } from "../lib/axis-league-sync.ts";
import { AXIS_HISTORY_PAGE_SIZE, parseAxisHistory, sortAxisMatchPlayers } from "../lib/axis-history.ts";
import { refreshAxisArchive } from "../lib/axis-history-sync.ts";
import { AXIS_CURRENT_SEASON_START, detectAxisSeasons } from "../lib/axis-seasons.ts";
import { axisPlayerHref } from "../lib/axis-player-profile.ts";
import { AxisKdaConflict, parseAxisKdaChanges } from "../lib/axis-kda.ts";

function row(id = "95520357670191104", name = "Player") {
  return { id, name, stats: { current_rank: 1, mmr: 1425, peak_mmr: 1500, totalgames: 29, wins: 23, losses: 6, winrate: 23 / 29, streak: -2, peak_streak: 6 } };
}

test("AXIS previews keep league statistics separate and request Arena regardless of the linked mode", async () => {
  const require = createRequire(import.meta.url);
  const ts = require("typescript");
  const { renderToStaticMarkup } = require("react-dom/server");
  const source = await readFile("components/AxisPlayerIdentity.tsx", "utf8");
  const compiled = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true } }).outputText;
  const identityModule = { exports: {} };
  const stubs = {
    "next/image": () => null,
    "@/components/LeaderboardPreview": { LeaderboardPreviewLink: () => null, LeaderboardPreviewProvider: () => null },
    "@/lib/i18n/context": { useI18n: () => ({ lang: "ru", t: (key) => key }) },
    "@/lib/axis-league": { axisProfileHref, axisKdaRatio, axisMatchHref },
    "@/lib/axis-player-profile": { axisPlayerHref },
  };
  new Function("require", "module", "exports", compiled)((name) => stubs[name] ?? require(name), identityModule, identityModule.exports);
  for (const mode of ["regular", "pve", "seasonal", "arena"]) {
    const identity = identityModule.exports.default({ player: { name: "Discord player", profile: { aid: 12345, mode } }, mmr: 1000 });
    assert.deepEqual(identity.props.meta, { mode: "arena", cycleId: null, arenaMode: "blastGang", generation: 0 });
    assert.equal(identity.props.children.props.aid, 12345);
    assert.equal(identity.props.children.props.href, "/player/arena/12345?arenaMode=axis");
    assert.equal(identity.props.detailsLabel, "axis.title");
  }
  const unlinked = identityModule.exports.default({ player: { name: "Discord player", profile: null }, mmr: null });
  assert.equal(unlinked.props.children.props.aid, null);
  assert.equal(unlinked.props.children.props.href, null);
  const player = { name: "Player", profile: null, position: 1, games: 5, wins: 3, losses: 2,
    winrate: .6, peakMmr: 1240, combatStats: { kills: 42, deaths: 0, assists: 8, matches: 3 },
    recentMatches: [{ number: 123, time: 1000, kills: 0, deaths: 0, assists: 0, won: false },
      { number: 124, time: 2000, kills: 12, deaths: 3, assists: 3, won: true }] };
  const filled = identityModule.exports.default({ player, mmr: 1025, averageKda: 2.5 });
  const header = renderToStaticMarkup(filled.props.detailsHeader("preview-name"));
  assert.match(header, /#1/); assert.match(header, /1\s025/); assert.match(header, /1\s240/);
  assert.match(header, /id="preview-name"/);
  const details = renderToStaticMarkup(filled.props.children.props.details);
  assert.match(details, /href="\/axis-league\/history\?match=123#axis-match-123"/);
  assert.match(details, /data-result="loss"/); assert.match(details, /data-result="win"/);
  assert.match(details, /50,00/); // Zero deaths uses a denominator of one.
  assert.doesNotMatch(details, /HS%|arena.metric.kd_ratio|NaN|undefined|axis.kda.coverage/);
  const empty = identityModule.exports.default({ player: { name: "Player", profile: null, games: 0, winrate: null }, mmr: null });
  assert.match(renderToStaticMarkup(empty.props.children.props.details), /axis.kda.empty/);
  assert.equal(axisKdaRatio({ kills: 0, deaths: 0, assists: 0 }), 0);

});
function page(rows = [row()], total = rows.length, pages = 1) {
  return { server_id: AXIS_SERVER_ID, channel_id: AXIS_CHANNEL_ID, display: "players",
    months: [{ month: "alltime", data: rows, pagination: { total_items: total, total_pages: pages } }] };
}
function store(t) {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  return createAxisLeagueStore(db);
}

test("match players rank by kills, fewer deaths, assists, then nickname without mutating the roster", () => {
  const player = (name, kills, deaths, assists) => ({ id: name, name, kda: { kills, deaths, assists } });
  const players = [
    { id: "missing", name: "Unknown", kda: null },
    player("Zulu", 10, 2, 5), player("Leader", 11, 20, 0),
    player("Bravo", 10, 2, 5), player("Assist", 10, 99, 6),
    player("FewerDeaths", 10, 1, 5), player("Zero", 0, 0, 0), player("MoreAssists", 10, 2, 6),
    { id: "omitted", name: "Absent" },
  ];
  const original = structuredClone(players);
  assert.deepEqual(sortAxisMatchPlayers(players, "en").map(p => p.name),
    ["Leader", "FewerDeaths", "MoreAssists", "Bravo", "Zulu", "Assist", "Zero", "Unknown", "Absent"]);
  assert.deepEqual(players, original);
  assert.deepEqual(sortAxisMatchPlayers(players.filter(p => p.kda == null), "en"), players.filter(p => p.kda == null));
  assert.deepEqual(sortAxisMatchPlayers([player("Яков", 1, 1, 1), player("Антон", 1, 1, 1), player("Борис", 1, 1, 1)], "ru").map(p => p.name),
    ["Антон", "Борис", "Яков"]);
});

test("match 5663 puts fewer deaths ahead of more assists when kills are tied", () => {
  const players = [
    { id: "1", name: "Shcherbak", kda: { kills: 21, deaths: 18, assists: 9 } },
    { id: "2", name: "Lapps_Twitch", kda: { kills: 21, deaths: 12, assists: 7 } },
    { id: "3", name: "W8Power", kda: { kills: 19, deaths: 16, assists: 6 } },
    { id: "4", name: "MSHK_Gummy", kda: { kills: 18, deaths: 16, assists: 7 } },
    { id: "5", name: "BogHblu", kda: { kills: 11, deaths: 17, assists: 7 } },
  ];
  assert.deepEqual(sortAxisMatchPlayers(players, "ru").map(player => player.name),
    ["Lapps_Twitch", "Shcherbak", "W8Power", "MSHK_Gummy", "BogHblu"]);
});

function historyMatch(number = 25) {
  return { guild_id: AXIS_SERVER_ID, game_num: number, game: "Arena League", time: "2026-10-02 23:36:08", winner: 1,
    teams: [[{ id: row().id, name: "Old name", mmr: 1100, mmr_change: -25 }], [{ id: "432141502412750859", name: "Winner", mmr: 1000, mmr_change: 25 }]],
    team_names: ["Team A", "Team B"], matchdata: [["Map", ["Fort"], "https://example.test/private-image"]] };
}
function historyPage(pageNumber = 1, total = 25) {
  return { data: Array.from({ length: Math.max(0, Math.min(25, total - (pageNumber - 1) * 25)) }, (_, i) => historyMatch(total - (pageNumber - 1) * 25 - i)),
    pagination: { current_page: pageNumber, per_page: AXIS_HISTORY_PAGE_SIZE, total_pages: Math.ceil(total / 25), total_items: total } };
}

test("Discord avatars accept only public avatar paths and discard arbitrary destinations", () => {
  const url = `https://cdn.discordapp.com/avatars/${row().id}/abc123.png?size=1024`;
  assert.equal(axisAvatarUrl(url), url.replace("1024", "128"));
  assert.equal(parseAxisPage(page([{ ...row(), avatar_url: url }])).players[0].avatarUrl, axisAvatarUrl(url));
  const body = historyPage(); body.data[0].teams[0][0].avatar_url = url;
  assert.equal(parseAxisHistory(body, 1).matches[0].teams[0].players[0].avatarUrl, axisAvatarUrl(url));
  for (const invalid of ["javascript:alert(1)", "https://evil.test/avatar.png", "https://cdn.discordapp.com/attachments/1/2/image.png", "http://cdn.discordapp.com/embed/avatars/0.png", "https://user@cdn.discordapp.com/embed/avatars/0.png", null]) assert.equal(axisAvatarUrl(invalid), null);
});

function seasonMatch(number, time, mmr = 1100, queueId = AXIS_CHANNEL_ID) {
  return { number, time, queueId, queue: "Arena League", winner: 0, maps: [], teams: [{ name: null,
    players: Array.from({ length: 10 }, (_, i) => ({ id: String(i + 1), name: `Player ${i}`, mmr, change: i < 5 ? 25 : -25, profile: null })) }] };
}

test("manual KDA stays with a match and Discord identity across refreshes, renames and reopen", (t) => {
  const sql = new DatabaseSync(":memory:"); t.after(() => sql.close());
  let db = createAxisLeagueStore(sql);
  const match = seasonMatch(100, AXIS_CURRENT_SEASON_START + 1);
  const snapshot = { matches: [match], page: 1, pages: 1, total: 1 };
  db.publishArchive(snapshot); db.publishHistory(snapshot);
  const kda = { kills: 12, deaths: 0, assists: 3 };
  db.setMatchStats(100, [{ discordId: "1", kda, expected: null }]);
  match.teams[0].players[0].name = "Renamed";
  db.publishArchive(snapshot); db.publishHistory(snapshot);
  db = createAxisLeagueStore(sql);
  assert.deepEqual(db.readHistory(1).matches[0].teams[0].players[0].kda, kda);
  assert.deepEqual(db.readSeasonHistory(1, "current").matches[0].teams[0].players[0].kda, kda);
  assert.equal(db.readSeasonHistory(1, "all").matches[0].teams[0].players[1].kda, null);
  db.setMatchStats(100, [{ discordId: "1", kda: null, expected: kda }]);
  assert.equal(db.readHistory(1).matches[0].teams[0].players[0].kda, null);
  db.setMatchStats(100, [{ discordId: "1", kda: { kills: 0, deaths: 0, assists: 0 }, expected: null }]);
  assert.deepEqual(db.readHistory(1).matches[0].teams[0].players[0].kda, { kills: 0, deaths: 0, assists: 0 });
});

test("standings sum saved KDA across current-season completed matches and track edits by Discord ID", (t) => {
  const sql = new DatabaseSync(":memory:"); t.after(() => sql.close());
  let db = createAxisLeagueStore(sql);
  db.publish(parseAxisPage(page([row("1", "New name"), row("2"), row("3")])).players);
  const matches = Array.from({ length: 29 }, (_, i) => seasonMatch(i + 1, AXIS_CURRENT_SEASON_START + i));
  matches.push(seasonMatch(30, AXIS_CURRENT_SEASON_START - 1),
    seasonMatch(31, AXIS_CURRENT_SEASON_START + 31, 1100, "other"), seasonMatch(32, null));
  matches[27].winner = -1; // Cancelled.
  matches[28].winner = null; // No result.
  const drawn = seasonMatch(33, AXIS_CURRENT_SEASON_START + 33); drawn.winner = -2; matches.push(drawn);
  const snapshot = { page: 1, pages: 2, total: matches.length, matches };
  db.publishArchive(snapshot); db.publishHistory(snapshot);
  const kda = { kills: 12, deaths: 3, assists: 5 }, zero = { kills: 0, deaths: 0, assists: 0 };
  const second = { kills: 8, deaths: 4, assists: 2 };
  for (const [number, stats] of [[1, kda], [2, zero], [27, second], [28, kda], [29, kda], [30, kda], [31, kda], [32, kda], [33, { kills: 3, deaths: 1, assists: 4 }]]) {
    db.setMatchStats(number, [{ discordId: "1", kda: stats, expected: null }]);
  }
  db.setMatchStats(1, [{ discordId: "3", kda: zero, expected: null }]);
  // Reimports and overlapping history pages cannot duplicate saved match totals.
  db.publishArchive(snapshot); db.publishHistory({ ...snapshot, page: 2 });
  db = createAxisLeagueStore(sql);
  const stats = () => db.read().players.find(player => player.id === "1").combatStats;
  assert.deepEqual(stats(), { kills: 23, deaths: 8, assists: 11, matches: 4 });
  assert.deepEqual(db.read().players[0].recentMatches.map(match => match.number), [1, 2, 27, 33]);
  assert.deepEqual(db.read().players[0].recentMatches.map(match => match.won), [true, true, true, null]);
  assert.ok(Math.abs(db.read().averageKda - (17 / 3 + 2.5 + 7) / 5) < 1e-9);
  assert.equal(db.read().players.find(player => player.id === "2").combatStats, null);
  assert.deepEqual(db.read().players.find(player => player.id === "3").combatStats, { ...zero, matches: 1 });
  const edited = { kills: 2, deaths: 1, assists: 0 };
  db.setMatchStats(1, [{ discordId: "1", kda: edited, expected: kda }]);
  assert.deepEqual(stats(), { kills: 13, deaths: 6, assists: 6, matches: 4 });
  db.setMatchStats(27, [{ discordId: "1", kda: null, expected: second }]);
  assert.deepEqual(stats(), { kills: 5, deaths: 2, assists: 4, matches: 3 });
  // Corrected upstream rosters must not attribute stale KDA to a former participant.
  matches[0].teams[0].players = matches[0].teams[0].players.filter(player => player.id !== "1");
  db.publishArchive(snapshot);
  assert.deepEqual(stats(), { kills: 3, deaths: 1, assists: 4, matches: 2 });
});

test("KDA batches reject stale edits atomically and cannot edit people outside a match", (t) => {
  const db = store(t); const match = seasonMatch(1, AXIS_CURRENT_SEASON_START + 1);
  db.publishHistory({ matches: [match], page: 1, pages: 1, total: 1 });
  const kda = { kills: 3, deaths: 1, assists: 2 };
  db.setMatchStats(1, [{ discordId: "1", kda, expected: null }]);
  assert.throws(() => db.setMatchStats(1, [{ discordId: "2", kda, expected: null }, { discordId: "1", kda: null, expected: null }]), AxisKdaConflict);
  assert.equal(db.readHistory(1).matches[0].teams[0].players[1].kda, null);
  assert.throws(() => db.setMatchStats(1, [{ discordId: "999", kda, expected: null }]), RangeError);
  assert.throws(() => db.setMatchStats(99, [{ discordId: "1", kda, expected: null }]), RangeError);
  for (const invalid of [-1, 1.5, 10000, "2", null]) assert.throws(() => parseAxisKdaChanges([{ discordId: "1", kda: { ...kda, deaths: invalid }, expected: null }]), TypeError);
  assert.throws(() => parseAxisKdaChanges([{ discordId: "1", kda }]), TypeError);
  assert.throws(() => parseAxisKdaChanges([{ discordId: "1", kda, expected: null }, { discordId: "1", kda, expected: null }]), TypeError);
});

test("round scores persist with match KDA and stale score updates cannot partially save player stats", (t) => {
  const db = store(t); const match = seasonMatch(55, AXIS_CURRENT_SEASON_START + 1);
  match.teams.push({ name: "Team B", players: [] });
  const snapshot = { matches: [match], page: 1, pages: 1, total: 1 };
  db.publishArchive(snapshot); db.publishHistory(snapshot);
  const kda = { kills: 7, deaths: 3, assists: 2 };
  const score = { a: 7, b: 5 };
  db.setMatchStats(55, [{ discordId: "1", kda, expected: null }], { score, expected: null });
  db.publishArchive(snapshot); db.publishHistory(snapshot);
  assert.deepEqual(db.readSeasonHistory(1, "current").matches[0].rounds, score);
  assert.deepEqual(db.readHistory(1).matches[0].rounds, score);
  assert.throws(() => db.setMatchStats(55, [{ discordId: "2", kda, expected: null }], { score: { a: 1, b: 0 }, expected: null }), AxisKdaConflict);
  assert.equal(db.readHistory(1).matches[0].teams[0].players[1].kda, null);
  for (const a of [-1, 1.5, 10000, "7"]) assert.throws(() => db.setMatchStats(55, [], { score: { a, b: 0 }, expected: score }), TypeError);
  db.setMatchStats(55, [], { score: { a: 0, b: 0 }, expected: score });
  assert.deepEqual(db.readHistory(1).matches[0].rounds, { a: 0, b: 0 });
  db.setMatchStats(55, [], { score: null, expected: { a: 0, b: 0 } });
  assert.equal(db.readHistory(1).matches[0].rounds, null);
  assert.deepEqual(db.readHistory(1).matches[0].teams[0].players[0].kda, kda);
});

test("seasons require a mass returning-player reset and preserve the confirmed Moscow boundary", () => {
  const start = Date.UTC(2026, 8, 1);
  const first = seasonMatch(1, start);
  const ordinary = seasonMatch(2, start + 1000, 1125);
  ordinary.teams[0].players[0].mmr = 1000;
  const reset = seasonMatch(3, start + 2000, 1000);
  const current = seasonMatch(4, AXIS_CURRENT_SEASON_START + 60_000, 1000);
  const seasons = detectAxisSeasons([current, reset, ordinary, first, seasonMatch(5, start + 3000, 1000, "other")]);
  assert.equal(seasons.length, 3);
  assert.equal(seasons[0].startsAt, Date.parse("2026-10-15T22:59:00Z"));
  assert.equal(seasons[0].inferred, false);
  assert.equal(seasons[1].firstMatch, 3);
  assert.equal(seasons[1].inferred, true);
  assert.equal(seasons[2].matches, 2);
  assert.deepEqual(detectAxisSeasons([]).map(s => s.id), ["current"]);
});

test("season pages exclude other queues and unknown times while the full archive retains them", (t) => {
  const db = store(t);
  const matches = Array.from({ length: 26 }, (_, i) => seasonMatch(i + 1, AXIS_CURRENT_SEASON_START + i * 1000));
  matches.push(seasonMatch(27, null), seasonMatch(28, AXIS_CURRENT_SEASON_START, 1000, "other"));
  db.publishArchive({ page: 1, pages: 1, total: matches.length, matches }, 1000);
  const first = db.readSeasonHistory(1, "current", 1000);
  assert.equal(first.total, 26); assert.equal(first.pages, 2); assert.equal(first.matches.length, 25);
  assert.equal(db.readSeasonHistory(2, "current", 1000).matches[0].number, 1);
  assert.equal(db.readSeasonHistory(1, "all", 1000).total, 28);
  assert.equal(first.archiveComplete, true);
  assert.throws(() => db.readSeasonHistory(1, "match-999"), RangeError);
  db.failArchiveRefresh();
  assert.equal(db.readSeasonHistory(1, "current", 1000).stale, true);
  assert.equal(db.readSeasonHistory(1, "current", 1000).total, 26);
});

test("future mass resets create another season without erasing the confirmed boundary", () => {
  const first = seasonMatch(100, AXIS_CURRENT_SEASON_START + 1000, 1000);
  const next = seasonMatch(101, AXIS_CURRENT_SEASON_START + 2000, 1200);
  const reset = seasonMatch(102, AXIS_CURRENT_SEASON_START + 3000, 1000);
  const seasons = detectAxisSeasons([first, next, reset]);
  assert.equal(seasons.length, 2);
  assert.equal(seasons[0].id, "current"); assert.equal(seasons[0].inferred, true);
  assert.equal(seasons[1].startsAt, AXIS_CURRENT_SEASON_START);
  assert.equal(seasons[1].inferred, false);
});

test("a mass rating reset in a draw starts a season and draws retain rating evidence", () => {
  const first = { ...seasonMatch(5916, AXIS_CURRENT_SEASON_START + 1000, 1200), winner: -2 };
  first.teams[0].players.forEach(player => { player.change = 0; });
  const reset = { ...seasonMatch(5917, Date.parse("2026-11-04T13:40:30Z"), 1000), winner: -2 };
  reset.teams[0].players.forEach(player => { player.change = 0; });
  const next = seasonMatch(5918, reset.time + 1000, 1000);
  const seasons = detectAxisSeasons([next, reset, first]);
  assert.equal(seasons.length, 2);
  assert.equal(seasons[0].firstMatch, 5917);
  assert.equal(seasons[0].startsAt, reset.time);
  assert.equal(seasons[0].matches, 2, "the following decisive match must not create another season");
  assert.equal(seasons[1].endsAt, reset.time);
});

test("cancelled, unresolved and minority resets cannot start a season or consume rating evidence", () => {
  const first = seasonMatch(100, AXIS_CURRENT_SEASON_START + 1000, 1200);
  for (const winner of [-1, null]) {
    const cancelled = { ...seasonMatch(101, first.time + 1000, 1000), winner };
    const reset = seasonMatch(102, first.time + 2000, 1000);
    assert.equal(detectAxisSeasons([first, cancelled]).length, 1);
    assert.equal(detectAxisSeasons([first, cancelled, reset])[0].firstMatch, 102);
  }
  for (const count of [1, 5, 7]) {
    const partial = { ...seasonMatch(101, first.time + 1000, 1200), winner: -2 };
    partial.teams[0].players.slice(0, count).forEach(player => { player.mmr = 1000; });
    assert.equal(detectAxisSeasons([first, partial]).length, 1);
  }
});

test("legacy season summaries are rebuilt once from saved draws without waiting for another match", t => {
  const sql = new DatabaseSync(":memory:"); t.after(() => sql.close());
  const first = seasonMatch(5916, AXIS_CURRENT_SEASON_START + 1000, 1200);
  const reset = { ...seasonMatch(5917, Date.parse("2026-11-04T13:40:30Z"), 1000), winner: -2 };
  reset.teams[0].players.forEach(player => { player.change = 0; });
  const oldSeasons = detectAxisSeasons([first, { ...reset, winner: null }]);
  sql.exec("CREATE TABLE axis_archive_seasons (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT); CREATE TABLE axis_archive_matches (number INTEGER PRIMARY KEY, payload TEXT NOT NULL)");
  sql.prepare("INSERT INTO axis_archive_seasons VALUES(1,?)").run(JSON.stringify(oldSeasons));
  for (const match of [first, reset]) sql.prepare("INSERT INTO axis_archive_matches VALUES(?,?)").run(match.number, JSON.stringify(match));
  const db = createAxisLeagueStore(sql);
  sql.prepare("UPDATE axis_archive_state SET complete=1,updated_at=1000 WHERE id=1").run();
  const current = db.readSeasonHistory(1, "current");
  assert.deepEqual(current.matches.map(match => match.number), [5917]);
  assert.equal(current.summary.played, 1);
  assert.equal(current.seasons[1].firstMatch, 5916);
  assert.deepEqual(db.readSeasonHistory(1, current.seasons[1].id).matches.map(match => match.number), [5916]);
  assert.equal(db.read().currentSeason.startsAt, reset.time);
  assert.equal(db.readSeasonHistory(1, "all").total, 2);
  sql.exec("CREATE TRIGGER no_repeat_season_migration BEFORE UPDATE ON axis_archive_seasons BEGIN SELECT RAISE(ABORT,'season migration repeated'); END");
  const reopened = createAxisLeagueStore(sql);
  assert.equal(reopened.readSeasonHistory(1, "current").seasons[0].firstMatch, 5917);
  reopened.publishArchive({ page: 1, pages: 1, total: 2, matches: [first, reset] });
});

test("history statistics cover every selected page and count completed matches and distinct maps", t => {
  const db = store(t);
  assert.deepEqual(db.readSeasonHistory(1, "current").summary, { played: 0, winsA: 0, winsB: 0, maps: [], averageWinProbability: null });
  const matches = Array.from({ length: 27 }, (_, i) => ({
    ...seasonMatch(i + 2, AXIS_CURRENT_SEASON_START + i),
    winner: i < 15 ? 0 : 1, maps: i < 20 ? ["Bowl", "Bowl"] : ["Air Pit", "Bowl"],
  }));
  matches.push(
    { ...seasonMatch(29, AXIS_CURRENT_SEASON_START + 28), winner: -2, maps: ["Air Pit"] },
    { ...seasonMatch(30, AXIS_CURRENT_SEASON_START + 29), winner: -1, maps: ["Cancelled"] },
    { ...seasonMatch(31, AXIS_CURRENT_SEASON_START + 30), winner: null, maps: ["Unknown"] },
    { ...seasonMatch(1, AXIS_CURRENT_SEASON_START - 1), maps: ["Old season"] },
    { ...seasonMatch(32, AXIS_CURRENT_SEASON_START, 1100, "other"), maps: ["Other queue"] },
    { ...seasonMatch(33, null), maps: [] },
  );
  db.publishArchive({ page: 1, pages: 1, total: matches.length, matches });
  const expected = { played: 28, winsA: 15, winsB: 12, maps: [{ name: "Bowl", matches: 27 }, { name: "Air Pit", matches: 8 }], averageWinProbability: null };
  assert.deepEqual(db.readSeasonHistory(1, "current").summary, expected);
  assert.deepEqual(db.readSeasonHistory(2, "current").summary, expected);
  const filtered = db.readSeasonHistory(1, "current", undefined, "Bowl");
  assert.equal(filtered.map, "Bowl");
  assert.equal(filtered.total, 27); assert.equal(filtered.pages, 2); assert.equal(filtered.matches.length, 25);
  assert(filtered.matches.every(match => match.maps.includes("Bowl")));
  assert.equal(db.readSeasonHistory(2, "current", undefined, "Bowl").matches.length, 2);
  assert.deepEqual(filtered.summary, expected, "map filtering must retain the season summary and map choices");
  assert.equal(db.readSeasonHistory(1, "current", undefined, "Air Pit").total, 8);
  assert.equal(db.readSeasonHistory(1, "current", undefined, "Old season").total, 0);
  assert.equal(db.readSeasonHistory(1, "all", undefined, "Old season").total, 1);
  assert.equal(db.readSeasonHistory(1, "all", undefined, "Bowl' OR 1=1 --").total, 0);
  const all = db.readSeasonHistory(1, "all").summary;
  assert.equal(all.played, 31); assert.equal(all.winsA, 18); assert.equal(all.winsB, 12);
  assert.deepEqual(all.maps.slice(2), [{ name: "Old season", matches: 1 }, { name: "Other queue", matches: 1 }]);
  matches[0].winner = 1;
  db.publishArchive({ page: 1, pages: 1, total: matches.length, matches });
  assert.equal(db.readSeasonHistory(1, "current").summary.winsB, 13);
  const previousSeason = db.readSeasonHistory(1, "all").seasons.find(season => !season.current);
  assert.deepEqual(db.readSeasonHistory(1, previousSeason.id).summary, {
    played: 1, winsA: 1, winsB: 0, maps: [{ name: "Old season", matches: 1 }], averageWinProbability: null,
  });
});

test("history summary scans are reused across pages/maps and invalidated by another store handle", t => {
  const sql = new DatabaseSync(":memory:"); t.after(() => sql.close());
  let scans = 0;
  const measured = { exec: sql.exec.bind(sql), prepare(query) {
    if (query.includes("AS played") || query.includes("SELECT name,COUNT(*) AS matches")) scans++;
    return sql.prepare(query);
  } };
  const reader = createAxisLeagueStore(measured), writer = createAxisLeagueStore(sql);
  const one = { ...seasonMatch(1, AXIS_CURRENT_SEASON_START), maps: ["Bowl"], winner: 0 };
  writer.publishArchive({ page: 1, pages: 1, total: 1, matches: [one] }, 1000);
  const first = reader.readSeasonHistory(1, "current").summary;
  assert.equal(scans, 2);
  assert.equal(reader.readSeasonHistory(2, "current").summary, first);
  assert.equal(reader.readSeasonHistory(1, "current", undefined, "Bowl").summary, first);
  assert.equal(scans, 2, "page/map reads must not rescan the same season");
  writer.publishArchive({ page: 1, pages: 1, total: 1, matches: [one] }, 2000);
  assert.equal(reader.readSeasonHistory(1, "current").summary, first);
  assert.equal(scans, 2, "unchanged refreshes retain cached aggregates");
  writer.publishArchive({ page: 1, pages: 1, total: 1, matches: [{ ...one, winner: 1, maps: ["Air Pit"] }] }, 2000);
  assert.deepEqual(reader.readSeasonHistory(1, "current").summary, { played: 1, winsA: 0, winsB: 1, maps: [{ name: "Air Pit", matches: 1 }], averageWinProbability: null });
  assert.equal(scans, 4, "same-timestamp changes on another handle invalidate aggregates");
});

test("persisted season summaries survive reopen, skip unchanged imports and update across store handles", (t) => {
  const sql = new DatabaseSync(":memory:"); t.after(() => sql.close());
  const one = createAxisLeagueStore(sql), two = createAxisLeagueStore(sql);
  const matches = Array.from({ length: 60 }, (_, i) => seasonMatch(i + 1, AXIS_CURRENT_SEASON_START + i));
  const snapshot = { page: 1, pages: 1, total: matches.length, matches };
  one.publishArchive(snapshot, 1000);
  assert.equal(two.readSeasonHistory(3, "current").matches.length, 10);
  const before = sql.prepare("SELECT total_changes() AS n").get().n;
  one.publishArchive(snapshot, 1000);
  assert.equal(sql.prepare("SELECT total_changes() AS n").get().n - before, 1, "unchanged matches and season summaries must not be rewritten");
  matches[59].time = AXIS_CURRENT_SEASON_START - 1;
  one.publishArchive(snapshot, 1000);
  assert.equal(two.readSeasonHistory(1, "current").total, 59);
  assert.equal(two.readSeasonHistory(1, "all").total, 60);
  const reopened = createAxisLeagueStore(sql);
  assert.equal(reopened.readSeasonHistory(1, "current").total, 59);
  // Existing installations build the summary once from their saved archive.
  sql.prepare("UPDATE axis_archive_seasons SET payload=NULL").run();
  assert.equal(reopened.readSeasonHistory(1, "current").total, 59);
  assert.ok(sql.prepare("SELECT payload FROM axis_archive_seasons").get().payload);
});

test("season games count completed AXIS matches once, excluding cancellations and other queues", (t) => {
  const db = store(t);
  assert.equal(db.read().currentSeason.games, null);
  const matches = [seasonMatch(1, AXIS_CURRENT_SEASON_START + 1),
    { ...seasonMatch(2, AXIS_CURRENT_SEASON_START + 2), winner: -2 },
    { ...seasonMatch(3, AXIS_CURRENT_SEASON_START + 3), winner: -1 },
    { ...seasonMatch(4, AXIS_CURRENT_SEASON_START + 4), winner: null },
    seasonMatch(5, AXIS_CURRENT_SEASON_START + 5, 1100, "another-queue"),
    seasonMatch(6, AXIS_CURRENT_SEASON_START - 1)];
  db.publishArchive({ page: 1, pages: 1, total: matches.length, matches });
  assert.equal(db.read().currentSeason.games, 2);
});

test("partial archives do not report an incomplete season count as the full number of games", (t) => {
  const db = store(t);
  const matches = Array.from({ length: 25 }, (_, i) => seasonMatch(100 - i, AXIS_CURRENT_SEASON_START + i));
  db.publishArchive({ page: 1, pages: 4, total: 100, matches });
  assert.equal(db.read().currentSeason.games, null);
  matches.forEach((match, i) => { if (i >= 2) match.time = AXIS_CURRENT_SEASON_START - 1; });
  db.publishArchive({ page: 1, pages: 4, total: 100, matches });
  assert.equal(db.read().currentSeason.games, 2);
});

test("archive refresh imports bounded pages, coordinates store handles and retains data on failure", async (t) => {
  const db = store(t); let calls = 0;
  const request = async url => {
    calls++;
    assert.equal(url.searchParams.get("page_size"), "50");
    const body = historyPage(1, 1); body.pagination.per_page = 50;
    body.data[0].queue_channel = AXIS_CHANNEL_ID;
    return Response.json(body);
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS + 1);
  assert.equal(calls, 1); assert.equal(db.archiveState().complete, 1);
  await refreshAxisArchive(db, async () => { throw new Error("offline"); }, AXIS_REFRESH_MS * 2);
  assert.equal(db.readSeasonHistory(1, "all").matches.length, 1);
  assert.equal(db.readSeasonHistory(1, "all").stale, true);
});

test("complete archives reconcile older pages and catch up missing matches after an outage", async (t) => {
  const db = store(t);
  db.publishArchive({ page: 1, pages: 1, total: 1, matches: [seasonMatch(1, AXIS_CURRENT_SEASON_START)] });
  const calls = [];
  let total = 1;
  const request = async (url) => {
    const size = Number(url.searchParams.get("page_size"));
    const page = Number(url.searchParams.get("page"));
    calls.push([page, size]);
    return Response.json({ data: Array.from({ length: Math.max(0, Math.min(size, total - (page - 1) * size)) }, (_, i) => historyMatch(total - (page - 1) * size - i)),
      pagination: { current_page: page, per_page: size, total_pages: Math.ceil(total / size), total_items: total } });
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.deepEqual(calls, [[1, 50]]);
  // A saved cursor from an earlier import must not skip a gap after a longer outage.
  db.publishArchive({ page: 7, pages: 20, total: 1, matches: [] });
  total = 127; calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS * 2);
  assert.deepEqual(calls, [[1, 50], [2, 50], [3, 50]]);
  assert.equal(db.archiveState().complete, 1);
  assert.equal(db.readSeasonHistory(1, "all").total, 127);
  assert.equal(db.readSeasonHistory(6, "all").matches.at(-1).number, 1);
  calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS * 3);
  assert.deepEqual(calls, [[1, 50], [2, 50], [3, 50]]);
});

test("completed archives revisit cancellations beyond the head, resume across handles and retain manual data", async t => {
  const sql = new DatabaseSync(":memory:"); t.after(() => sql.close());
  let db = createAxisLeagueStore(sql);
  const cancelled = new Set(), calls = [];
  const request = async url => {
    const size = Number(url.searchParams.get("page_size")), page = Number(url.searchParams.get("page"));
    calls.push(page);
    return Response.json({ data: Array.from({ length: Math.max(0, Math.min(size, 251 - (page - 1) * size)) }, (_, i) => {
      const match = historyMatch(251 - (page - 1) * size - i);
      match.queue_channel = AXIS_CHANNEL_ID; match.time = "2026-10-17 12:00:00";
      if (cancelled.has(match.game_num)) {
        match.winner = -1;
        for (const player of match.teams.flat()) player.mmr_change = 0;
      }
      return match;
    }), pagination: { current_page: page, per_page: size, total_pages: Math.ceil(251 / size), total_items: 251 } });
  };
  for (let page = 1; page <= 6; page++) {
    const url = new URL("https://example.test"); url.search = new URLSearchParams({ page, page_size: 50 });
    db.publishArchive(parseAxisHistory(await (await request(url)).json(), page, 50));
  }
  db.publish(parseAxisPage(page()).players);
  db.setProfile(row().id, { aid: 12345, mode: "arena" });
  const kda = { kills: 12, deaths: 3, assists: 4 }, score = { a: 7, b: 11 };
  for (const number of [20, 225]) db.setMatchStats(number, [{ discordId: row().id, kda, expected: null }], { score, expected: null });
  const photo = { revision: "a".repeat(64), width: 128, height: 72, data: Buffer.from("saved photo") };
  db.setMatchPhoto(20, null, photo);
  assert.equal(db.read().currentSeason.games, 251);
  assert.equal(db.read().players[0].combatStats.matches, 2);
  assert.equal(db.readPlayerProfile(12345).archivedGames, 251);
  cancelled.add(20); cancelled.add(225); calls.length = 0;
  // HTTP fallbacks share the lease: they must advance reconciliation too.
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS, true);
  assert.deepEqual(calls, [1, 2, 3]);
  assert.equal(db.readMatchHistory(225).matches[0].winner, -1, "records 26–50 cannot fall between page sizes");
  assert.equal(db.readMatchHistory(20).matches[0].winner, 1);
  assert.equal(db.archiveState().next_page, 4);
  db = createAxisLeagueStore(sql); calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS * 2);
  assert.deepEqual(calls, [1, 4, 5]);
  const match = db.readMatchHistory(20).matches[0];
  assert.equal(match.winner, -1);
  assert.equal(match.teams[0].players[0].change, 0);
  assert.deepEqual(match.teams[0].players[0].kda, kda);
  assert.deepEqual(match.rounds, score);
  assert.deepEqual(Buffer.from(db.readMatchPhoto(20).data), photo.data);
  assert.equal(db.read().currentSeason.games, 249);
  assert.equal(db.read().players[0].combatStats, null);
  assert.equal(db.readPlayerProfile(12345).archivedGames, 249);
  calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS * 3);
  assert.deepEqual(calls, [1, 6], "stop at the last page instead of duplicating wrapped pages");
  calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS * 4);
  assert.deepEqual(calls, [1, 2, 3], "reconciliation repeats after reaching the end");
});

test("failed reconciliation retains earlier corrections and retries the failed page", async t => {
  const db = store(t), calls = [];
  db.publishArchive({ page: 1, pages: 3, total: 150, matches: Array.from({ length: 150 }, (_, i) => seasonMatch(i + 1, AXIS_CURRENT_SEASON_START + i)) });
  const request = async url => {
    const page = Number(url.searchParams.get("page")); calls.push(page);
    if (page === 3) throw new Error("older page offline");
    const body = { data: Array.from({ length: 50 }, (_, i) => ({ ...historyMatch(150 - (page - 1) * 50 - i), winner: -1 })),
      pagination: { current_page: page, per_page: 50, total_pages: 3, total_items: 150 } };
    return Response.json(body);
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.deepEqual(calls, [1, 2, 3]);
  assert.equal(db.readMatchHistory(51).matches[0].winner, -1);
  assert.equal(db.readMatchHistory(1).matches[0].winner, 0);
  assert.equal(db.archiveState().complete, 1);
  assert.equal(db.archiveState().next_page, 3);
  assert.equal(db.archiveState().last_error, 1);
  calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS * 2);
  assert.deepEqual(calls, [1, 3]);
});

test("timed-out archive reads retry once with a fresh budget and stay fresh", async (t) => {
  const db = store(t), calls = [];
  let stalled = true;
  const request = async (url) => {
    const page = Number(url.searchParams.get("page")), size = Number(url.searchParams.get("page_size"));
    calls.push(page);
    if (page === 2 && stalled) {
      stalled = false;
      throw new DOMException("The operation was aborted due to timeout", "TimeoutError");
    }
    return Response.json({ data: Array.from({ length: Math.min(size, 120 - (page - 1) * size) }, (_, i) => historyMatch(120 - (page - 1) * size - i)),
      pagination: { current_page: page, per_page: size, total_pages: Math.ceil(120 / size), total_items: 120 } });
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.deepEqual(calls, [1, 2, 2, 3]);
  assert.equal(db.archiveState().last_error, 0);
  assert.equal(db.readSeasonHistory(1, "all", AXIS_REFRESH_MS + 1).stale, false);
});

test("a dropped archive connection is retried like a stall", async (t) => {
  const db = store(t), calls = [];
  let dropped = true;
  const request = async (url) => {
    const page = Number(url.searchParams.get("page")), size = Number(url.searchParams.get("page_size"));
    calls.push(page);
    if (page === 2 && dropped) {
      dropped = false;
      throw Object.assign(new TypeError("terminated"), { cause: { name: "SocketError", code: "UND_ERR_SOCKET" } });
    }
    return Response.json({ data: Array.from({ length: Math.min(size, 120 - (page - 1) * size) }, (_, i) => historyMatch(120 - (page - 1) * size - i)),
      pagination: { current_page: page, per_page: size, total_pages: Math.ceil(120 / size), total_items: 120 } });
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.deepEqual(calls, [1, 2, 2, 3]);
  assert.equal(db.archiveState().last_error, 0);
});

test("bootstrap head reads keep a single attempt", async (t) => {
  const db = store(t), calls = [];
  const request = async (url) => {
    calls.push(Number(url.searchParams.get("page")));
    throw new DOMException("The operation was aborted due to timeout", "TimeoutError");
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS, true, 0);
  assert.deepEqual(calls, [1]);
  assert.equal(db.archiveState().last_error, 1);
});

test("initial archive import stays bounded and resumes the next 50-match page", async (t) => {
  const db = store(t); const calls = [];
  const publish = db.publishArchiveBatch.bind(db), batches = [];
  db.publishArchiveBatch = (pages, now) => { batches.push(pages.map(page => page.page)); return publish(pages, now); };
  const request = async url => {
    const page = Number(url.searchParams.get("page"));
    const size = Number(url.searchParams.get("page_size"));
    calls.push(page); assert.equal(size, 50);
    return Response.json({ data: Array.from({ length: Math.min(size, 151 - (page - 1) * size) }, (_, i) => historyMatch(151 - (page - 1) * size - i)),
      pagination: { current_page: page, per_page: size, total_pages: 4, total_items: 151 } });
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.deepEqual(calls, [1, 2, 3]); assert.equal(db.archiveState().complete, 0);
  assert.deepEqual(batches, [[1, 2, 3]], "one worker tick publishes all pages together");
  assert.equal(db.readSeasonHistory(1, "all").total, 150);
  calls.length = 0;
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS + 30_000);
  assert.deepEqual(calls, [1, 4]); assert.equal(db.archiveState().complete, 1);
  assert.equal(db.readSeasonHistory(1, "all").total, 151);
});

test("a failed later archive fetch publishes earlier pages once without exposing an intermediate archive", async t => {
  const db = store(t), publish = db.publishArchiveBatch.bind(db), batches = [];
  db.publishArchiveBatch = (pages, now) => { batches.push(pages.map(page => page.page)); return publish(pages, now); };
  const request = async url => {
    const page = Number(url.searchParams.get("page"));
    assert.equal(db.readSeasonHistory(1, "all").matches.length, 0, "network fetches cannot expose a partial transaction");
    if (page === 3) throw new Error("third page offline");
    return Response.json({ data: Array.from({ length: 50 }, (_, i) => historyMatch(150 - (page - 1) * 50 - i)),
      pagination: { current_page: page, per_page: 50, total_pages: 3, total_items: 150 } });
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.deepEqual(batches, [[1, 2]]);
  assert.equal(db.readSeasonHistory(1, "all").total, 100);
  assert.equal(db.archiveState().next_page, 3);
  assert.equal(db.archiveState().complete, 0);
  assert.equal(db.archiveState().last_error, 1);
});

test("HTTP bootstrap refreshes leave import slots to the worker", async (t) => {
  const db = store(t); const calls = [];
  db.publishArchive({ page: 1, pages: 3, total: 127, matches: [seasonMatch(1, AXIS_CURRENT_SEASON_START)] });
  const request = async url => {
    const page = Number(url.searchParams.get("page")), size = Number(url.searchParams.get("page_size"));
    calls.push([page, size]);
    return Response.json({ data: Array.from({ length: Math.min(size, 127 - (page - 1) * size) }, (_, i) => historyMatch(127 - (page - 1) * size - i)),
      pagination: { current_page: page, per_page: size, total_pages: Math.ceil(127 / size), total_items: 127 } });
  };
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS, true);
  assert.equal(db.archiveState().complete, 0);
  assert.equal(db.archiveState().next_page, 2, "head requests must restart the cursor atomically when they discover a gap");
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS + 30_000, true);
  assert.deepEqual(calls, [[1, 25]], "HTTP fallback must not take the worker's next import slot");
  await refreshAxisArchive(db, request, AXIS_REFRESH_MS + 30_000);
  assert.deepEqual(calls, [[1, 25], [1, 50], [2, 50], [3, 50]]);
  assert.equal(db.archiveState().complete, 1);
  assert.equal(db.readSeasonHistory(1, "all").total, 127);
});

test("history retains exact player identity, interprets UTC, and strips unrelated metadata", () => {
  const data = parseAxisHistory(historyPage(), 1);
  assert.equal(data.matches[0].time, Date.UTC(2026, 9, 2, 23, 36, 8));
  assert.equal(data.matches[0].teams[0].players[0].id, row().id);
  assert.equal(data.matches[0].teams[0].players[0].change, -25);
  assert.deepEqual(data.matches[0].maps, ["Fort"]);
  assert.equal(JSON.stringify(data).includes("private-image"), false);
  assert.equal(parseAxisHistory(historyPage(2, 26), 2).matches.length, 1);
  assert.equal(parseAxisHistory(historyPage(1, 0), 1).matches.length, 0);
  assert.equal(parseAxisHistory(historyPage(5, 26), 5).matches.length, 0);
});

test("history accepts cancelled, drawn, missing results and hidden ratings", () => {
  const body = historyPage();
  body.data[0] = { ...historyMatch(), time: null, winner: null, teams: [], game: null, matchdata: null };
  body.data[1].winner = -1;
  body.data[2].winner = -2;
  body.data[3].show_mmr = false;
  body.data[3].teams[0][0].mmr = "hidden";
  const data = parseAxisHistory(body, 1);
  assert.deepEqual(data.matches.slice(0, 3).map((match) => match.winner), [null, -1, -2]);
  assert.equal(data.matches[0].time, null);
  assert.equal(data.matches[3].teams[0].players[0].mmr, null);
  assert.equal(data.matches[3].teams[0].players[0].change, null);
});

test("malformed or incomplete history cannot replace a saved page", () => {
  for (const corrupt of [
    (body) => body.data.pop(),
    (body) => body.data[0].guild_id = "other",
    (body) => body.data[0].teams[0][0].id = Number(row().id),
    (body) => body.data[0].time = "nonsense",
    (body) => body.data[0].winner = 2,
    (body) => body.data[0].game_num = body.data[1].game_num,
    (body) => body.pagination.current_page = 2,
    (body) => body.pagination.total_items = 27,
  ]) {
    const body = historyPage(); corrupt(body);
    assert.throws(() => parseAxisHistory(body, 1), TypeError);
  }
});

test("archive fetch uses a fixed server, bounded page size and newest-first order", async (t) => {
  const calls = [];
  await refreshAxisArchive(store(t), async (url, options) => {
    calls.push({ url, options });
    const body = historyPage(1, 1); body.pagination.per_page = 50;
    return Response.json(body);
  }, AXIS_REFRESH_MS);
  assert.equal(calls.length, 1);
  const { url, options } = calls[0];
  assert.equal(url.origin, "https://api.neatqueue.com");
  assert.equal(url.pathname, `/api/v1/history/${AXIS_SERVER_ID}`);
  assert.equal(url.searchParams.get("page"), "1");
  assert.equal(url.searchParams.get("page_size"), "50");
  assert.equal(url.searchParams.get("order"), "desc");
  assert.equal(options.cache, "no-store");
  assert.ok(options.signal instanceof AbortSignal);
});

test("history snapshots use current admin links even after a player leaves the standings", (t) => {
  const db = store(t);
  db.publish(parseAxisPage(page()).players);
  db.setProfile(row().id, { aid: 12345, mode: "arena" });
  db.publishHistory(parseAxisHistory(historyPage(), 1), 1000);
  db.publish([]);
  const read = db.readHistory(1, 1000);
  assert.equal(read.matches[0].teams[0].players[0].name, "Old name");
  assert.deepEqual(read.matches[0].teams[0].players[0].profile, { aid: 12345, mode: "arena" });
  assert.equal(read.stale, false);
  assert.equal(db.readHistory(1, 1000 + AXIS_REFRESH_MS * 2 + 1).stale, true);
});

test("concurrent archive refreshes share one request and retain saved data on failure", async (t) => {
  const db = store(t);
  let calls = 0, release;
  const gate = new Promise((resolve) => { release = resolve; });
  const request = async () => { calls++; await gate; const body = historyPage(1, 1); body.pagination.per_page = 50; return Response.json(body); };
  const first = refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  const duplicate = refreshAxisArchive(db, request, AXIS_REFRESH_MS);
  assert.equal(calls, 1);
  release(); await Promise.all([first, duplicate]);
  assert.equal(db.readSeasonHistory(1, "all").matches.length, 1);
  await refreshAxisArchive(db, async () => new Response(null, { status: 429 }), AXIS_REFRESH_MS * 2);
  assert.equal(db.readSeasonHistory(1, "all").available, true);
  assert.equal(db.readSeasonHistory(1, "all").stale, true);
  assert.equal(db.readSeasonHistory(1, "all").matches.length, 1);
});

test("archive five-minute leases coordinate separate SQLite store handles", (t) => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  const one = createAxisLeagueStore(db), two = createAxisLeagueStore(db);
  one.publishArchive({ page: 1, pages: 1, total: 0, matches: [] });
  assert.equal(one.claimArchiveRefresh(AXIS_REFRESH_MS), true);
  assert.equal(two.claimArchiveRefresh(AXIS_REFRESH_MS + 1), false);
  assert.equal(two.claimArchiveRefresh(AXIS_REFRESH_MS * 2), true);
  assert.equal(one.claimRefresh(AXIS_REFRESH_MS), true);
});

test("parses exact Discord IDs and signed streaks, rejecting malformed upstream data", () => {
  const parsed = parseAxisPage(page()).players[0];
  assert.equal(parsed.id, "95520357670191104");
  assert.equal(parsed.streak, -2);
  assert.equal(parsed.winrate, 23 / 29);
  for (const corrupt of [
    { ...page(), server_id: "other" }, { ...page(), display: "parties" },
    page([{ ...row(), id: 95520357670191104 }]), page([{ ...row(), name: "" }]),
    page([{ ...row(), stats: { ...row().stats, mmr: "1425" } }]),
    page([{ ...row(), stats: { ...row().stats, winrate: 79.3 } }]),
  ]) assert.throws(() => parseAxisPage(corrupt), TypeError);
});

test("profile input accepts IDs and canonical profile links, preserving their game mode", () => {
  assert.deepEqual(parseAxisProfile(" 12345 "), { aid: 12345, mode: "arena" });
  assert.deepEqual(parseAxisProfile("https://tarkov.dev/players/regular/12345?x=1"), { aid: 12345, mode: "regular" });
  assert.deepEqual(parseAxisProfile("https://tarkovstats.ru/player/pvp-season/12345"), { aid: 12345, mode: "seasonal" });
  assert.deepEqual(parseAxisProfile("/player/arena/12345"), { aid: 12345, mode: "arena" });
  assert.equal(axisProfileHref({ aid: 12345, mode: "seasonal" }), "/player/pvp-season/12345");
  for (const input of ["0", "-1", "1.5", "99999999999999999", "javascript:alert(1)", "https://evil.test/player/arena/12345", "https://tarkov.dev.evil.test/players/arena/12345", "/player/arena/12345/extra", "https://user@tarkovstats.ru/player/arena/12345"]) {
    assert.equal(parseAxisProfile(input), null, input);
  }
});

test("stats sync preserves manual profile links across renames, absences and store reopen", (t) => {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  const first = createAxisLeagueStore(db);
  const players = parseAxisPage(page()).players;
  first.publish(players, 1000);
  first.setProfile(players[0].id, { aid: 12345, mode: "arena" });
  first.publish([], 2000);
  first.publish([{ ...players[0], name: "Renamed", mmr: 2000 }], 3000);
  const reopened = createAxisLeagueStore(db);
  assert.equal(reopened.read(3000).players[0].name, "Renamed");
  assert.deepEqual(reopened.read(3000).players[0].profile, { aid: 12345, mode: "arena" });
  reopened.setProfile(players[0].id, { aid: 12345, mode: "regular" });
  assert.equal(reopened.read(3000).players[0].profile.mode, "regular");
  reopened.setProfile(players[0].id, null);
  assert.equal(reopened.read(3000).players[0].profile, null);
});

test("duplicate profile links and unknown players cannot overwrite a valid assignment", (t) => {
  const db = store(t);
  const players = parseAxisPage(page([row(), row("432141502412750859", "Second")])).players;
  db.publish(players);
  db.setProfile(players[0].id, { aid: 12345, mode: "arena" });
  assert.throws(() => db.setProfile(players[1].id, { aid: 12345, mode: "arena" }), RangeError);
  assert.throws(() => db.setProfile("1", { aid: 999, mode: "arena" }), RangeError);
  assert.throws(() => db.setProfile(players[0].id, { aid: -1, mode: "arena" }), TypeError);
  assert.equal(db.read().players[0].profile.aid, 12345);
  db.setProfile(players[1].id, { aid: 12345, mode: "regular" });
  assert.equal(db.read().players[1].profile.mode, "regular");
});

test("one refresh claim per five-minute interval across store handles", (t) => {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  const a = createAxisLeagueStore(db), b = createAxisLeagueStore(db);
  assert.equal(a.claimRefresh(AXIS_REFRESH_MS), true);
  assert.equal(b.claimRefresh(AXIS_REFRESH_MS + 1), false);
  assert.equal(b.claimRefresh(AXIS_REFRESH_MS * 2 - 1), false);
  assert.equal(b.claimRefresh(AXIS_REFRESH_MS * 2), true);
});

test("pagination collects all participants and rejects missing, duplicated or changed pages", async () => {
  const a = row(), b = row("432141502412750859", "Second");
  const calls = [];
  const request = async (url) => {
    calls.push(url);
    assert.equal(url.searchParams.get("display"), "players");
    assert.equal(url.searchParams.get("month"), "alltime");
    return Response.json(page(url.searchParams.get("page") === "1" ? [a] : [b], 2, 2));
  };
  assert.equal((await fetchAxisPlayers(request)).length, 2);
  assert.equal(calls.length, 2);
  await assert.rejects(fetchAxisPlayers(async () => Response.json(page([a], 2, 1))), /Incomplete/);
  await assert.rejects(fetchAxisPlayers(async () => Response.json(page([a], 2, 2))), /Incomplete/);
  await assert.rejects(fetchAxisPlayers(async (url) => Response.json(page([a], url.searchParams.get("page") === "1" ? 2 : 3, 2))), /changed/);
  await assert.rejects(fetchAxisPlayers(async () => new Response("down", { status: 429 })), /HTTP 429/);
});

test("concurrent requests await the same refresh rather than returning an empty snapshot", async (t) => {
  const db = store(t);
  let finish;
  const response = new Promise((resolve) => { finish = resolve; });
  let calls = 0;
  const request = async () => { calls++; return response; };
  const first = refreshAxisLeague(db, request, AXIS_REFRESH_MS);
  const second = refreshAxisLeague(db, request, AXIS_REFRESH_MS);
  assert.equal(calls, 1);
  finish(Response.json(page()));
  await Promise.all([first, second]);
  assert.equal(db.read().available, true);
});

test("failed or malformed refresh keeps the last snapshot and links, then recovers", async (t) => {
  const db = store(t);
  const players = parseAxisPage(page()).players;
  db.publish(players, AXIS_REFRESH_MS);
  db.setProfile(players[0].id, { aid: 12345, mode: "arena" });
  const warn = console.warn;
  console.warn = () => {};
  t.after(() => { console.warn = warn; });
  let calls = 0;
  await refreshAxisLeague(db, async () => { calls++; throw new Error("offline"); }, AXIS_REFRESH_MS * 2);
  assert.equal(db.read(AXIS_REFRESH_MS * 2).stale, true);
  assert.equal(db.read().players[0].mmr, 1425);
  assert.equal(db.read().players[0].profile.aid, 12345);
  await refreshAxisLeague(db, async () => { calls++; return Response.json(page()); }, AXIS_REFRESH_MS * 2 + 1);
  assert.equal(calls, 1);
  await refreshAxisLeague(db, async () => Response.json(page([{ ...row(), stats: { ...row().stats, mmr: 1500 } }])), AXIS_REFRESH_MS * 3);
  assert.equal(db.read().stale, false);
  assert.equal(db.read().players[0].mmr, 1500);
  assert.equal(db.read().players[0].profile.aid, 12345);
});

test("sorting keeps the upstream place, uses stable ties and puts unavailable stats last", () => {
  const a = parseAxisPage(page()).players[0];
  const players = [a, { ...a, id: "2", position: 2, peakMmr: null, mmr: 1000 }, { ...a, id: "3", position: 3 }];
  assert.deepEqual(sortAxisPlayers(players, "mmr", "asc").map((p) => p.position), [2, 1, 3]);
  assert.deepEqual(sortAxisPlayers(players, "peakMmr", "desc").map((p) => p.position), [1, 3, 2]);
  assert.deepEqual(sortAxisPlayers(players, "peakMmr", "asc").map((p) => p.position), [1, 3, 2]);
  assert.deepEqual(players.map((p) => p.position), [1, 2, 3]);
});


test("preview cache skips repeated and unrelated reads, caps history, and invalidates across SQLite handles", async (t) => {
  const { join } = await import("node:path"), { tmpdir } = await import("node:os");
  const { randomUUID } = await import("node:crypto"), { existsSync, unlinkSync } = await import("node:fs");
  const path = join(tmpdir(), `axis-preview-${randomUUID()}.db`);
  const first = new DatabaseSync(path), second = new DatabaseSync(path);
  t.after(() => { second.close(); first.close(); for (const suffix of ["", "-wal", "-shm", "-journal"]) if (existsSync(path + suffix)) unlinkSync(path + suffix); });
  let aggregateQueries = 0;
  const traced = { exec: sql => first.exec(sql), prepare: sql => { if (sql.includes("WITH recorded AS")) aggregateQueries++; return first.prepare(sql); } };
  const db = createAxisLeagueStore(traced), writer = createAxisLeagueStore(second);
  db.publish(parseAxisPage(page([row("1")])).players);
  const matches = Array.from({ length: 8 }, (_, i) => seasonMatch(i + 1, AXIS_CURRENT_SEASON_START + i));
  db.publishArchive({ matches, page: 1, pages: 1, total: 8 });
  const zero = { kills: 0, deaths: 0, assists: 0 };
  for (const match of matches) db.setMatchStats(match.number, [{ discordId: "1", kda: zero, expected: null }]);
  assert.deepEqual(db.read().players[0].recentMatches.map(match => match.number), [3, 4, 5, 6, 7, 8]);
  assert.equal(db.read().averageKda, 0);
  for (let i = 0; i < 100; i++) db.read();
  assert.equal(aggregateQueries, 1);
  first.exec("CREATE TABLE unrelated(value INTEGER); INSERT INTO unrelated VALUES(1)");
  writer.failRefresh(); db.read();
  assert.equal(aggregateQueries, 1, "unrelated writes must not invalidate match statistics");
  writer.setMatchStats(8, [{ discordId: "1", kda: { kills: 7, deaths: 0, assists: 2 }, expected: zero }]);
  assert.equal(db.read().players[0].recentMatches.at(-1).kills, 7);
  assert.equal(aggregateQueries, 2);
  assert.equal(db.read().averageKda, 9 / 8);
  // Raw writes simulate an already-running worker that predates the application cache.
  second.prepare("UPDATE axis_match_kda SET kills=11 WHERE match_number=8 AND discord_id='1'").run();
  assert.equal(db.read().players[0].combatStats.kills, 11);
  assert.equal(aggregateQueries, 3);
  second.prepare("DELETE FROM axis_match_kda WHERE match_number=8 AND discord_id='1'").run();
  assert.deepEqual(db.read().players[0].recentMatches.map(match => match.number), [2, 3, 4, 5, 6, 7]);
  assert.equal(aggregateQueries, 4);
});


test("preview outcomes follow the recorded player's team rather than assuming the first team won", (t) => {
  const db = store(t);
  db.publish(parseAxisPage(page([row("1"), row("6")])).players);
  const match = seasonMatch(90, AXIS_CURRENT_SEASON_START + 90);
  const roster = match.teams[0].players;
  match.teams = [{ name: null, players: roster.slice(0, 5) }, { name: null, players: roster.slice(5) }];
  match.winner = 1;
  db.publishArchive({ matches: [match], page: 1, pages: 1, total: 1 });
  const kda = { kills: 12, deaths: 3, assists: 2 };
  db.setMatchStats(90, [{ discordId: "1", kda, expected: null }, { discordId: "6", kda, expected: null }]);
  assert.equal(db.read().players[0].recentMatches[0].won, false);
  assert.equal(db.read().players[1].recentMatches[0].won, true);
});


test("private match photos survive reopening and imports without entering public history or invalidating standings", async t => {
  const { mkdtemp, rm } = await import("node:fs/promises");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const dir = await mkdtemp(join(tmpdir(), "axis-photo-store-"));
  let db = new DatabaseSync(join(dir, "league.db"));
  t.after(async () => { db.close(); await rm(dir, { recursive: true, force: true }); });
  let store = createAxisLeagueStore(db);
  const match = { number: 7, time: Date.now(), queueId: AXIS_CHANNEL_ID, queue: "AXIS", maps: [], winner: 0, teams: [{ name: null, players: [] }] };
  const page = { page: 1, pages: 1, total: 1, matches: [match] };
  store.publishArchive(page);
  const revision = db.prepare("SELECT revision FROM axis_preview_state WHERE id=1").get().revision;
  const data = Buffer.from("stored image bytes");
  const photo = { revision: "a".repeat(64), width: 128, height: 72, data };
  store.setMatchPhoto(7, null, photo);
  assert.equal(db.prepare("SELECT revision FROM axis_preview_state WHERE id=1").get().revision, revision);
  db.close(); db = new DatabaseSync(join(dir, "league.db")); store = createAxisLeagueStore(db);
  store.publishArchive(page);
  assert.deepEqual(Buffer.from(store.readMatchPhoto(7).data), data);
  assert.deepEqual(store.readMatchPhotoMetadata(7), { revision: photo.revision, width: 128, height: 72 });
  assert.equal("photo" in store.readMatchHistory(7).matches[0], false);
  assert.equal("photo" in store.readSeasonHistory(1, "all").matches[0], false);
  assert.throws(() => store.setMatchPhoto(7, null, null), AxisKdaConflict);
  assert.deepEqual(Buffer.from(store.readMatchPhoto(7).data), data);
});


test("old editor tables gain Google names and atomic match attribution that survives reopening", t => {
  const db = new DatabaseSync(":memory:"); t.after(() => db.close());
  db.exec("CREATE TABLE axis_kda_editors (google_sub TEXT PRIMARY KEY); INSERT INTO axis_kda_editors VALUES('existing-editor')");
  const saved = createAxisLeagueStore(db);
  assert.deepEqual(saved.listKdaEditors().map(row => ({ ...row })), [{ subject: "existing-editor", name: null }]);
  const match = { number: 10, time: Date.now(), queueId: AXIS_CHANNEL_ID, maps: [], teams: [{ players: [{ id: "123", name: "Player", profile: null }] }, { players: [] }], winner: 0 };
  saved.publishArchive({ page: 1, pages: 1, total: 1, matches: [match] });
  assert.equal(saved.readMatchHistory(10).matches[0].edited, null);
  const actor = { sub: "existing-editor", name: "Google Name" };
  saved.setMatchStats(10, [], { expected: null, score: { a: 7, b: 3 } }, undefined, actor);
  const edit = saved.readMatchHistory(10).matches[0].edited;
  const reopened = createAxisLeagueStore(db);
  assert.deepEqual(reopened.listKdaEditors().map(row => ({ ...row })), [{ subject: actor.sub, name: actor.name }]);
  assert.deepEqual(reopened.readMatchHistory(10).matches[0].edited, edit);
  assert.deepEqual(reopened.readSeasonHistory(1, "current").matches[0].edited, edit);
  saved.publishHistory({ page: 1, pages: 1, total: 1, matches: [match] });
  assert.deepEqual(reopened.readHistory(1).matches[0].edited, edit);
  db.exec("CREATE TRIGGER fail_attribution BEFORE UPDATE ON axis_match_edits BEGIN SELECT RAISE(ABORT,'write failed'); END");
  assert.throws(() => reopened.setMatchStats(10, [{ discordId: "123", expected: null, kda: { kills: 9, deaths: 1, assists: 4 } }], { expected: { a: 7, b: 3 }, score: { a: 8, b: 4 } }, undefined, { sub: "other", name: "Other" }), /write failed/);
  const rolledBack = reopened.readMatchHistory(10).matches[0];
  assert.deepEqual(rolledBack.edited, edit); assert.deepEqual(rolledBack.rounds, { a: 7, b: 3 });
  assert.equal(rolledBack.teams[0].players[0].kda, null);
  assert.equal(db.prepare("SELECT 1 FROM axis_google_accounts WHERE google_sub='other'").get(), undefined);
});


test("unchanged Google names stay readable while another connection holds the writer lock", async t => {
  const { mkdtemp, rm } = await import("node:fs/promises");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const dir = await mkdtemp(join(tmpdir(), "axis-identity-lock-"));
  const path = join(dir, "league.db"), db = new DatabaseSync(path), writer = new DatabaseSync(path);
  t.after(async () => { writer.close(); db.close(); await rm(dir, { recursive: true, force: true }); });
  const store = createAxisLeagueStore(db);
  store.rememberGoogleAccount("known", "Google name");
  store.rememberGoogleAccount("unnamed", null);
  writer.exec("BEGIN IMMEDIATE");
  try {
    assert.doesNotThrow(() => store.rememberGoogleAccount("known", "  Google name  "));
    assert.doesNotThrow(() => store.rememberGoogleAccount("unnamed", null));
    assert.throws(() => store.rememberGoogleAccount("known", "Changed"), /locked/, "a real name change still requires a write");
  } finally { writer.exec("ROLLBACK"); }
  store.setKdaEditor("known", true);
  store.rememberGoogleAccount("known", "Changed");
  assert.equal(store.listKdaEditors()[0].name, "Changed");
});

test("match attribution renders Google names safely in both languages and hides unknown historical authors", async () => {
  const require = createRequire(import.meta.url);
  const ts = require("typescript"), { renderToStaticMarkup } = require("react-dom/server");
  const component = ts.transpileModule(await readFile(new URL("../components/AxisMatchAttribution.tsx", import.meta.url), "utf8"), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true },
  }).outputText;
  const { dict } = await import("../lib/i18n/dictionary.ts");
  for (const lang of ["ru", "en"]) {
    const attributionModule = { exports: {} };
    const t = (key, vars = {}) => dict[lang][key].replace(/\{(\w+)\}/g, (_, name) => vars[name] ?? `{${name}}`);
    new Function("require", "module", "exports", component)((name) => name === "@/lib/i18n/context" ? { useI18n: () => ({ lang, t }) } : require(name), attributionModule, attributionModule.exports);
    const Attribution = attributionModule.exports.default;
    assert.equal(renderToStaticMarkup(Attribution({ edited: null, canView: true })), "");
    for (const canView of [undefined, false]) {
      assert.equal(renderToStaticMarkup(Attribution({ edited: { name: "Namsr", at: 1000 }, canView })), "",
        "anonymous users and non-moderators never see editor attribution");
    }
    const html = renderToStaticMarkup(Attribution({ edited: { name: "<b>Google Name</b>", at: 1000 }, canView: true }));
    assert.match(html, /&lt;b&gt;Google Name&lt;\/b&gt;/); assert.match(html, /dateTime="1970-01-01T00:00:01.000Z"/i);
    assert.match(html, lang === "ru" ? /Матч отредактирован:/ : /Match edited by/);
    assert.match(renderToStaticMarkup(Attribution({ edited: { name: null, at: 1000 }, canView: true })), lang === "ru" ? /редактор/ : /editor/);
  }
});


test("editing loads all ten Arena nicknames in one local roster request and ignores aborted results", async t => {
  const require = createRequire(import.meta.url), React = require("react"), ts = require("typescript");
  const { renderToStaticMarkup } = require("react-dom/server");
  const { dict } = await import("../lib/i18n/dictionary.ts");
  const code = ts.transpileModule(await readFile("components/AxisPlayerIdentity.tsx", "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true },
  }).outputText;
  let nicknameState, effects = [];
  const identityModule = { exports: {} };
  new Function("require", "module", "exports", code)(name => {
    if (name === "react") return { ...React,
      useState: () => [nicknameState, next => { nicknameState = next; }],
      useEffect: (effect, deps) => { effects.push({ effect, deps }); },
    };
    if (name === "next/image") return () => null;
    if (name === "@/components/LeaderboardPreview") return {
      LeaderboardPreviewProvider: ({ children }) => children,
      LeaderboardPreviewLink: ({ children }) => React.createElement("span", null, children),
    };
    if (name === "@/lib/i18n/context") return { useI18n: () => ({ lang: "ru", t: (key, vars = {}) =>
      dict.ru[key].replace(/\{(\w+)\}/g, (_, name) => vars[name] ?? `{${name}}`) }) };
    if (name === "@/lib/axis-league") return { axisKdaRatio, axisMatchHref };
    if (name === "@/lib/axis-player-profile") return { axisPlayerHref };
    return require(name);
  }, identityModule, identityModule.exports);
  const body = { matchNumber: 5772, participants: Array.from({ length: 10 }, (_, i) => ({
    discordId: String(i), teamIndex: i < 5 ? 0 : 1, historyName: "Player " + i,
    arenaNickname: i === 7 ? "BushMasterTTV" : i === 9 ? null : "Arena" + i,
  })) };
  const render = (active = true, matchNumber = 5772, revision = "initial") => {
    effects = [];
    const html = renderToStaticMarkup(React.createElement(identityModule.exports.AxisArenaNicknames, { matchNumber, active, revision },
      body.participants.map((p, i) => React.createElement(identityModule.exports.default, {
        key: p.discordId, player: { id: p.discordId, name: p.historyName, profile: { aid: i + 1, mode: "arena" } },
        mmr: null, showArenaNickname: active,
      }))));
    return { html, effect: effects[0].effect, deps: effects[0].deps };
  };
  const savedGlobals = { fetch: globalThis.fetch, window: globalThis.window, document: globalThis.document };
  t.after(() => Object.assign(globalThis, savedGlobals));
  const events = new Map();
  const eventTarget = { addEventListener(name, listener) { events.set(name, listener); }, removeEventListener(name) { events.delete(name); } };
  globalThis.window = eventTarget;
  globalThis.document = { ...eventTarget, visibilityState: "visible" };
  const requests = [];
  let respond;
  globalThis.fetch = (url, options) => {
    requests.push({ url, options });
    return new Promise(resolve => { respond = resolve; });
  };
  render(false).effect();
  assert.equal(requests.length, 0, "viewing public statistics does not request protected roster data");
  const first = render();
  assert.equal((first.html.match(/Загрузка/g) ?? []).length, 10);
  const cleanup = first.effect();
  assert.equal(requests.length, 1, "ten nickname labels share one request");
  assert.equal(requests[0].url, "/api/admin/axis-league/ocr-context?match=5772");
  assert.equal(requests[0].options.cache, "no-store");
  respond({ ok: true, json: async () => body });
  await new Promise(resolve => setImmediate(resolve));
  const ready = render().html;
  assert.match(ready, /BushMasterTTV/);
  assert.equal((ready.match(/Ник Arena недоступен/g) ?? []).length, 1, "only the missing stored nickname is unavailable");
  assert.notDeepEqual(first.deps, render(true, 5772, "new-link").deps, "new profile links invalidate the nickname read");
  events.get("focus")();
  events.get("visibilitychange")();
  assert.equal(requests.length, 2, "focus and visibility share one in-flight refresh");
  const renamed = structuredClone(body);
  renamed.participants[7].arenaNickname = "NewBushMaster";
  respond({ ok: true, json: async () => renamed });
  await new Promise(resolve => setImmediate(resolve));
  const refreshed = render().html;
  assert.match(refreshed, /NewBushMaster/);
  assert.doesNotMatch(refreshed, /BushMasterTTV/);
  globalThis.document.visibilityState = "hidden";
  events.get("focus")(); events.get("visibilitychange")();
  assert.equal(requests.length, 2, "hidden matches do not poll nicknames");
  globalThis.document.visibilityState = "visible";
  events.get("visibilitychange")();
  assert.equal(requests.length, 3);
  respond({ ok: true, json: async () => body });
  await new Promise(resolve => setImmediate(resolve));
  cleanup();
  const lateCleanup = render(true, 5773).effect();
  lateCleanup();
  assert.equal(requests.at(-1).options.signal.aborted, true);
  respond({ ok: true, json: async () => ({ ...body, matchNumber: 5773 }) });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(nicknameState, undefined, "a cancelled request cannot populate another editor session");

  for (const invalid of [
    { ok: false, json: async () => body },
    { ok: true, json: async () => ({ ...body, matchNumber: 5773 }) },
    { ok: true, json: async () => ({ ...body, participants: body.participants.slice(1) }) },
    { ok: true, json: async () => ({ ...body, participants: body.participants.map((p, i) => i === 9 ? body.participants[0] : p) }) },
  ]) {
    const stop = render().effect();
    respond(invalid);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(nicknameState, null, "failed or mismatched roster data is rejected");
    assert.equal((render().html.match(/Ник Arena недоступен/g) ?? []).length, 10);
    stop();
  }
  const retryCleanup = render().effect();
  respond({ ok: true, json: async () => body });
  await new Promise(resolve => setImmediate(resolve));
  assert.match(render().html, /BushMasterTTV/, "opening editing again recovers after a failed request");
  retryCleanup();
});


test("AXIS League section is hidden from the public site", async () => {
  const require = createRequire(import.meta.url);
  const ts = require("typescript");
  const source = await readFile("app/axis-league/[[...view]]/page.tsx", "utf8");
  const compiled = ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, esModuleInterop: true } }).outputText;
  const routeModule = { exports: {} };
  const navigation = {
    notFound() { throw new Error("not-found"); },
  };
  new Function("require", "module", "exports", compiled)((name) =>
    name === "next/navigation" ? navigation : require(name), routeModule, routeModule.exports);
  const route = (view, query = {}) => routeModule.exports.default({ params: Promise.resolve({ view }), searchParams: Promise.resolve(query) });
  for (const view of [["leaderboard"], ["statistics"], ["history"], ["profiles"], ["unknown"], ["history", "extra"], ["toString"], undefined]) {
    await assert.rejects(route(view), { message: "not-found" });
  }
  for (const file of ["components/SiteHeader.tsx", "components/LeaderboardPage.tsx", "components/ProfilePage.tsx"]) {
    assert.doesNotMatch(await readFile(file, "utf8"), /href=["']\/axis-league/, `${file} must not link to the hidden section`);
  }
  assert.doesNotMatch(await readFile("components/ArenaPlayer.tsx", "utf8"), /axis\.profile\.tab/, "the AXIS profile tab must stay hidden");
  assert.equal(axisMatchHref(123), "/axis-league/history?match=123#axis-match-123");
});

test("Rust AXIS standings CLI publishes exactly the Node player DTO and protects the prior snapshot", async () => {
  const { execFile } = await import("node:child_process");
  const { promisify } = await import("node:util");
  const { createServer } = await import("node:http");
  const { mkdtempSync, rmSync, existsSync } = await import("node:fs");
  const { join } = await import("node:path");
  const { tmpdir } = await import("node:os");
  const { rustBackendBinary } = await import("./fixtures/rust-seasonal-http.mjs");
  const directory = mkdtempSync(join(tmpdir(), "rust-axis-standings-"));
  const path = join(directory, "admin-analytics.db");
  const absent = join(directory, "missing.db");
  const db = new DatabaseSync(path);
  createAxisLeagueStore(db);
  const rows = Array.from({ length:501 }, (_, i) => row(String(10000+i), "Fixture " + i));
  rows[0].avatar_url = "https://cdn.discordapp.com/avatars/10000/a_fixture.webp?size=512#suffix";
  rows[1].avatar_url = "https://untrusted.example/avatars/10001/fixture.png";
  rows[5].stats.peak_mmr = null;
  rows[5].stats.peak_streak = null;
  let changed = false;
  let cut = false;
  let loseLease = false;
  const calls = [];
  const server = createServer((request, response) => {
    const url = new URL(request.url, "http://127.0.0.1");
    calls.push(Object.fromEntries(url.searchParams));
    if (cut) {
      cut = false;
      request.socket.destroy();
      return;
    }
    const n = Number(url.searchParams.get("page"));
    if (loseLease && n === 2) {
      db.prepare("UPDATE axis_league_snapshot SET attempted_at=? WHERE id=1").run(Date.now()+60_000);
    }
    const body = page(rows.slice((n-1)*500, n*500), changed && n===2 ? rows.length+1 : rows.length, 2);
    response.setHeader("content-type","application/json");
    response.end(JSON.stringify(body));
  });
  await new Promise((resolve) => server.listen(0,"127.0.0.1",resolve));
  const upstream = "http://127.0.0.1:" + server.address().port + "/snapshot";
  const reference = () => fetchAxisPlayers((url, init) => fetch(upstream + new URL(url).search, init));
  const run = async (target, ...args) => {
    const { stdout } = await promisify(execFile)(rustBackendBinary(), ["sync-axis-standings","--url",upstream,...args],
      { env:{...process.env,ADMIN_ANALYTICS_SQLITE_PATH:target} });
    return JSON.parse(stdout);
  };
  const state = () => db.prepare("SELECT payload,updated_at,attempted_at,last_error FROM axis_league_snapshot WHERE id=1").get();
  const expired = () => db.exec("UPDATE axis_league_snapshot SET attempted_at=0 WHERE id=1");
  try {
    const expected = await reference();
    assert.equal(expected.length,501);
    assert.deepEqual(await run(absent,"--dry-run"), { players:501,dryRun:true,retries:0 });
    assert.equal(existsSync(absent),false);
    await assert.rejects(run(absent));
    assert.equal(existsSync(absent),false);
    const length = calls.length;
    const results = await Promise.all([run(path),run(path)]);
    assert.deepEqual(results.map((result) => Boolean(result.unchanged)).sort(), [false,true]);
    assert.equal(calls.length-length,2);
    assert.deepEqual(JSON.parse(state().payload),expected);
    assert.equal(state().last_error,0);
    assert.ok(calls.every(({ display,month,page_size }) => display==="players" && month==="alltime" && page_size==="500"));

    const saved = state();
    expired();
    changed = true;
    await assert.rejects(run(path), /standings changed during pagination/);
    assert.equal(state().payload,saved.payload);
    assert.equal(state().updated_at,saved.updated_at);
    assert.equal(state().last_error,1);

    changed = false;
    expired();
    cut = true;
    assert.deepEqual(await run(path), { players:501,dryRun:false,retries:1 });
    assert.equal(state().last_error,0);
    const recovered = state();
    expired();
    loseLease = true;
    await assert.rejects(run(path), /lost its publication lease/);
    assert.equal(state().payload,recovered.payload);
    assert.equal(state().updated_at,recovered.updated_at);
  } finally {
    db.close();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    rmSync(directory,{recursive:true,force:true});
  }
});

test("Rust AXIS standings GET matches saved previews, refreshes natively and does not wait on a stale refresh", async () => {
  const { createServer } = await import("node:http");
  const { mkdtempSync, rmSync } = await import("node:fs");
  const { join } = await import("node:path");
  const { tmpdir } = await import("node:os");
  const { startRustBackend, waitForCondition } = await import("./fixtures/rust-seasonal-http.mjs");
  const directory = mkdtempSync(join(tmpdir(),"rust-axis-http-"));
  const path = join(directory,"axis.db");
  const coldPath = join(directory,"axis-cold.db");
  const db = new DatabaseSync(path);
  const old = createAxisLeagueStore(db);
  const observedName = () => {
    try { return old.read().players[0]?.name; }
    catch (error) {
      // The independent, zero-timeout Node observer can read during the
      // Rust commit. Leave only transient SQLite lock states to the existing
      // bounded poll; any other storage error still fails the test.
      if (error.code === "ERR_SQLITE_ERROR" && Number.isInteger(error.errcode) && [5, 6].includes(error.errcode & 255)) {
        return undefined;
      }
      throw error;
    }
  };
  const coldDb = new DatabaseSync(coldPath);
  createAxisLeagueStore(coldDb);
  const now = Date.now();
  const first = row("1","Before");
  const second = row("2","Other");
  const saved = parseAxisPage(page([first,second])).players;
  old.publish(saved,now-11*60_000);
  old.setProfile("1",{aid:42,mode:"arena"});
  const games = Array.from({length:8},(_,i) => ({
    number:i+1,time:AXIS_CURRENT_SEASON_START+100*(i+1),queueId:AXIS_CHANNEL_ID,queue:"AXIS",maps:[],
    winner:i===7 ? -2 : i%2,teams:[{name:null,players:[{id:"1",name:"Before",profile:null}]},
      {name:null,players:[{id:"2",name:"Other",profile:null}]}],
  }));
  old.publishArchive({ page:1,pages:1,total:8,matches:games },now-30_000);
  for(const match of games){
    old.setMatchStats(match.number,[{discordId:"1",kda:{kills:3,deaths:1,assists:1},expected:null}]);
  }
  let waiting;
  let hold=true;
  const server=createServer((_req,res)=>{
    const send=()=>{
      res.setHeader("content-type","application/json");
      res.end(JSON.stringify(page([row("1","After"),second])));
    };
    if(hold) waiting=send;
    else send();
  });
  await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve));
  const fixture="http://127.0.0.1:"+server.address().port+"/standings";
  const env=(p)=>({ADMIN_ANALYTICS_SQLITE_PATH:p,RUST_AXIS_STANDINGS_TEST_URL:fixture});
  let runtime, cold;
  try {
    // Demonstrate the observer's real SQLite busy path without changing
    // service behavior or the journal mode on this synthetic database.
    const locker = new DatabaseSync(path);
    try {
      locker.exec("BEGIN EXCLUSIVE");
      assert.equal(observedName(), undefined);
      locker.exec("ROLLBACK");
      assert.equal(observedName(), "Before");
    } finally { locker.close(); }
    runtime=await startRustBackend(env(path));
    const endpoint=runtime.base+"/api/axis-league";
    const oldBody=old.read(now);
    const response=await fetch(endpoint);
    assert.equal(response.status,200);
    assert.equal(response.headers.get("cache-control"),"no-store");
    const content=await response.json();
    assert.deepEqual(content,oldBody);
    assert.equal(content.stale,true);
    assert.equal(content.currentSeason.games,8);
    assert.equal(content.players[0].profile.aid,42);
    assert.equal(content.players[0].recentMatches.length,6);
    assert.equal(content.players[0].recentMatches.at(-1).won,null);
    assert.equal(content.averageKda,4);
    await waitForCondition(()=>Boolean(waiting),"native refresh requested");
    assert.equal(old.read().players[0].name,"Before","stale response must finish before the upstream sends any bytes");
    hold=false;
    waiting();
    await waitForCondition(()=>observedName()==="After","native refresh published");
    const fresh=await (await fetch(endpoint)).json();
    assert.deepEqual(fresh,old.read());
    assert.equal(fresh.stale,false);
    const parallel=await Promise.all(Array.from({length:8},()=>fetch(endpoint)));
    assert.ok(parallel.every(({status})=>status===200));
    assert.ok((await Promise.all(parallel.map(res=>res.json()))).every(body=>body.players[0].name==="After"));

    // Updating recorded K/D/A through the existing writer increments the
    // preview revision. A cached Rust preview must see the edit immediately.
    old.setMatchStats(8,[{discordId:"1",kda:{kills:11,deaths:0,assists:1},expected:{kills:3,deaths:1,assists:1}}]);
    assert.deepEqual(await (await fetch(endpoint)).json(),old.read());
    assert.equal((await (await fetch(endpoint)).json()).players[0].recentMatches.at(-1).kills,11);
    const trailing=await fetch(endpoint+"/?x=1",{redirect:"manual"});
    assert.equal(trailing.status,308);
    assert.equal(trailing.headers.get("location"),"/api/axis-league?x=1");

    cold=await startRustBackend(env(coldPath));
    const firstEver=await fetch(cold.base+"/api/axis-league");
    assert.equal(firstEver.status,200);
    const published=await firstEver.json();
    assert.equal(published.available,true);
    assert.equal(published.players[0].name,"After");
    assert.deepEqual(published,createAxisLeagueStore(coldDb).read());
  } finally {
    await cold?.stop();
    await runtime?.stop();
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
    coldDb.close();
    db.close();
    rmSync(directory,{recursive:true,force:true});
  }
});
