import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const now = Date.parse("2026-12-13T04:30:00Z");
const actor = { sub: "fixture-local-moderator", name: " Fixture Editor " };
const photo = "a".repeat(64);
const kda = { kills: 12, deaths: 7, assists: 2 };
const rounds = { score: { a: 3, b: 2 }, expected: null };
const player = id => ({ id, name: "Name " + id, mmr: 1000 + Number(id), change: 5, avatarUrl: null, profile: null });
function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-stats-")), path = join(dir, "axis.db");
  let db, oracle;
  t.after(() => {
    try { db?.close(); }
    finally { try { oracle?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  const catalogs = () => (db ??= new DatabaseSync(path));
  const reference = () => (oracle ??= new DatabaseSync(":memory:"));
  const invoke = (edit, mode = "--apply", who = actor) => {
    const cmd = spawnSync(rustBackendBinary(), ["edit-axis-stats", path, mode, String(now)], {
      input: JSON.stringify({ actor: who, edit }), encoding: "utf8", env: { ...process.env, PATH: "", ADMIN_GOOGLE_SUB: "" },
      timeout: 6000,
    });
    assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
    return JSON.parse(cmd.stdout);
  };
  return { path, catalogs, reference, invoke };
}
function prepare(db) {
  const store = createAxisLeagueStore(db);
  const matches = Array.from({ length: 31 }, (_, i) => ({
    number: i + 1, queueId: AXIS_CHANNEL_ID, queue: "AXIS", maps: ["Bowl"],
    time: AXIS_CURRENT_SEASON_START + (i + 1) * 1000, winner: i % 2, teams: [
      { name: null, players: [player("101"), player("103")] },
      { name: null, players: [player("102"), player("104")] },
    ],
  }));
  store.publishArchive({ total: matches.length, pages: 1, page: 1, matches }, now);
  store.setAxisRole(actor.sub, "moderator");
  db.prepare("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(1,?,1,1,?)")
    .run(photo, Buffer.from("fixture"));
  return store;
}
function compareForecast(actual, legacy) {
  const sql = "SELECT number,a,b FROM axis_match_predictions ORDER BY number";
  const normalize = rows => rows.map(({ number, a, b }) => [number, a.toFixed(12), b.toFixed(12)]);
  assert.deepEqual(normalize(actual.prepare(sql).all()), normalize(legacy.prepare(sql).all()));
  for (const db of [actual, legacy]) {
    const state = db.prepare("SELECT version,revision FROM axis_prediction_state").get();
    assert.equal(state.revision, db.prepare("SELECT revision FROM axis_preview_state").get().revision);
    assert.ok(state.version > 0);
  }
}
test("native manual AXIS edits match TypeScript and republish the same forecasts atomically", t => {
  const f = fixture(t), db = f.catalogs(), oracle = f.reference();
  const nativeStore = prepare(db), old = prepare(oracle);
  const playerEdit = { discordId: "101", kda, expected: null };
  const edit = { matchNumber: 1, players: [playerEdit], rounds, photo: { expected: photo, data: null } };
  const dry = f.invoke(edit, "--dry-run");
  assert.equal(dry.ok, true);
  assert.equal(nativeStore.readMatchKda(1).size, 0);
  assert.equal(nativeStore.readMatchPhotoMetadata(1).revision, photo);
  const response = f.invoke(edit);
  const legacy = old.setMatchStats(1, [playerEdit], rounds, { expected: photo, photo: null }, actor);
  assert.deepEqual(response, { ok: true, matchNumber: 1, ...legacy, edited: { name: legacy.edited.name, at: now } });
  assert.deepEqual(nativeStore.readMatchKda(1), old.readMatchKda(1));
  assert.equal(nativeStore.readMatchPhotoMetadata(1), null);
  compareForecast(db, oracle);
  const same = f.invoke({ matchNumber: 1, players: [{ ...playerEdit, expected: kda }] });
  assert.equal(same.ok, true);
  assert.equal("edited" in same, false);
  assert.deepEqual(f.invoke({ matchNumber: 1, players: [playerEdit] }), { error: "stats_conflict" });
  assert.deepEqual(f.invoke({ matchNumber: 1, players: [], photo: { expected: photo, data: null } }), { error: "stats_conflict" });
});
test("native manual edit fails closed, validates roster and preserves stored rows/forecasts on publication failure", t => {
  const f = fixture(t), edit = { matchNumber: 1, players: [{ discordId: "101", kda, expected: null }] };
  assert.deepEqual(f.invoke(edit), { error: "stats_unavailable" });
  assert.equal(existsSync(f.path), false);
  const db = f.catalogs(), old = prepare(db);
  assert.deepEqual(f.invoke(edit, "--apply", { sub: "fixture-nonmod", name: null }), { error: "Forbidden" });
  for (const bad of [{ ...edit, matchNumber: 404 }, { ...edit, players: [{ ...edit.players[0], discordId: "901" }] },
    { ...edit, players: [{ ...edit.players[0], kda: { ...kda, kills: 10000 } }] },
    { ...edit, players: [...edit.players, ...edit.players] }, { ...edit, photo: { data: "image", expected: photo } }]) {
    assert.deepEqual(f.invoke(bad), { error: "invalid_match_stats" });
  }
  const state = db.prepare("SELECT * FROM axis_prediction_state").get();
  db.exec("CREATE TRIGGER stop_axis_stats BEFORE UPDATE ON axis_prediction_state BEGIN SELECT RAISE(ABORT,'scratch failure'); END");
  assert.deepEqual(f.invoke(edit), { error: "stats_unavailable" });
  assert.equal(old.readMatchKda(1).size, 0);
  assert.deepEqual(db.prepare("SELECT * FROM axis_prediction_state").get(), state);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_match_edits").get().n, 0);
  db.exec("DROP TRIGGER stop_axis_stats");
  assert.equal(f.invoke(edit).ok, true);
  old.setAxisRole(actor.sub, "player");
  assert.deepEqual(f.invoke({ ...edit, players: [{ ...edit.players[0], expected: kda, kda: null }] }), { error: "Forbidden" });
});
