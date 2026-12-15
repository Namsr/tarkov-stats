import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { AXIS_CURRENT_SEASON_START } from "../lib/axis-seasons.ts";
import { axisScoreboardFrame } from "./fixtures/axis-ocr-scoreboard.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const vips = process.env.RUST_AXIS_TEST_VIPS_LIBRARY, onnx = process.env.RUST_AXIS_TEST_ONNX_LIBRARY;
const external = { skip: vips && onnx ? false : "requires explicit libvips and ONNX libraries and both native OCR features" };
const config = {
  secret: "local-test-key-only-for-fake-Discord-bridge",
  guild: "909090909090909001", channel: "909090909090909002", other: "909090909090909003",
  message: "909090909090909004", attachment: "909090909090909005", author: "909090909090909006",
};
function input(data, extra = {}) {
  return { matchNumber: 1, guildId: config.guild, channelId: config.channel, parentChannelId: null,
    messageId: config.message, attachmentId: config.attachment, authorId: config.author,
    photo: { data }, ...extra };
}
async function fixture(t, { enabled = true, trusted = true } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-discord-")), path = join(dir, "axis.db");
  let db, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), NODE_ENV: "production",
    RUST_AXIS_SUBMISSION_API_ENABLED: "false", RUST_AXIS_DISCORD_SUBMISSION_API_ENABLED: enabled ? "true" : "false",
    AXIS_NATIVE_VIPS_LIBRARY: resolve(vips), AXIS_NATIVE_ONNX_LIBRARY: resolve(onnx),
    AXIS_NATIVE_OCR_ASSETS: resolve("assets", "axis-ocr"), AXIS_DISCORD_SECRET: trusted ? config.secret : "",
    AXIS_DISCORD_GUILD_ID: config.guild, AXIS_DISCORD_CHANNEL_IDS: config.channel,
  });
  const url = server.base + "/api/integrations/discord/axis-submission";
  return { db: () => (db ??= new DatabaseSync(path)),
    send: (body, bearer = "Bearer " + config.secret, type = "application/json") => fetch(url, {
      method: "POST", body: JSON.stringify(body), headers: { authorization: bearer, "content-type": type },
      signal: AbortSignal.timeout(15000),
    }),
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
  return store;
}
test("native server-side Discord route captures, processes and deduplicates without changing the bot", external, async t => {
  const f = await fixture(t), db = f.db(), store = prepare(db);
  const image = await axisScoreboardFrame({ width: 1400, height: 495, offset: 7 });
  const data = image.data.toString("base64");
  const source = input(data, { channelId: config.other, parentChannelId: config.channel });
  const got = await f.send({ ...source, captureOnly: true });
  assert.equal(got.status, 200);
  assert.equal(got.headers.get("cache-control"), "no-store");
  assert.equal(got.headers.get("x-robots-tag"), "noindex");
  assert.equal(got.headers.get("referrer-policy"), "no-referrer");
  const captured = await got.json();
  assert.equal(captured.captured, true);
  assert.equal(captured.photo.width, 1400);
  assert.equal(store.readMatchKda(1).size, 0);
  assert.equal(db.prepare("SELECT processing_status FROM axis_match_submissions").get().processing_status, "captured");
  const outcome = await f.send(source);
  assert.equal(outcome.status, 200);
  const receipt = await outcome.json();
  assert.equal(receipt.coveragePercent, 100);
  assert.equal(receipt.recognizedPlayers, 10);
  assert.equal(receipt.needsReview, false);
  assert.doesNotMatch(JSON.stringify(receipt), /discord_909|file|photoRevision|google_sub/);
  assert.equal(store.readMatchKda(1).size, 10);
  const retry = await f.send(source);
  assert.equal(retry.status, 200);
  assert.deepEqual(await retry.json(), receipt);
  const persisted = db.prepare("SELECT processing_status,google_sub FROM axis_match_submissions").all();
  assert.equal(persisted.length, 1);
  assert.equal(persisted[0].processing_status, "processed");
  assert.equal(persisted[0].google_sub, "discord_" + config.author);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM axis_google_accounts").get().n, 0);
});
test("native Discord intake stays disabled by default and enforces the bearer, channel and separate author quota", external, async t => {
  const f = await fixture(t), disabled = await fixture(t, { enabled: false }), noKey = await fixture(t, { trusted: false });
  prepare(f.db());
  assert.equal((await disabled.send(input("AA=="))).status, 404);
  assert.equal((await noKey.send(input("AA=="))).status, 503);
  assert.equal((await f.send(input("AA=="), "Bearer wrong")).status, 401);
  assert.equal((await f.send(input("AA=="), "Basic " + config.secret)).status, 401);
  assert.equal((await f.send(input("AA=="), "Bearer " + config.secret, "text/plain")).status, 415);
  assert.equal((await f.send(input("AA==", { guildId: config.other }))).status, 403);
  assert.equal((await f.send(input("AA==", { channelId: config.other }))).status, 403);
  assert.equal((await f.send(input("AA==", { authorId: "123" }))).status, 400);
  const valid = "Bearer " + config.secret;
  const missing = input("AA==", { matchNumber: 707 });
  for (let n = 0; n < 6; n++) assert.equal((await f.send(missing, valid)).status, 404);
  assert.equal((await f.send(missing, valid)).status, 429);
  assert.equal((await f.send({ ...missing, captureOnly: true }, valid)).status, 404);
});
