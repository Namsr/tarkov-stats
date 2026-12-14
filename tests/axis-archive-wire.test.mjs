import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { AXIS_SERVER_ID, AXIS_CHANNEL_ID } from "../lib/axis-league.ts";
import { parseAxisHistory } from "../lib/axis-history.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const row = (number, patch = {}) => ({
  guild_id: AXIS_SERVER_ID, game_num: number, queue_channel: AXIS_CHANNEL_ID,
  time: "2026-12-12 12:15:16.123456789",
  game: "Blast Gang", winner: 0, team_names: ["Team A", null],
  teams: [[{ id: "1", name: "Player One", avatar_url: "https://cdn.discordapp.com/avatars/1/a_test.png?secret=remove",
    mmr: 1250, mmr_change: 14 }], [{ id: "2", name: "Player Two", avatar_url: "https://untrusted.invalid/avatars/2/b.png",
    mmr: 1150, mmr_change: -14 }]],
  matchdata: [["Map", ["Bowl", "Bowl"]], ["private-data", ["must-not-leave"]]],
  arbitrary_private_body: "must-not-leave",
  ...patch,
});
const page = (data, current = 1, size = data.length, total = data.length) => ({
  pagination: { current_page: current, per_page: size, total_items: total, total_pages: Math.max(1, Math.ceil(total / size)) },
  data,
});
function invoke(document, number, size) {
  const input = typeof document === "string" ? document : JSON.stringify(document);
  return spawnSync(rustBackendBinary(), ["parse-axis-history", String(number), String(size)], {
    input, encoding: "utf8", env: { ...process.env, PATH: "" }, timeout: 8000,
  });
}
function valid(document, number, size) {
  const r = invoke(document, number, size);
  assert.equal(r.status, 0, r.error?.message ?? r.stderr);
  const value = JSON.parse(r.stdout);
  assert.deepEqual(value, parseAxisHistory(document, number, size));
  assert.doesNotMatch(r.stdout, /untrusted\.invalid|secret=|private-data|must-not-leave/);
  return value;
}
test("native archive ingestion codec matches the wire DTO and cannot expose hidden MMR or URLs", () => {
  const offsets = [
    row(6, { time: "2026-12-12T15:15:16.123456+03:00" }),
    row(5, { time: "2026-12-12T12:15:16.123Z", winner: -2 }),
    row(4, { show_mmr: false, teams: [[{ id: "7", name: "Hidden", mmr: "invalid", mmr_change: {} }], []] }),
    row(3, { time: null, winner: null, queue_channel: "bad", game: null }),
  ];
  const response = valid(page(offsets), 1, 4);
  assert.equal(response.matches[0].time, response.matches[1].time);
  assert.equal(response.matches[0].time, response.matches[2].time);
  assert.equal(response.matches[2].teams[0].players[0].mmr, null);
  assert.equal(response.matches[3].queueId, null);
  valid(page([], 2, 25, 0), 2, 25);
  valid(page([row(11)], 2, 3, 4), 2, 3);
});
test("native archive ingestion rejects a wrong producer, truncated page, malformed values and ordering", () => {
  const variants = [
    [page([row(9, { guild_id: "bad" })]), 1, 1],
    [page([row(9, { winner: 2 })]), 1, 1],
    [page([row(9, { time: "2026-12-12" })]), 1, 1],
    [page([row(9, { time: "2026-12-12T12:15:60Z" })]), 1, 1],
    [page([row(9, { time: "2026-12-12T12:15:00.+" })]), 1, 1],
    [page([row(9, { teams: Array.from({ length: 17 }, () => []) })]), 1, 1],
    [page([row(9, { teams: [[{ id: "x", name: "Invalid" }]] })]), 1, 1],
    [page([row(9, { matchdata: [["Map", [" "]]] })]), 1, 1],
    [page([row(9, { game_num: Number.MAX_SAFE_INTEGER + 1 })]), 1, 1],
    [page([row(9), row(9)]), 1, 2],
    [page([row(9), row(10)]), 1, 2],
    [page([row(9)], 1, 25, 26), 1, 25],
    [page([row(9)]), 2, 1],
  ];
  for (const [document, offset, size] of variants) {
    assert.throws(() => parseAxisHistory(document, offset, size));
    const result = invoke(document, offset, size);
    assert.notEqual(result.status, 0);
    assert.equal(result.stdout, "");
  }
  const oversized = invoke(" ".repeat(16 * 1024 * 1024 + 1), 1, 25);
  assert.notEqual(oversized.status, 0);
  assert.match(oversized.stderr, /too large/);
});
