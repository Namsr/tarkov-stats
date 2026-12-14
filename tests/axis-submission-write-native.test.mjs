import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import sharp from "sharp";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const actor = { sub: "local-submitter", name: "Fixture uploader" };
const now = Date.parse("2026-12-13T04:30:00Z");
const member = i => ({ id: String(100 + i), name: "Player_" + i, profile: null, mmr: 1000, change: 5, avatarUrl: null });
const teams = [{ name: null, players: Array.from({ length: 5 }, (_, i) => member(i)) },
  { name: null, players: Array.from({ length: 5 }, (_, i) => member(i + 5)) }];
const entry = { number: 1, queueId: AXIS_CHANNEL_ID, queue: "AXIS", maps: ["Bowl"],
  time: AXIS_CURRENT_SEASON_START + 1000, winner: 0, teams };
const participants = teams.flatMap((team, teamIndex) => team.players.map(p => ({
  discordId: p.id, historyName: p.name, arenaNickname: null, teamIndex,
})));
const rows = participants.map(({ historyName }, n) => ({
  id: "row-" + n, side: n < 5 ? "left" : "right", nickname: n === 9 ? "unknown" : historyName,
  kills: n + 4, deaths: n + 6, assists: n + 3,
}));
const photos = async (label) => {
  const size = { width: 10, height: 7 };
  const data = await sharp({ create: { ...size, channels: 3, background: label } }).png().toBuffer();
  const revision = createHash("sha256").update(data).digest("hex");
  return { ...size, revision, data };
};
function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-submission-write-")), path = join(dir, "axis.db");
  let db;
  let shadow;
  t.after(() => {
    try { db?.close(); }
    finally { try { shadow?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  db = new DatabaseSync(path);
  shadow = new DatabaseSync(":memory:");
  const initialize = storage => {
    const ts = createAxisLeagueStore(storage);
    ts.publishArchive({ total: 3, page: 1, pages: 1, matches: [entry,
      { ...entry, number: 2, time: entry.time + 1000 }, { ...entry, number: 3, time: entry.time + 2000, winner: 1 }] }, now);
    ts.setAxisRole(actor.sub, "player");
    return ts;
  };
  const native = initialize(db), old = initialize(shadow);
  const run = (photo, { who = actor, people = participants, mode = "--apply",
    result = { rows, score: { left: 3, right: 2 } } } = {}) => {
    const packet = { matchNumber: 1, participants: people, result, actor: who,
      photo: { ...photo, data: photo.data.toString("base64") } };
    const cmd = spawnSync(rustBackendBinary(), ["store-axis-upload", path, mode, String(now)], {
      input: JSON.stringify(packet), encoding: "utf8", env: { ...process.env, PATH: "", ADMIN_GOOGLE_SUB: "" },
      timeout: 6000,
    });
    assert.equal(cmd.status, 0, cmd.error?.message ?? cmd.stderr);
    return JSON.parse(cmd.stdout);
  };
  return { db, shadow, native, old, run };
}
function submitted(store, image) {
  const kda = rows.slice(0, 9).map((r, n) => ({ discordId: participants[n].discordId, expected: null,
    kda: { kills: r.kills, deaths: r.deaths, assists: r.assists } }));
  const evidence = { recognizedNames: rows.map(r => r.nickname), unmatchedNames: ["unknown"],
    missingDiscordIds: ["109"], nameRows: rows.map((r, n) => ({ id: r.id, side: r.side, nickname: r.nickname,
      matchedDiscordId: n === 9 ? null : participants[n].discordId })) };
  const out = store.submitAxisMatch(1, image, kda, { score: { a: 3, b: 2 }, expected: null }, evidence, actor);
  const { players, rounds, photo, conflicts, roundConflict, missingPlayers } = out;
  return JSON.parse(JSON.stringify({ players, rounds, photo, conflicts, roundConflict, missingPlayers }));
}
test("native trusted screenshot receipts add only missing stats, preserve evidence and duplicate reliably", async t => {
  const f = fixture(t), a = await photos("#202020"), oldPreview = await photos("#333333");
  for (const [db, storage] of [[f.db, f.native], [f.shadow, f.old]]) {
    storage.setMatchStats(1, [{ discordId: "100", kda: { kills: 18, deaths: 7, assists: 2 }, expected: null }],
      { expected: null, score: { a: 5, b: 4 } });
    db.prepare("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(1,?,?,?,?)")
      .run(oldPreview.revision, oldPreview.width, oldPreview.height, oldPreview.data);
  }
  assert.equal(f.run(a, { mode: "--dry-run" }).players.length, 9);
  assert.equal(f.native.readMatchKda(1).size, 1);
  assert.equal(f.native.readMatchPhotoMetadata(1).revision, oldPreview.revision);
  assert.deepEqual(f.run(a), submitted(f.old, a));
  assert.deepEqual(f.native.readMatchKda(1), f.old.readMatchKda(1));
  const forecasts = (db) => db.prepare("SELECT number,a,b FROM axis_match_predictions ORDER BY number").all()
    .map(p => [p.number, p.a.toFixed(12), p.b.toFixed(12)]);
  assert.deepEqual(forecasts(f.db), forecasts(f.shadow));
  assert.deepEqual(f.run(a), submitted(f.old, a));
  for (const store of [f.native, f.old]) {
    const review = store.readAxisMatchReview(1);
    assert.equal(review.submissions.length, 2);
    assert.equal(review.conflicts[0].discordId, "100");
    assert.equal(review.submissions.find(p => p.photoRevision === oldPreview.revision).uploadedBy, "legacy");
    assert.deepEqual(review.roundConflict, { existing: { a: 5, b: 4 }, incoming: { a: 3, b: 2 } });
  }
});
test("native screenshot storage respects capture order, roster changes, roles and forecast rollback", async t => {
  const f = fixture(t), a = await photos("#222222"), newer = await photos("#555555");
  for (const store of [f.native, f.old]) {
    store.captureAxisMatchPhoto(1, a, actor);
    store.captureAxisMatchPhoto(1, newer, actor);
  }
  assert.deepEqual(f.run(a, { who: { sub: "not-an-uploader", name: null } }), { error: "Forbidden" });
  const altered = structuredClone(participants);
  altered[1].historyName = "Index changed";
  assert.deepEqual(f.run(a, { people: altered }), { error: "submission_conflict" });
  f.db.exec("CREATE TRIGGER fail_forecast BEFORE UPDATE ON axis_prediction_state BEGIN SELECT RAISE(ABORT,'test rollback'); END");
  assert.deepEqual(f.run(a), { error: "ocr_unavailable" });
  assert.equal(f.native.readMatchKda(1).size, 0);
  assert.equal(f.db.prepare("SELECT processing_status FROM axis_match_submissions WHERE photo_revision=?").get(a.revision).processing_status, "captured");
  f.db.exec("DROP TRIGGER fail_forecast");
  assert.deepEqual(f.run(a), submitted(f.old, a));
  assert.equal(f.native.readMatchPhotoMetadata(1).revision, newer.revision);
  assert.equal(f.db.prepare("SELECT processing_status FROM axis_match_submissions WHERE photo_revision=?").get(a.revision).processing_status, "processed");
});
