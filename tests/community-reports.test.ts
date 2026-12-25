import assert from "node:assert/strict";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import {
  createSqliteCommunityReportsStore,
  getCommunityReportsStore,
  type CommunityReportsStore,
} from "../lib/community-reports-db.ts";

const storeFactories: [string, () => CommunityReportsStore][] = [
  ["SQLite", () => createSqliteCommunityReportsStore(new DatabaseSync(":memory:"))],
];

for (const [name, makeStore] of storeFactories) {
  test(`${name}: reports are globally unique, idempotent, and keep ranking history`, async () => {
    const store = makeStore();
    assert.deepEqual(await store.report({ userSub: "google-a", aid: 7, mode: "regular", cycleId: "persistent", createdAt: 10 }), { already: false, count: 1 });
    assert.deepEqual(await store.report({ userSub: "google-a", aid: 7, mode: "seasonal", cycleId: "wipe", createdAt: 11 }), { already: true, count: 1 });
    await Promise.all([
      store.report({ userSub: "google-b", aid: 7, mode: "pve", cycleId: "persistent", createdAt: 12 }),
      store.report({ userSub: "google-c", aid: 8, mode: "arena", cycleId: "persistent", createdAt: 13 }),
    ]);
    assert.equal(await store.count(7), 2);
    assert.equal(await store.reportedBy("google-a", 7), true);
    assert.deepEqual((await store.candidates("helper-a", 3)).map(({ aid, reportCount, lastReportedAt }) => ({ aid, reportCount, lastReportedAt })), [
      { aid: 7, reportCount: 2, lastReportedAt: 12 }, { aid: 8, reportCount: 1, lastReportedAt: 13 },
    ]);
  });

  test(`${name}: withdrawing a report is scoped to its author and account and can be repeated`, async () => {
    const store = makeStore();
    await store.report({ userSub: "alice", aid: 7, mode: "seasonal", cycleId: "old-cycle", createdAt: 1 });
    await store.report({ userSub: "bob", aid: 7, mode: "arena", cycleId: "persistent", createdAt: 2 });
    await store.report({ userSub: "alice", aid: 8, mode: "regular", cycleId: "persistent", createdAt: 3 });
    await store.vote({ helperId: "helper", aid: 7, verdict: "yes" });
    assert.deepEqual(await store.unreport("alice", 7), { count: 1 });
    assert.equal(await store.reportedBy("alice", 7), false);
    assert.equal(await store.reportedBy("bob", 7), true);
    assert.equal(await store.reportedBy("alice", 8), true);
    assert.deepEqual((await store.reviews(7)).map(({ modes, yesCount }) => ({ modes, yesCount })), [{ modes: ["arena"], yesCount: 1 }]);
    assert.deepEqual(await store.unreport("alice", 7), { count: 1 });
    assert.deepEqual(await store.unreport("bob", 7), { count: 0 });
    assert.deepEqual(await store.reviews(7), []);
    assert.deepEqual((await store.candidates("new-helper", 10)).map(({ aid }) => aid), [8]);
    assert.deepEqual(await store.report({ userSub: "alice", aid: 7, mode: "pve", cycleId: "persistent" }), { already: false, count: 1 });
    assert.equal((await store.reviews(7))[0].yesCount, 1);
    assert.deepEqual(await store.unreport("nobody", 999), { count: 0 });
  });

  test(`${name}: votes are idempotent and exclude a helper's prior candidates`, async () => {
    const store = makeStore();
    await store.report({ userSub: "google-a", aid: 70, mode: "regular", cycleId: "persistent", createdAt: 1 });
    await store.report({ userSub: "google-b", aid: 80, mode: "regular", cycleId: "persistent", createdAt: 2 });
    assert.deepEqual(await store.vote({ helperId: "helper-a", aid: 70, verdict: "yes", createdAt: 3 }), { already: false, missing: false });
    assert.deepEqual(await store.vote({ helperId: "helper-a", aid: 70, verdict: "no", createdAt: 4 }), { already: true, missing: false });
    assert.deepEqual((await store.candidates("helper-a", 3)).map((candidate) => candidate.aid), [80]);
    assert.deepEqual(await store.vote({ helperId: "helper-b", aid: 999, verdict: "yes" }), { already: false, missing: true });
    assert.deepEqual(await store.reviews(70), [{
      aid: 70, mode: "regular", modes: ["regular"], cycleId: "persistent", seasonalCycleId: null, reportCount: 1, lastReportedAt: 1, yesCount: 1, noCount: 0,
    }]);
  });

  test(`${name}: equal timestamps choose the same latest source`, async () => {
    const store = makeStore();
    await store.report({ userSub: "google-a", aid: 9, mode: "regular", cycleId: "persistent", createdAt: 10 });
    await store.report({ userSub: "google-z", aid: 9, mode: "arena", cycleId: "persistent", createdAt: 10 });
    assert.deepEqual(await store.reviews(9), [{
      aid: 9, mode: "arena", modes: ["arena", "regular"], cycleId: "persistent", seasonalCycleId: null, reportCount: 2, lastReportedAt: 10, yesCount: 0, noCount: 0,
    }]);
  });

  test(`${name}: modes are sorted deterministically regardless of insert order`, async () => {
    const store = makeStore();
    await store.report({ userSub: "google-a", aid: 11, mode: "arena", cycleId: "persistent", createdAt: 10 });
    await store.report({ userSub: "google-b", aid: 11, mode: "regular", cycleId: "persistent", createdAt: 11 });
    await store.report({ userSub: "google-c", aid: 12, mode: "regular", cycleId: "persistent", createdAt: 10 });
    await store.report({ userSub: "google-d", aid: 12, mode: "arena", cycleId: "persistent", createdAt: 11 });
    assert.deepEqual((await store.reviews(11))[0].modes, ["arena", "regular"]);
    assert.deepEqual((await store.reviews(12))[0].modes, ["arena", "regular"]);
  });

  test(`${name}: the admin accounts listing needs the unfiltered form`, async () => {
    const store = makeStore();
    await store.report({ userSub: "google-a", aid: 31, mode: "regular", cycleId: "persistent", createdAt: 1 });
    await store.report({ userSub: "google-b", aid: 32, mode: "arena", cycleId: "persistent", createdAt: 2 });
    assert.deepEqual((await store.reviews()).map(({ aid }) => aid), [32, 31]);
    assert.deepEqual((await store.reviews(32)).map(({ aid }) => aid), [32]);
  });

  test(`${name}: tied candidates are ordered by AID, not by an unspecified tie`, async () => {
    // Every account shares a report count and a created_at millisecond, so
    // (report_count, last_reported_at) is not a unique key and ORDER BY feeds a
    // temp B-tree sorter with an unspecified tie order. LIMIT would then cut from
    // a row set that is not defined by the data.
    const build = async (aids: readonly number[]) => {
      const store = makeStore();
      for (const aid of aids) {
        await store.report({ userSub: `google-${aid}`, aid, mode: "regular", cycleId: "persistent", createdAt: 1_000 });
      }
      return store;
    };
    for (const order of [[1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1], [4, 1, 6, 2, 5, 3]]) {
      const store = await build(order);
      assert.deepEqual((await store.candidates("helper-a", 3)).map((candidate) => candidate.aid), [1, 2, 3]);
      assert.deepEqual((await store.reviews()).map((review) => review.aid), [1, 2, 3, 4, 5, 6]);
    }
  });

  test(`${name}: seasonal cycle survives when seasonal is not the latest report`, async () => {
    const store = makeStore();
    await store.report({ userSub: "google-a", aid: 21, mode: "seasonal", cycleId: "cycleX", createdAt: 10 });
    await store.report({ userSub: "google-b", aid: 21, mode: "regular", cycleId: "persistent", createdAt: 20 });
    assert.deepEqual(await store.reviews(21), [{
      aid: 21, mode: "regular", modes: ["regular", "seasonal"], cycleId: "persistent", seasonalCycleId: "cycleX",
      reportCount: 2, lastReportedAt: 20, yesCount: 0, noCount: 0,
    }]);
  });
}

test("community routes never reference the destructive ban operation", async () => {
  const { readFileSync } = await import("node:fs");
  const paths = [
    "app/api/community-reports/route.ts",
    "app/api/community/ban-reviews/claim/route.ts",
    "app/api/community/ban-reviews/vote/route.ts",
    "app/api/operator/community-reviews/route.ts",
  ];
  const operatorSource = readFileSync("app/api/operator/community-reviews/route.ts", "utf8");
  const reportSource = readFileSync("app/api/community-reports/route.ts", "utf8");
  assert.equal(operatorSource.includes("user_" + "sub"), false);
  assert.equal(operatorSource.includes("helper_" + "id"), false);
  assert.equal(operatorSource.includes("reportCount"), true);
  assert.match(operatorSource, /aid === undefined[\s\S]*store\.reviews\(/);
  assert.match(reportSource, /input\.mode === "regular"[\s\S]*getProgressionStore\("regular"\)[\s\S]*store\.latest\(input\.aid\)/);
  for (const path of paths) {
    const source = readFileSync(path, "utf8");
    assert.equal(source.includes("confirm" + "Banned"), false, path);
    assert.equal(source.includes("ban-" + "db"), false, path);
  }
});

test("both halves of the community report endpoint are rate limited", async () => {
  const { readFileSync } = await import("node:fs");
  const source = readFileSync("app/api/community-reports/route.ts", "utf8");
  const getAt = source.indexOf("export async function GET");
  const postAt = source.indexOf("export async function POST");
  // A missing marker yields -1, and slicing from it hands the assertions below an
  // empty or misplaced chunk. Name the breakage instead of reporting a mismatch.
  assert.ok(getAt >= 0, "community report route no longer declares an exported GET");
  assert.ok(postAt > getAt, "community report route no longer declares an exported POST after GET");
  const get = source.slice(getAt, postAt);
  const post = source.slice(postAt);

  // The read half is unauthenticated and fires on every profile view. The cap is
  // pinned rather than matched as a number: 60/min is deliberately looser than the
  // 10/min /api/player/profile already charges that same view on the same IP, so a
  // wildcard here let the read half go back to effectively unmetered.
  assert.match(get, /getRateLimitHeaders\(getClientIp\(request\), \{ bucket: "community-reports-read", max: 60 \}\)/);
  assert.match(get, /!allowed\) return response\(\{ error: "Rate limit exceeded" \}, 429/);
  // A limiter below the store read still returns 429, but only after paying for
  // the count, so the order is part of the bound.
  const limiterAt = get.indexOf("getRateLimitHeaders(getClientIp(request)");
  const storeReadAt = get.indexOf("getCommunityReportsStore()");
  assert.ok(limiterAt >= 0 && storeReadAt > limiterAt, "the read limiter must run before the community reports store read");
  // A separate bucket so browsing cannot eat the report budget.
  assert.equal(get.includes('bucket: "community-reports"'), false);
  assert.match(post, /bucket: "community-reports"/);
});

test("the store opener waits for the write lock and drops the handle when init fails", async () => {
  const { mkdtempSync, writeFileSync, rmSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const directory = mkdtempSync(join(tmpdir(), "community-reports-init-"));
  const reportsPath = join(directory, "community-reports.db");
  const previousPath = process.env.REPORTS_SQLITE_PATH;
  process.env.REPORTS_SQLITE_PATH = reportsPath;

  // The opener is a singleton with no reset, so both cases live in one test and
  // the failing one has to run first: once a handle is cached the open path is
  // never taken again.
  const close = DatabaseSync.prototype.close;
  const exec = DatabaseSync.prototype.exec;
  const closed: DatabaseSync[] = [];
  const opened: DatabaseSync[] = [];
  DatabaseSync.prototype.close = function (this: DatabaseSync) {
    closed.push(this);
    return close.call(this);
  };
  DatabaseSync.prototype.exec = function (this: DatabaseSync, sql: string) {
    if (!opened.includes(this)) opened.push(this);
    return exec.call(this, sql);
  };
  const warn = console.warn;
  console.warn = () => {};
  try {
    // Not a SQLite database. The constructor opens lazily, so the handle exists
    // and only the schema exec fails, which is the path that must close it.
    writeFileSync(reportsPath, "this is not a sqlite database");
    assert.equal(await getCommunityReportsStore(), null, "a failed schema init reports unavailable");
    assert.equal(closed.length, 1, "the handle opened before the failed schema exec must be closed");
    assert.equal(closed[0], opened[0], "the closed handle is the one that failed, not a later open");
  } finally {
    DatabaseSync.prototype.close = close;
    DatabaseSync.prototype.exec = exec;
    console.warn = warn;
    if (previousPath === undefined) delete process.env.REPORTS_SQLITE_PATH;
    else process.env.REPORTS_SQLITE_PATH = previousPath;
    // A failed initialization closes the handle, as asserted above.
    try { rmSync(directory, { recursive: true, force: true }); } catch { /* Windows live handles must not mask a failed assertion. */ }
  }
});

test("the store opener sets a busy timeout before running the schema", async () => {
  const { mkdtempSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const directory = mkdtempSync(join(tmpdir(), "community-reports-pragma-"));
  const previousPath = process.env.REPORTS_SQLITE_PATH;
  process.env.REPORTS_SQLITE_PATH = join(directory, "community-reports.db");

  const exec = DatabaseSync.prototype.exec;
  const opened: DatabaseSync[] = [];
  const beforeSchema: number[] = [];
  DatabaseSync.prototype.exec = function (this: DatabaseSync, sql: string) {
    if (!opened.includes(this)) opened.push(this);
    if (/\bCREATE\s+TABLE\b/i.test(sql)) {
      beforeSchema.push(Number((this.prepare("PRAGMA busy_timeout").get() as { timeout: number }).timeout));
    }
    return exec.call(this, sql);
  };
  try {
    const store = await getCommunityReportsStore();
    assert.ok(store, "the store opens against a fresh file");
    assert.equal(opened.length, 1, "the opener opened the database once");
    assert.ok(beforeSchema.length > 0, "the schema was executed");
    assert.ok(beforeSchema.every(timeout => timeout === 5000),
      "the busy timeout must already be set when schema creation begins");
    // It must remain set after initialization too.
    assert.equal(
      Number((opened[0].prepare("PRAGMA busy_timeout").get() as { timeout: number }).timeout),
      5000,
      "the handle waits for the write lock instead of failing on the first CREATE",
    );
  } finally {
    DatabaseSync.prototype.exec = exec;
    if (previousPath === undefined) delete process.env.REPORTS_SQLITE_PATH;
    else process.env.REPORTS_SQLITE_PATH = previousPath;
  }
});

test("both review queries pin their tie order with the unique AID key", async () => {
  const { readFileSync } = await import("node:fs");
  const source = readFileSync("lib/community-reports-db.ts", "utf8");
  // The behavioural test above documents the contract but passes on SQLite even
  // without the tiebreak, because this build happens to break ties in group-by
  // (aid) order. These assertions are what actually guard the fix.
  assert.equal(
    (source.match(/ORDER BY report_count DESC, last_reported_at DESC, r\.aid ASC/g) ?? []).length, 2,
    "both CANDIDATES_SQL and reviewsSql need the unique AID tiebreak",
  );
  assert.equal(source.includes("ORDER BY report_count DESC, last_reported_at DESC\n"), false);
});
