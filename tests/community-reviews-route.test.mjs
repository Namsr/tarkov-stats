import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    if (specifier === "@/lib/operator-auth") {
      return { shortCircuit: true, url: pathToFileURL(resolve("tests/fixtures/operator-auth-shim.mjs")).href };
    }
    if (specifier === "@/lib/community-reports-db") {
      return { shortCircuit: true, url: pathToFileURL(resolve("tests/fixtures/community-reports-store-shim.mjs")).href };
    }
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    return nextResolve(specifier, context);
  },
});

const store = await import("./fixtures/community-reports-store-shim.mjs");
const { GET } = await import("../app/api/operator/community-reviews/route.ts");
const call = (query) => GET(new Request(`http://localhost/api/operator/community-reviews${query}`));

// The claim route signs and verifies real cookies, and both the review gate and
// the signing key are read from the environment at call time, so the feature is
// switched on here rather than stubbed out.
process.env.COMMUNITY_REVIEW_ENABLED = "true";
process.env.HELPER_COOKIE_SECRET = "a-helper-cookie-secret-with-32-characters";
const { NextRequest } = await import("next/server");
const { POST: claim } = await import("../app/api/community/ban-reviews/claim/route.ts");

const claimRequest = (cookie, ip) => new NextRequest("http://localhost/api/community/ban-reviews/claim", {
  method: "POST",
  headers: {
    "content-type": "application/json",
    "x-real-ip": ip,
    ...(cookie === undefined ? {} : { cookie: `seasonal_helper=${cookie}` }),
  },
  body: JSON.stringify({ limit: 3 }),
});

test("the operator reviews route rejects a request without an aid", async () => {
  const opened = store.calls.getCommunityReportsStore;
  const response = await call("");
  assert.equal(response.status, 400);
  assert.deepEqual(await response.json(), { error: "aid is required" });
  // The unfiltered query returns every account's review, so the rejection has
  // to happen before the store is opened, not after the query has run.
  assert.equal(store.calls.getCommunityReportsStore, opened);
});

test("the operator reviews route hands a supplied aid to the store", async () => {
  const opened = store.calls.getCommunityReportsStore;
  const response = await call("?aid=7");
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {
    reviews: [{ aid: 7, reportCount: 1, yesCount: 0, noCount: 0, lastReportedAt: 1 }],
  });
  assert.equal(store.calls.getCommunityReportsStore, opened + 1);
});

const cookieValue = (response) => {
  const header = response.headers.get("set-cookie");
  assert.ok(header, "the claim response carries no helper cookie");
  return header.split(";")[0].slice("seasonal_helper=".length);
};

test("the claim route mints an identity on a first visit and keeps it for the same cookie", async () => {
  const first = await claim(claimRequest(undefined, "203.0.113.1"));
  assert.equal(first.status, 200);
  const token = cookieValue(first);
  assert.deepEqual(await first.json(), { candidates: [{ aid: 100, reportCount: 2, lastReportedAt: 1 }] });
  const minted = store.calls.candidates.at(-1);
  assert.match(minted, /^[0-9a-f-]{36}$/);

  const again = await claim(claimRequest(token, "203.0.113.1"));
  assert.equal(again.status, 200);
  assert.equal(again.headers.get("set-cookie"), null, "a valid session must not be re-minted");
  assert.equal(store.calls.candidates.at(-1), minted, "the same cookie has to keep its own vote key");
});

test("the claim route fails closed on a helper cookie it cannot verify", async () => {
  const token = cookieValue(await claim(claimRequest(undefined, "203.0.113.2")));
  const corrupted = token.slice(0, -4) + (token.endsWith("AAAA") ? "BBBB" : "AAAA");
  const opened = store.calls.getCommunityReportsStore;
  const served = store.calls.candidates.length;

  const response = await claim(claimRequest(corrupted, "203.0.113.2"));
  assert.equal(response.status, 401);
  assert.deepEqual(await response.json(), { error: "Invalid helper session" });
  // A new cookie here is the whole defect: the helper would vote under a fresh
  // identity, which deduplication on (helper_id, aid) cannot see.
  assert.equal(response.headers.get("set-cookie"), null, "a broken cookie must not be answered with a new identity");
  assert.equal(store.calls.getCommunityReportsStore, opened, "the rejection happens before the store is read");
  assert.equal(store.calls.candidates.length, served, "no identity was minted");
});

test("the claim route charges the rate limiter for a rejected cookie", async () => {
  const statuses = [];
  for (let attempt = 0; attempt < 10; attempt += 1) {
    statuses.push((await claim(claimRequest("not-a-token", "203.0.113.3"))).status);
  }
  assert.deepEqual(statuses, Array(10).fill(401), "a rejected cookie costs budget instead of bypassing it");
  assert.equal((await claim(claimRequest("not-a-token", "203.0.113.3"))).status, 429);
});

test("native operator reviews reads exactly one authorized aggregate without writing storage", async t => {
  const { DatabaseSync } = await import("node:sqlite");
  const { existsSync, mkdtempSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { createSqliteCommunityReportsStore } = await import("../lib/community-reports-db.ts");
  const dir = mkdtempSync(join(tmpdir(), "rust-op-reviews-"));
  const file = join(dir, "reports.db");
  const missing = join(dir, "missing.db");
  const secret = "local-operator-fixture-key-0123456789-abcdefghijk";
  const db = new DatabaseSync(file);
  const old = createSqliteCommunityReportsStore(db);
  for (const [userSub, aid, mode, cycleId, createdAt] of [
    ["private-reporter-a", 7, "seasonal", "s1", 50],
    ["private-reporter-b", 7, "arena", "", 60],
    ["private-reporter-c", 123, "regular", "", 180],
  ]) await old.report({ userSub, aid, mode, cycleId, createdAt });
  await old.vote({ helperId:"private-voter-a", aid:7, verdict:"yes", createdAt:64 });
  await old.vote({ helperId:"private-voter-b", aid:7, verdict:"no", createdAt:65 });
  await old.vote({ helperId:"private-voter-a", aid:123, verdict:"no", createdAt:185 });
  const before = db.prepare("PRAGMA data_version").get().data_version;
  let runtime;
  try {
    runtime = await startRustBackend({ PROFILE_REFRESH_SECRET:secret, REPORTS_SQLITE_PATH:file });
    const target = runtime.base + "/api/operator/community-reviews";
    const get = (query = "", authorization = "Bearer " + secret) => fetch(target + query, {
      headers:{ authorization }, redirect:"manual",
    });
    const check = async (r, code) => {
      assert.equal(r.status, code);
      assert.equal(r.headers.get("cache-control"), "no-store");
      assert.equal(r.headers.get("referrer-policy"), "no-referrer");
      return r.json();
    };
    for (const input of ["", "bearer " + secret, "Bearer wrong", "Basic " + secret]) {
      assert.deepEqual(await check(await get("?aid=7", input), 401), { error:"Unauthorized" });
    }
    assert.deepEqual(await check(await get(), 400), { error:"aid is required" });
    for (const input of ["", "0", "7.0", "foo", "1000000000000000"]) {
      assert.deepEqual(await check(await get("?aid=" + input), 400), { error:"Invalid account ID" });
    }
    for (const [input, id] of [
      ["?aid=7&aid=123", 7],
      ["?aid=123", 123],
      ["?aid=" + encodeURIComponent("https://tarkov.dev/players/pvp-season/7?x=1"), 7],
      ["?aid=999999999999999", 999999999999999],
    ]) {
      const expected = (await old.reviews(id)).map(({ aid,reportCount,yesCount,noCount,lastReportedAt }) =>
        ({ aid,reportCount,yesCount,noCount,lastReportedAt }));
      assert.deepEqual(await check(await get(input), 200), { reviews:expected });
    }
    const head = await fetch(target + "?aid=7", { method:"HEAD", headers:{ authorization:"Bearer " + secret } });
    assert.equal(head.status, 200);
    assert.equal(await head.text(), "");
    const slash = await get("/?aid=7");
    assert.equal(slash.status, 308);
    assert.equal(slash.headers.get("location"), "/api/operator/community-reviews?aid=7");
    assert.equal(db.prepare("PRAGMA data_version").get().data_version, before);
    await runtime.stop();
    runtime = await startRustBackend({ PROFILE_REFRESH_SECRET:secret, REPORTS_SQLITE_PATH:missing });
    assert.deepEqual(await check(await fetch(runtime.base + "/api/operator/community-reviews?aid=7",
      { headers:{authorization:"Bearer " + secret} }), 503), { error:"Storage unavailable" });
    assert.equal(existsSync(missing), false);
  } finally {
    try { await runtime?.stop(); } finally {
      try { db.close(); } finally { removeClosedFixture(t, dir); }
    }
  }
});
