import assert from "node:assert/strict";
import { existsSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";
import { SignJWT } from "jose";
import { createAxisLeagueStore } from "../lib/admin/axis-league-db.ts";
import { isValidMutationOrigin } from "../lib/admin/origin.ts";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

const secret = "local signed session test for AXIS editor role";
const origin = "https://tarkovstats.ru";
async function cookie(sub) {
  return "session=" + await new SignJWT({ sub, name: "Fixture", email: "fixture@example.test" })
    .setProtectedHeader({ alg: "HS256" }).setIssuedAt().setExpirationTime("1h")
    .sign(new TextEncoder().encode(secret));
}
async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "native-axis-editors-")), path = join(dir, "axis.db");
  let db, server;
  t.after(async () => {
    try { await server?.stop(); }
    finally { try { db?.close(); } finally { removeClosedFixture(t, dir); } }
  });
  server = await startRustBackend({
    PATH: "", ADMIN_ANALYTICS_SQLITE_PATH: path, SQLITE_PATH: join(dir, "players.db"),
    PROGRESSION_SQLITE_PATH: join(dir, "progression.db"), NODE_ENV: "production",
    AUTH_SECRET: secret, ADMIN_GOOGLE_SUB: "site-admin", PUBLIC_BASE_URL: origin,
  });
  const url = server.base + "/api/admin/axis-league/editors";
  const request = async ({ body, auth, override } = {}) => {
    const headers = { origin, "content-type": "application/json", ...override };
    if (auth) headers.cookie = auth;
    const answer = await fetch(url, { method: body === undefined ? "GET" : "POST", headers,
      body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
      signal: AbortSignal.timeout(6000),
    });
    assert.equal(answer.headers.get("cache-control"), "no-store");
    assert.equal(answer.headers.get("x-robots-tag"), "noindex");
    assert.equal(answer.headers.get("referrer-policy"), "no-referrer");
    return { status: answer.status, data: await answer.json() };
  };
  return { path, db: () => (db ??= new DatabaseSync(path)), request, admin: await cookie("site-admin") };
}
test("native private role listing and changes match TypeScript, preserve old editors and respect account metadata", async t => {
  const f = await fixture(t), db = f.db(), old = createAxisLeagueStore(db), shadow = new DatabaseSync(":memory:");
  t.after(() => shadow.close());
  const oracle = createAxisLeagueStore(shadow);
  for (const storage of [db, shadow]) {
    const maint = createAxisLeagueStore(storage);
    maint.rememberGoogleAccount("legacy", "Legacy display");
    maint.rememberGoogleAccount("player1", "Fixture Player");
    storage.prepare("INSERT INTO axis_kda_editors (google_sub) VALUES(?)").run("legacy");
  }
  async function check(body) {
    if (body && "role" in body) oracle.setAxisRole(body.subject, body.enabled ? body.role : null);
    else if (body) oracle.setKdaEditor(body.subject, body.enabled);
    const answer = await f.request({ body, auth: f.admin });
    assert.equal(answer.status, 200);
    const editors = oracle.listAxisRoles();
    assert.deepEqual(answer.data, JSON.parse(JSON.stringify(body ? { ok: true, editors } : { editors })));
    assert.deepEqual(old.listAxisRoles(), editors);
  }
  await check();
  await check({ subject: "player1", enabled: true, role: "player" });
  await check({ subject: "player1", enabled: true, role: "moderator" });
  await check({ subject: "player1", enabled: true, role: "player" });
  await check({ subject: "player1", enabled: false, role: null });
  await check({ subject: "legacy", enabled: false });
  await check({ subject: "legacy", enabled: true });
  assert.equal(old.isKdaEditor("legacy"), true);
});
test("private editor endpoints fail closed and the role and legacy mirror roll back together", async t => {
  const f = await fixture(t);
  const mutate = (body, auth = f.admin, override) => f.request({ auth, body, override });
  assert.deepEqual(await f.request(), { status: 401, data: { error: "admin_access_denied" } });
  assert.equal((await f.request({ auth: f.admin })).status, 503);
  assert.equal(existsSync(f.path), false);
  const sql = f.db(), old = createAxisLeagueStore(sql);
  old.setAxisRole("moderator", "moderator");
  const moderator = await cookie("moderator");
  assert.equal((await f.request({ auth: moderator })).status, 403);
  const body = { subject: "valid-subject", enabled: true, role: "moderator" };
  assert.equal((await mutate(body, moderator)).status, 403);
  assert.equal((await mutate(body, f.admin, { origin: "https://unsupported.test" })).status, 403);
  assert.equal((await mutate(body, f.admin, { "content-type": "text/plain" })).status, 415);
  for (const bad of [null, {}, "{malformed", { ...body, role: "owner" }, { ...body, role: null },
    { ...body, subject: "bad subject" }, { ...body, enabled: 1 }, " ".repeat(6000)]) {
    assert.equal((await mutate(bad)).status, 400, JSON.stringify(bad));
  }
  sql.exec("CREATE TRIGGER reject_fixture_editor BEFORE INSERT ON axis_kda_editors WHEN NEW.google_sub='valid-subject' BEGIN SELECT RAISE(ABORT,'fixture failure'); END");
  assert.equal((await mutate(body)).status, 503);
  assert.equal(old.readAxisRole("valid-subject"), null);
  sql.exec("DROP TRIGGER reject_fixture_editor");
  assert.equal((await mutate(body)).status, 200);
  assert.equal(old.readAxisRole("valid-subject"), "moderator");
});

test("AXIS editor mutations accept same-origin on all four served hosts and no adjacent host", async t => {
  const f = await fixture(t);
  const old = createAxisLeagueStore(f.db());
  for (const [i, host] of ["tarkovstats.ru", "www.tarkovstats.ru", "tarkovstats.online", "www.tarkovstats.online"].entries()) {
    const origin = "https://" + host;
    assert.ok(isValidMutationOrigin(new Request("http://legacy.local/api/admin/axis-league/editors", {
      headers: { origin, "x-forwarded-host": host, "x-forwarded-proto": "https" },
    })), "legacy same-origin " + host);
    const subject = "fixture-known-" + i;
    const body = { subject, enabled: true, role: "player" };
    assert.equal((await f.request({ body, auth: f.admin, override: { origin } })).status, 200, host);
    assert.equal(old.readAxisRole(subject), "player", host);
  }
  for (const origin of ["http://www.tarkovstats.ru", "https://www.tarkovstats.ru:444", "https://unrelated.example.test"]) {
    const body = { subject: "not-saved", enabled: true, role: "player" };
    assert.equal((await f.request({ body, auth: f.admin, override: { origin, "x-forwarded-host": "www.tarkovstats.ru" } })).status, 403, origin);
    assert.equal(old.readAxisRole("not-saved"), null, origin);
  }
});
