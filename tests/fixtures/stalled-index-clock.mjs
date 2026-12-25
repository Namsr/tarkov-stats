// Loaded only by the two stalled-index test children. Use the real timeout signal;
// shorten its wall-clock duration only after checking the exact production request.
import assert from "node:assert/strict";

const timeout = AbortSignal.timeout.bind(AbortSignal);
let deadline;
AbortSignal.timeout = ms => {
  assert.equal(deadline,undefined,"index job must not reset its deadline");
  assert.equal(ms,30_000,"unexpected production index budget");
  process.stderr.write("stalled-fixture: budget=30000\n");
  deadline = timeout(1_500);
  deadline.addEventListener("abort",()=>process.stderr.write("stalled-fixture: native deadline fired\n"),{once:true});
  return deadline;
};
const fetch = globalThis.fetch;
globalThis.fetch = async (...args) => {
  assert.ok(deadline && args[1]?.signal === deadline,"index request must carry its deadline");
  const response = await fetch(...args); // forward arguments unchanged; do not mock fetch or its body
  process.stderr.write("stalled-fixture: received headers\n");
  return response;
};
