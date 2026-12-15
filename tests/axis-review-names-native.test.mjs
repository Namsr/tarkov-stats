import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { recheckAxisMatchReviewNames } from "../lib/axis-match-submission.ts";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const participants = Array.from({ length: 10 }, (_, n) => ({
  discordId: String(100 + n), teamIndex: n < 5 ? 0 : 1, historyName: "History" + n,
  arenaNickname: ["Jóse", "Русский", "THE___END", "ΑΒΓΟΣ"][n] ?? "Nickname" + n,
}));
const run = input => spawnSync(rustBackendBinary(), ["recheck-axis-review"], {
  input: typeof input === "string" ? input : JSON.stringify(input),
  encoding: "utf8", env: { ...process.env, PATH: "" }, timeout: 5000,
});
function examples() {
  const nameRows = participants.map(({ discordId, arenaNickname }, n) => ({
    id: "row-" + n, side: n < 5 ? "left" : "right",
    nickname: ["JO\u0301SE", "русский", "the_end", "αβγος"][n] ?? arenaNickname,
    matchedDiscordId: n === 7 ? null : discordId,
  }));
  const submission = {
    recognizedNames: nameRows.map(r => r.nickname), submissions: [],
    unmatchedNames: [nameRows[7].nickname], missingDiscordIds: [participants[7].discordId],
    uploadedBy: "fixture-local", nameRows,
  };
  return { review: { matchNumber: 123, missingStats: ["107"], unmatchedNames: submission.unmatchedNames,
    nicknameMismatches: submission.unmatchedNames, unreadableNames: 0, submissions: [submission] }, participants: structuredClone(participants) };
}
function checked(input) {
  const actual = run(input);
  assert.equal(actual.status, 0, actual.error?.message ?? actual.stderr);
  const result = JSON.parse(actual.stdout);
  const legacy = recheckAxisMatchReviewNames(input.review, input.participants);
  assert.deepEqual(result, JSON.parse(JSON.stringify(legacy)));
  assert.deepEqual(result.submissions, input.review.submissions, "never rewrite original evidence");
  return result;
}
test("native AXIS review normalizes Unicode and safely clears a proven name warning", () => {
  const input = examples();
  assert.deepEqual(checked(input).unmatchedNames, []);
  for (const row of input.review.submissions[0].nameRows) delete row.matchedDiscordId;
  assert.deepEqual(checked(input).unmatchedNames, [], "one legacy row may be proved by exclusion");
  input.review.submissions[0].missingDiscordIds = ["106"];
  assert.equal(checked(input).unmatchedNames.length, 1, "wrong old missing player is not proof");
});
test("native AXIS review never clears swapped, duplicate, contradictory or weak evidence", () => {
  for (const scenario of [
    ({ participants }) => { [participants[6].arenaNickname, participants[7].arenaNickname] =
      [participants[7].arenaNickname, participants[6].arenaNickname]; },
    ({ participants }) => { participants[1].arenaNickname = participants[7].arenaNickname; },
    ({ participants }) => { participants[1].teamIndex = 1; participants[7].teamIndex = 0; },
    ({ participants }) => { participants[6].arenaNickname = "Changed"; },
    ({ review }) => { review.submissions[0].recognizedNames[1] = "Different OCR"; },
    ({ review }) => { delete review.submissions[0].nameRows; },
  ]) {
    const input = examples(); scenario(input);
    assert.deepEqual(checked(input).unmatchedNames, input.review.unmatchedNames);
  }
  const input = examples();
  input.review.submissions.push({ recognizedNames: [], unmatchedNames: [" ", "", "Duplicate", "Duplicate"],
    missingDiscordIds: [], nameRows: null });
  const result = checked(input);
  assert.deepEqual(result.nicknameMismatches, ["Duplicate"]);
  assert.equal(result.unreadableNames, 2);
});
test("native AXIS review rejects corrupt evidence and an oversized request", () => {
  const input = examples();
  input.review.submissions[0].nameRows[1].id = input.review.submissions[0].nameRows[0].id;
  assert.notEqual(run(input).status, 0);
  assert.notEqual(run("{}").status, 0);
  const over = run(" ".repeat(4 * 1024 * 1024 + 1));
  assert.notEqual(over.status, 0);
  assert.match(over.stderr, /exceeds input limit/);
});
