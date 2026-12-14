import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAnalyticsStore } from "../lib/admin/analytics-db.ts";
import { parseCloudflareTraffic, CLOUDFLARE_TRAFFIC_QUERY } from "../lib/admin/cloudflare-analytics.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "only a fake admin traffic signing secret";
const testToken = "local-fixture-upstream-bearer";
async function cookie(subject) {
  const token = await new SignJWT({ sub: subject, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h")
    .sign(new TextEncoder().encode(secret));
  return "session=" + token;
}
function group(host, dimensions, count, visits, sampleInterval = 1) {
  return { count, sum: { visits }, avg: { sampleInterval }, dimensions: { requestHost: host, ...dimensions } };
}

const localProvider = { skip: process.env.RUST_TRAFFIC_HTTP_FIXTURE !== "1" && "debug binary and explicit HTTP fixture required" };

const data = {
  domains: [group("www.tarkovstats.ru:443", {}, 8, 5), group("tarkovstats.online", {}, "9", "6"),
    group("other.invalid", {}, 99, 99)],
  pages: [group("tarkovstats.ru", { requestPath: "/player/pvp/123" }, 7, 3),
    group("www.tarkovstats.ru", { requestPath: "/player/pve/999" }, 1, 1),
    group("tarkovstats.ru", { requestPath: "/admin/path" }, 900, 200),
    group("tarkovstats.ru", { requestPath: "/docs//about?foo=1234" }, 2, 1),
    group("tarkovstats.online", { requestPath: "/index" }, 9, 6)],
  countries: [group("tarkovstats.ru", { countryName: "Japan" }, 3, 1), group("tarkovstats.online", { countryName: "Taiwan" }, 2, 1)],
  devices: [group("tarkovstats.ru", { deviceType: " Mobile " }, 5, 3),
    group("tarkovstats.ru", { deviceType: "Console" }, 2, 1)],
  series: [
    group("tarkovstats.ru", { datetimeHour: "2026-07-02T18:00:00Z", requestPath: "/" }, 5, 4, 3),
    group("tarkovstats.online", { datetimeHour: "2026-07-02T17:00:00Z", requestPath: "/" }, 9, 6),
    group("tarkovstats.ru", { datetimeHour: "2026-07-02T18:00:00Z", requestPath: "/admin" }, 990, 44),
  ],
};

async function fixture(t, configured = true) {
  const dir = mkdtempSync(join(tmpdir(), "native-admin-traffic-"));
  const path = join(dir, "analytics.db");
  let db;
  let app;
  let behavior = "success";
  const seen = [];
  const mock = createServer(async (req, res) => {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    seen.push({ path: req.url, method: req.method, headers: req.headers, raw });
    if (behavior === "oversize") {
      res.writeHead(200);
      for (let i = 0; i < 10; i += 1) res.write(" ".repeat(1024 * 1024));
      res.end();
      return;
    }
    if (behavior === "redirect") {
      res.writeHead(302, { location: "/other" });
      res.end();
      return;
    }
    res.writeHead(behavior === "http_error" ? 502 : 200, { "content-type": "application/json" });
    if (behavior === "graphql_error") res.end(JSON.stringify({ errors: [{ message: "fixture refused" }] }));
    else if (behavior === "invalid_response") res.end("{}");
    else res.end(JSON.stringify({ data: { viewer: { accounts: [behavior === "invalid_groups" ? { domains: {} } : data] } } }));
  });
  t.after(async () => {
    try { await app?.stop(); } finally {
      try {
        mock.closeAllConnections();
        await new Promise((resolve) => mock.close(resolve));
      } finally {
        try { db?.close(); } finally { removeClosedFixture(t, dir); }
      }
    }
  });
  await new Promise((resolve, reject) => {
    mock.once("error", reject);
    mock.listen(0, "127.0.0.1", resolve);
  });
  app = await startRustBackend({
    PATH: "", RUST_COHORT_BIN: join(dir, "no-worker"),
    NODE_ENV: "production", ADMIN_GOOGLE_SUB: "traffic-admin", AUTH_SECRET: secret,
    ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progress.db"), PUBLIC_BASE_URL: "https://fixture.example.test",
    CLOUDFLARE_ACCOUNT_ID: configured ? "local-fixture-account" : "",
    CLOUDFLARE_ANALYTICS_API_TOKEN: configured ? testToken : "",
    RUST_TEST_TRAFFIC_FIXTURE_URL: `http://127.0.0.1:${mock.address().port}/client/v4/graphql`,
  });
  const get = async (query = "", credentials) => fetch(app.base + "/api/admin/traffic" + query, {
    ...(credentials ? { headers: { cookie: credentials } } : {}), signal: AbortSignal.timeout(14_000),
  });
  return { path, seen, get, logs: app.logs, use: (next) => { behavior = next; },
    open: () => (db ??= new DatabaseSync(path)) };
}

test("Axum traffic joins real Cloudflare and SQLite contracts with the legacy filters and privacy", localProvider, async (t) => {
  const f = await fixture(t);
  const token = await cookie("traffic-admin");
  for (const [input, creds, status] of [["", undefined, 401], ["", await cookie("non-admin"), 403],
    ["?period=60d", token, 400], ["?domain=untrusted.invalid", token, 400]]) {
    const answer = await f.get(input, creds);
    assert.equal(answer.status, status);
    assert.equal(answer.headers.get("cache-control"), "no-store");
    assert.equal(answer.headers.get("x-robots-tag"), "noindex");
  }
  assert.equal(f.seen.length, 0);
  assert.equal(existsSync(f.path), false);
  const db = f.open();
  const store = createAnalyticsStore(db);
  const now = Date.now();
  db.prepare("INSERT INTO auth_activity_daily VALUES(?,?,?,?)")
    .run(new Date(now - 10_000).toISOString().slice(0, 10), "fictional-subject-hash", 2, 1);
  const view = db.prepare("INSERT INTO page_views (occurred_at,host,path,visitor_id,referrer_host) VALUES(?,?,'/',?,NULL)");
  for (const [ms, host, visitor] of [
    [now - 5_000, "tarkovstats.ru", "visitor-one"], [now - 3_600_000, "tarkovstats.ru", "visitor-one"],
    [now - 10 * 86_400_000, "tarkovstats.ru", "visitor-one"], [now - 9500, "tarkovstats.online", "visitor-one"],
    [now - 15000, "tarkovstats.online", "visitor-two"],
  ]) view.run(ms, host, visitor);
  for (const [period, domain] of [["7d", "all"], ["15m", "tarkovstats.ru"], ["30d", "tarkovstats.online"]]) {
    const response = await f.get(`?period=${period}&domain=${domain}`, token);
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("cache-control"), "no-store");
    const result = await response.json();
    const to = Date.parse(result.to);
    const { engagement, auth, audience, ...cloud } = result;
    assert.deepEqual(cloud, parseCloudflareTraffic(data, domain, Date.parse(result.from), to));
    assert.deepEqual(auth, store.authSummary(period, to));
    assert.deepEqual(audience, store.audienceSummary(period, domain, to));
    assert.deepEqual(engagement, period === "30d" ? null : store.visitorEngagement(period, domain, to));
    const last = f.seen.at(-1);
    assert.equal(last.method, "POST");
    assert.equal(last.path, "/client/v4/graphql");
    assert.equal(last.headers.authorization, "Bearer " + testToken);
    const sent = JSON.parse(last.raw);
    assert.equal(sent.query.trim(), CLOUDFLARE_TRAFFIC_QUERY.trim());
    assert.equal(sent.variables.accountTag, "local-fixture-account");
    assert.deepEqual(sent.variables.filter.AND[0], { datetime_geq: result.from, datetime_leq: result.to, bot: 0 });
    assert.equal(sent.variables.filter.AND[1].OR.length, 4);
  }
  assert.doesNotMatch(f.logs(), new RegExp(testToken));
});

test("traffic retains either available source, rejects redirects, and bounds the upstream body", localProvider, async (t) => {
  const f = await fixture(t);
  const token = await cookie("traffic-admin");
  const initial = await (await f.get("", token)).json();
  assert.equal(initial.available, true);
  assert.deepEqual([initial.engagement, initial.audience, initial.auth], [null, null, null]);
  assert.equal(existsSync(f.path), false);
  const db = f.open();
  const analytics = createAnalyticsStore(db);
  for (const [mode, reason] of [["invalid_response", "invalid_response"], ["graphql_error", "upstream_error"],
    ["http_error", "upstream_error"], ["invalid_groups", "upstream_error"], ["redirect", "upstream_error"], ["oversize", "upstream_error"]]) {
    f.use(mode);
    const response = await f.get("", token);
    const value = await response.json();
    assert.equal(value.available, false);
    assert.equal(value.reason, reason);
    assert.deepEqual(value.auth, analytics.authSummary("7d", Date.parse(value.to)));
    assert.equal(value.pageviews, 0);
  }
  assert.equal(f.seen.length, 7);
  assert.ok(f.seen.every((event) => event.path === "/client/v4/graphql"));
  const off = await fixture(t, false);
  const empty = await (await off.get("", token)).json();
  assert.equal(empty.reason, "not_configured");
  assert.equal(off.seen.length, 0);
});

// Also runs with the optimized binary shipped by CI; no network settings.
test("release-compatible admin traffic reads SQLite without upstream credentials", async (t) => {
  const f = await fixture(t, false);
  const admin = await cookie("traffic-admin");
  const guest = await f.get("");
  assert.equal(guest.status, 401);
  assert.equal(existsSync(f.path), false);
  const db = f.open();
  const analytics = createAnalyticsStore(db);
  const answer = await f.get("?period=90d", admin);
  assert.equal(answer.status, 200);
  const body = await answer.json();
  assert.equal(body.reason, "not_configured");
  assert.equal(body.engagement, null);
  assert.deepEqual(body.auth, analytics.authSummary("90d", Date.parse(body.to)));
  assert.deepEqual(body.audience, analytics.audienceSummary("90d", "all", Date.parse(body.to)));
  assert.equal(f.seen.length, 0);
});
