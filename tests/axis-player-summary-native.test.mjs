import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { buildAxisPlayerSummary } from "../lib/axis-player-profile.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const identity = { id: "1", name: "Fixture player", avatarUrl: null, profile: { aid: 123, mode: "arena" } };
const linked = { id: "2", name: "Current nickname", avatarUrl: "https://cdn.discordapp.com/avatars/2/a.png",
  profile: { aid: 456, mode: "arena" }, position: 2, mmr: 1250, peakMmr: 1400, games: 50, wins: 30,
  losses: 20, winrate: 0.6, streak: 2, peakStreak: 7 };
const current = { ...linked, ...identity, position: 1, mmr: 1500, peakMmr: 1700, games: 99, wins: 62,
  losses: 37, winrate: 62 / 99, streak: -1, peakStreak: 10 };
const member = (id, patch = {}) => ({ id, name: "name-" + id, avatarUrl: null, mmr: 1000, change: 0,
  profile: null, kda: null, ...patch });
const fixture = (patch = {}) => ({
  identity, matches: [], players: [current, linked],
  current: false, averages: { mmr: 1250, games: 74.5, winrate: 0.64 }, averageKda: 2.4,
  archiveComplete: true, ...patch,
});
function match(number, winner, team, opponents, maps = ["Pit"]) {
  return { number, winner, time: Date.UTC(2026, 11, 12, 12, number), maps,
    teams: [{ players: team }, { players: opponents }] };
}
function invoke(input) {
  return spawnSync(rustBackendBinary(), ["summarize-axis-player"], {
    input: typeof input === "string" ? input : JSON.stringify(input),
    env: { ...process.env, PATH: "" }, encoding: "utf8", timeout: 5000,
  });
}
function verify(input) {
  const process = invoke(input);
  assert.equal(process.status, 0, process.error?.message ?? process.stderr);
  const answer = JSON.parse(process.stdout);
  const legacy = buildAxisPlayerSummary(input.identity, input.matches, input.players, input.current,
    input.averages, input.averageKda, input.archiveComplete);
  assert.deepEqual(answer, JSON.parse(JSON.stringify(legacy)));
  return answer;
}
test("native player summary preserves standings, archive, maps and a real opponent streak", () => {
  const matches = [];
  for (let n = 30; n >= 1; n -= 1) {
    const team = [member("1", { mmr: 1900 + n, change: n % 2 ? -15 : 14,
      kda: n % 2 ? null : { kills: 12, deaths: 0, assists: 2 } })];
    if (n > 18) team.push(member("2"));
    const enemies = [member("5")];
    if (n <= 18) enemies.push(member("2", { profile: { aid: 888, mode: "pve" } }));
    const result = n === 30 ? -1 : n === 29 ? null : n === 19 ? -2 : n === 24 || n <= 17 ? 0 : 1;
    matches.push(match(n, result, team, enemies, n % 3 ? ["Pit", "Pit"] : ["Pit", "Bowl"]));
  }
  const historical = verify(fixture({ matches }));
  assert.equal(historical.archivedGames, 28);
  assert.ok(historical.combat.kills > 0);
  assert.equal(historical.teammates.find((p) => p.id === "2").name, "Current nickname");
  assert.equal(historical.opponents.find((p) => p.id === "2").profile.aid, 888);
  assert.ok(historical.story.revenge);
  assert.equal(historical.story.revenge.matchNumber, 24);
  assert.equal(verify(fixture({ matches, archiveComplete: false })).story.revenge, null);
  const active = verify(fixture({ matches, current: true }));
  assert.equal(active.stats.position, 1);
  assert.equal(active.stats.games, 99);
  assert.equal(active.stats.streak, -1);
  assert.ok(active.maps.some((map) => map.name === "Pit / Bowl"));
});

test("native summary matches the TypeScript oracle across mixed roster, map and outcome distributions", () => {
  verify(fixture());
  verify(fixture({ current: true }));
  let seed = 12112;
  const draw = (cap) => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed % cap;
  };
  for (let variant = 0; variant < 30; variant += 1) {
    const games = [];
    for (let n = 60; n >= 1; n -= 1) {
      const me = member("1", { mmr: draw(4) ? 1100 + draw(500) : null,
        change: draw(35) - 17, kda: draw(3) ? { kills: draw(20), deaths: draw(20), assists: draw(10) } : null });
      const team = [member(String(2 + draw(20))), member(String(2 + draw(20)))];
      if (draw(10)) team.push(me);
      const enemy = [member(String(2 + draw(20))), member(String(2 + draw(20)))];
      const types = [null, 0, 0, 1, -2, -1, 9];
      const labels = ["Bowl", "Pit", "Air Pit", "Ангар", "Hangar"];
      const players = draw(2) ? [team, enemy] : [enemy, team];
      games.push(match(n, types[draw(types.length)], ...players,
        Array.from({ length: draw(4) }, () => labels[draw(labels.length)])));
    }
    verify(fixture({ matches: games, current: variant % 2 === 0,
      archiveComplete: variant % 3 === 0, averageKda: variant % 4 === 0 ? null : 1.4 }));
  }
});

test("native summary rejects malformed and oversized stdin without a fallback", () => {
  assert.notEqual(invoke('{"identity":null}').status, 0);
  const over = invoke(" ".repeat(32 * 1024 * 1024 + 1));
  assert.notEqual(over.status, 0);
  assert.match(over.stderr, /exceeds size limit/);
});
