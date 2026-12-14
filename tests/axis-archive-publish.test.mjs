import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID, AXIS_SERVER_ID } from "../lib/axis-league.ts";
import { parseAxisHistory } from "../lib/axis-history.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const lease = Date.UTC(2026, 11, 12, 10, 0, 0);
const item = (number, time = "2026-12-12T10:00:00Z", extra = {}) => ({
  guild_id: AXIS_SERVER_ID, game_num: number, queue_channel: AXIS_CHANNEL_ID,
  time, game: "Blast Gang", winner: number % 2, team_names: ["One", "Two"],
  teams: [[{ id: "1", name: "First", mmr: 1200 + number, mmr_change: 12 }],
    [{ id: "2", name: "Second", mmr: 1100, mmr_change: -12 }]],
  matchdata: [["Map", ["Bowl"]]],
  ...extra,
});
const input = (page, data, total = 5, size = 2) => ({ page, size, payload: { data, pagination: {
  total_items: total, total_pages: Math.max(1, Math.ceil(total / size)), current_page: page, per_page: size,
} } });
function fixture(t, two = true) {
  const dir = mkdtempSync(join(tmpdir(), "axis-publish-"));
  const file = join(dir, "native.db");
  const other = join(dir, "legacy.db");
  let nativeDb;
  let legacyDb;
  t.after(() => {
    try { nativeDb?.close(); }
    finally { try { legacyDb?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  nativeDb = new DatabaseSync(file);
  legacyDb = two ? new DatabaseSync(other) : null;
  const native = createAxisLeagueStore(nativeDb);
  const legacy = legacyDb && createAxisLeagueStore(legacyDb);
  assert.equal(native.claimArchiveRefresh(lease), true);
  if (legacy) assert.equal(legacy.claimArchiveRefresh(lease), true);
  return { dir, file, nativeDb, legacyDb, native, legacy };
}
function call(path, pages, claim = lease, now = lease + 20) {
  return spawnSync(rustBackendBinary(), ["publish-axis-archive", path, String(claim), String(now)],
    { input: JSON.stringify(pages), env: { ...process.env, PATH: "" }, encoding: "utf8", timeout: 10000 });
}
function success(path, pages, claim = lease, now = lease + 20) {
  const proc = call(path, pages, claim, now);
  assert.equal(proc.status, 0, proc.error?.message ?? proc.stderr);
  return JSON.parse(proc.stdout);
}
const load = (db, sql) => db.prepare(sql).all().map(row => ({ ...row }));
function snapshot(db) {
  return {
    state: load(db, "SELECT complete,next_page,attempted_at,updated_at,last_error FROM axis_archive_state"),
    seasons: JSON.parse(db.prepare("SELECT payload FROM axis_archive_seasons").get().payload),
    matches: load(db, "SELECT payload FROM axis_archive_matches ORDER BY number").map(({ payload }) => JSON.parse(payload)),
    parts: load(db, "SELECT * FROM axis_match_participants ORDER BY match_number,discord_id"),
    model: load(db, "SELECT version,revision FROM axis_prediction_state"),
    rev: load(db, "SELECT revision FROM axis_preview_state"),
    forecasts: load(db, "SELECT number,a,b FROM axis_match_predictions ORDER BY number")
      .map(({ number, a, b }) => ({ number, a: Number(a.toFixed(13)), b: Number(b.toFixed(13)) })),
  };
}
function publishOracle(legacy, pages, now) {
  legacy.publishArchiveBatch(pages.map(({ payload, page, size }) => parseAxisHistory(payload, page, size)), now);
}

test("native archive writer preserves the existing cursor, seasons, memberships and model across pages", (t) => {
  const f = fixture(t);
  const head = input(1, [item(13), item(12, "2026-11-12T10:00:00Z")]);
  const middle = input(2, [item(11, "2026-10-20T10:00:00Z", { winner: -2 }), item(10, "2026-10-10T10:00:00Z")]);
  const wait = success(f.file, [head, middle]);
  publishOracle(f.legacy, [head, middle], lease + 20);
  assert.deepEqual(wait, { changed: 4, matches: 4, complete: false, nextPage: 3, rebuiltPredictions: true });
  assert.deepEqual(snapshot(f.nativeDb), snapshot(f.legacyDb));

  for (const db of [f.nativeDb, f.legacyDb]) {
    db.prepare("INSERT INTO axis_match_kda (match_number,discord_id,kills,deaths,assists) VALUES(?,?,?,?,?)")
      .run(10, "1", 12, 5, 2);
    db.prepare("INSERT INTO axis_match_rounds (match_number,team_a,team_b) VALUES(?,?,?)").run(10, 3, 1);
  }
  const end = input(3, [item(9, null, { winner: null })]);
  const finished = success(f.file, [end], lease, lease + 50);
  publishOracle(f.legacy, [end], lease + 50);
  assert.deepEqual(finished, { changed: 1, matches: 5, complete: true, nextPage: 2, rebuiltPredictions: true });
  assert.deepEqual(snapshot(f.nativeDb), snapshot(f.legacyDb));
  assert.equal(f.nativeDb.prepare("SELECT kills FROM axis_match_kda WHERE match_number=10").get().kills, 12);
  assert.equal(f.nativeDb.prepare("SELECT team_a FROM axis_match_rounds WHERE match_number=10").get().team_a, 3);

  const forecast = load(f.nativeDb, "SELECT * FROM axis_match_predictions ORDER BY number");
  const prev = snapshot(f.nativeDb).rev;
  const cosmetic = input(1, [item(13, "2026-12-12T10:00:00Z", { team_names: ["Renamed", "Two"] }),
    item(12, "2026-11-12T10:00:00Z")]);
  const edited = success(f.file, [cosmetic], lease, lease + 80);
  publishOracle(f.legacy, [cosmetic], lease + 80);
  assert.equal(edited.changed, 1);
  assert.equal(edited.rebuiltPredictions, false);
  assert.deepEqual(load(f.nativeDb, "SELECT * FROM axis_match_predictions ORDER BY number"), forecast);
  assert.notDeepEqual(snapshot(f.nativeDb).rev, prev);
  assert.deepEqual(snapshot(f.nativeDb), snapshot(f.legacyDb));
  const again = success(f.file, [cosmetic], lease, lease + 81);
  assert.equal(again.changed, 0);
  assert.equal(again.rebuiltPredictions, false);
});

test("native publication never walks past the lease or leaves partially replaced archive state", (t) => {
  const f = fixture(t, false);
  const first = input(1, [item(13), item(12)], 2);
  success(f.file, [first]);
  const before = snapshot(f.nativeDb);
  const next = input(1, [item(14), item(13)]);
  for (const failure of [
    call(f.file, [next], lease - 1), call(f.file, [next], lease, lease + 1),
    call(f.file, [next, input(2, [item(11)], 5)], lease, lease + 99),
  ]) {
    assert.notEqual(failure.status, 0);
    assert.deepEqual(snapshot(f.nativeDb), before);
  }
  f.nativeDb.exec("CREATE TRIGGER refuse_model_promotion BEFORE UPDATE ON axis_prediction_state BEGIN SELECT RAISE(ABORT,'fixture model failure'); END");
  const fail = call(f.file, [next], lease, lease + 99);
  assert.notEqual(fail.status, 0);
  assert.match(fail.stderr, /fixture model failure/);
  assert.deepEqual(snapshot(f.nativeDb), before);
  const absent = join(f.dir, "no-db.db");
  assert.notEqual(call(absent, [next]).status, 0);
  assert.equal(existsSync(absent), false);
});
