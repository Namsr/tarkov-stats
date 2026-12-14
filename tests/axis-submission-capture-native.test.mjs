import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import sharp from "sharp";
import { captureAxisPhotoUpload } from "../lib/server-axis-ocr.ts";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { axisScoreboardFrame } from "./fixtures/axis-ocr-scoreboard.mjs";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const vips = process.env.RUST_AXIS_TEST_VIPS_LIBRARY;
const needsVips = { skip: vips ? false : "requires explicitly supplied libvips and axis-ocr-vips feature" };
const actor = { sub: "local-uploader", name: null };
const now = Date.parse("2026-12-13T04:30:00Z");
function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-capture-")), path = join(dir, "axis.db");
  const db = new DatabaseSync(path), shadow = new DatabaseSync(":memory:");
  t.after(() => { try { db.close(); } finally { try { shadow.close(); } finally { removeClosedFixture(t, dir); } } });
  const prep = sql => {
    const store = createAxisLeagueStore(sql);
    const team = n => ({ name: null, players: Array.from({ length: 5 }, (_, i) => ({
      id: String(100 + n * 5 + i), name: "Player" + (n * 5 + i), profile: null,
      mmr: 1000, change: 5, avatarUrl: null,
    })) });
    const match = { number: 1, queueId: AXIS_CHANNEL_ID, queue: "AXIS", maps: ["Bowl"],
      time: AXIS_CURRENT_SEASON_START + 1000, winner: 0, teams: [team(0),team(1)] };
    store.publishArchive({ total: 1, page: 1, pages: 1, matches: [match] }, now);
    store.setAxisRole(actor.sub, "player");
    return store;
  };
  return { db, native: prep(db), old: prep(shadow),
    run: (data, { mode = "--apply", who = actor, matchNumber = 1 } = {}) => {
      const binary = spawnSync(rustBackendBinary(), ["capture-axis-upload", path, mode, String(now), resolve(vips)], {
        input: JSON.stringify({ matchNumber, actor: who, photoData: data.toString("base64") }),
        env: { ...process.env, PATH: "", ADMIN_GOOGLE_SUB: "" }, encoding: "utf8", timeout: 10000,
      });
      assert.equal(binary.status, 0, binary.error?.message ?? binary.stderr);
      return JSON.parse(binary.stdout);
    },
  };
}
test("native capture keeps the original PNG and metadata, not resized preview or OCR statistics", needsVips, async t => {
  const f = fixture(t);
  const old = await axisScoreboardFrame({ width: 1200, height: 440 });
  const newer = await axisScoreboardFrame({ width: 3200, height: 1150, offset: 7 });
  const pref = await captureAxisPhotoUpload(old.data.toString("base64"));
  assert.equal(f.run(old.data, { mode: "--dry-run" }).photo.revision, pref.revision);
  assert.equal(f.native.readMatchPhotoMetadata(1), null);
  for (const y of [old, newer]) {
    const photo = await captureAxisPhotoUpload(y.data.toString("base64"));
    const expected = f.old.captureAxisMatchPhoto(1, photo, actor);
    const saved = f.run(y.data);
    assert.deepEqual(saved, { ok: true, captured: true, matchNumber: 1, photo: expected });
    assert.equal(saved.photo.width, y.width);
    assert.deepEqual(Buffer.from(f.native.readMatchPhoto(1).data), photo.data);
    assert.equal(f.native.readMatchKda(1).size, 0);
  }
  assert.equal(f.run(old.data).photo.revision, pref.revision);
  assert.notEqual(f.native.readMatchPhotoMetadata(1).revision, pref.revision);
  const counts = f.db.prepare("SELECT processing_status FROM axis_match_submissions ORDER BY photo_revision").all();
  assert.deepEqual(counts.map(x => x.processing_status), ["captured", "captured"]);
});
test("native manual-review capture rejects ordinary pictures and unauthorized requests", needsVips, async t => {
  const f = fixture(t);
  const unrelated = await sharp({ create: { width: 900, height: 350, channels: 3, background: "#111" } })
    .png().toBuffer();
  assert.deepEqual(f.run(unrelated), { error: "not_scoreboard" });
  assert.deepEqual(f.run(unrelated, { matchNumber: 999 }), { error: "match_not_found" });
  assert.deepEqual(f.run(unrelated, { who: { sub: "other-user" } }), { error: "Forbidden" });
  assert.equal(f.native.readMatchPhotoMetadata(1), null);
  assert.equal(f.native.readMatchKda(1).size, 0);
});
