import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { registerHooks } from "node:module";
import test from "node:test";
import { parseAxisOcrNameRows } from "../lib/axis-match-submission.ts";
import { parseAxisOcrCounter } from "../lib/axis-ocr.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const mocks = registerHooks({ resolve(specifier, context, next) {
  if (specifier === "@/lib/arena/service") return {
    shortCircuit: true,
    url: "data:text/javascript,export async function getArenaProfile(){throw Error('not used for pure roster tests')}",
  };
  return next(specifier, context);
} });
const { validateAxisOcrNames, axisOcrStatsPlayerIds } = await import("../lib/axis-server-match-validation.ts");
mocks.deregister();
function fixture() {
  const members = Array.from({ length: 10 }, (_, n) => ({
    discordId: String(100 + n), teamIndex: n < 5 ? 0 : 1,
    historyName: "Historic_" + n, arenaNickname: ["Jóse", "Русский", "THE___END"][n] ?? "Nickname_" + n,
  }));
  const rows = members.map(({ arenaNickname }, n) => ({
    id: "ocr-" + n, side: n < 5 ? "left" : "right", index: n % 5,
    nickname: ["JO\u0301SE", "русский", "the_end"][n] ?? arenaNickname,
    kills: n, deaths: n + 4, assists: n + 8,
    numberConfidence: { kills: 0.9, deaths: 0.9, assists: 0.9 }, confidence: 0.9,
  }));
  return { participants: members,
    result: { rows, score: { left: 3, right: 7 }, scoreConfidence: { left: 0.9, right: 0.9 } } };
}
function go(body) {
  return spawnSync(rustBackendBinary(), ["validate-axis-upload"], {
    input: JSON.stringify(body), encoding: "utf8", env: { ...process.env, PATH: "" }, timeout: 5000,
  });
}
function oracle({ result, participants }) {
  const validation = validateAxisOcrNames(result, { matchNumber: 1, participants });
  const statIds = axisOcrStatsPlayerIds(result, validation);
  const players = result.rows.filter(row => statIds.has(validation.safety.safeAssignments[row.id])).map(row => ({
    discordId: validation.safety.safeAssignments[row.id],
    kda: { kills: parseAxisOcrCounter(row.kills), deaths: parseAxisOcrCounter(row.deaths), assists: parseAxisOcrCounter(row.assists) },
    expected: null,
  }));
  const left = parseAxisOcrCounter(result.score.left), right = parseAxisOcrCounter(result.score.right);
  const score = validation.leftTeam === 0 ? { a: left, b: right } : { a: right, b: left };
  return {
    players, rounds: left === null || right === null ? null : { score, expected: null },
    evidence: { recognizedNames: validation.recognizedNames, unmatchedNames: validation.unmatchedNames,
      missingDiscordIds: participants.filter(p => !statIds.has(p.discordId)).map(p => p.discordId),
      nameRows: parseAxisOcrNameRows(result.rows.map(row => ({ ...row, matchedDiscordId: validation.assignments[row.id] ?? null }))),
    },
  };
}
test("native trusted OCR validation matches TypeScript for alias uniqueness, missing counters and reversed scores", () => {
  for (const change of [
    () => {},
    ({ result }) => { result.rows[8].nickname = "unmatched test"; result.rows[4].kills = null; },
    ({ result }) => { for (const row of result.rows) row.side = row.side === "left" ? "right" : "left"; },
    ({ result }) => { result.rows[8].kills = "005"; result.score.left = null; result.rows[9].assists = 10000; },
    ({ result }) => { result.rows[0].nickname = ""; result.rows[4].nickname = "unmatched"; },
  ]) {
    const input = fixture();
    change(input);
    const expected = oracle(input);
    const reply = go(input);
    assert.equal(reply.status, 0, reply.stderr);
    assert.deepEqual(JSON.parse(reply.stdout), expected);
  }
});
test("native OCR abstains on ambiguous or unsupported screenshots", () => {
  for (const change of [
    ({ participants }) => { participants[0].arenaNickname = participants[1].arenaNickname; participants[2].arenaNickname = participants[3].arenaNickname; },
    ({ result }) => { result.rows[0].nickname = result.rows[7].nickname; result.rows[2].nickname = "unmatched"; },
    ({ result }) => { result.rows[0].side = "right"; result.rows[7].side = "left"; },
    ({ result }) => { result.rows[1].id = result.rows[0].id; },
    ({ participants }) => { participants.pop(); },
  ]) {
    const input = fixture();
    change(input);
    assert.throws(() => oracle(input));
    const reply = go(input);
    assert.notEqual(reply.status, 0);
    assert.equal(reply.stdout, "");
  }
});
