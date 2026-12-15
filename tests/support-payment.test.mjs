import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import sharp from "sharp";

const mock = (source) => ({ shortCircuit: true, url: "data:text/javascript," + encodeURIComponent(source) });

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return mock("export const NextResponse = Response;");
    if (specifier === "server-only") return mock("");
    if (specifier === "@/lib/auth/session") return mock("export async function getSession() { return globalThis.supportPaymentUser ?? null; }");
    if (specifier === "@/lib/admin/support-db") return mock("export async function getSupportStore() { return globalThis.supportPaymentStore ?? null; }");
    if (specifier.startsWith("@/")) {
      return { shortCircuit: true, url: pathToFileURL(resolve(`${specifier.slice(2)}.ts`)).href };
    }
    try {
      return nextResolve(specifier, context);
    } catch (error) {
      if (specifier.startsWith(".") && !/\.[cm]?[jt]s$/.test(specifier)) return nextResolve(`${specifier}.ts`, context);
      throw error;
    }
  },
});

const { createSupportStore, normalizeHref } = await import("../lib/admin/support-db.ts");
const { normalizeSupportQr } = await import("../lib/support-payment-image.ts");
const { DEFAULT_SUPPORT_PAYMENT } = await import("../lib/support-payment.ts");
const { GET: publicPaymentGet } = await import("../app/api/support/payment/route.ts");
const { GET: publicQrGet } = await import("../app/api/support/qr/route.ts");
const { POST: adminPaymentPost } = await import("../app/api/admin/support-payment/route.ts");

process.env.ADMIN_GOOGLE_SUB = "main-admin";

function setup(t) {
  const db = new DatabaseSync(":memory:");
  t.after(() => db.close());
  const store = createSupportStore(db);
  globalThis.supportPaymentStore = store;
  globalThis.supportPaymentUser = null;
  return { db, store };
}

function adminRequest(body, url = "http://localhost/api/admin/support-payment") {
  return new Request(url, {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: "http://localhost" },
    body: JSON.stringify(body),
  });
}

async function pngBase64() {
  const buffer = await sharp({
    create: { width: 32, height: 32, channels: 3, background: "#ffffff" },
  }).png().toBuffer();
  return buffer.toString("base64");
}

test("payment details are seeded once, then edits and deletions persist", (t) => {
  const { db, store } = setup(t);
  const initial = store.getPaymentConfig();
  assert.deepEqual(initial.donations.map((item) => item.name), ["DonatePay", "DonationAlerts"]);
  assert.equal(initial.bank.number, DEFAULT_SUPPORT_PAYMENT.bank.number);
  assert.equal(initial.crypto.length, 4);
  assert.equal(initial.crypto[0].qrSrc, "/support/qr/usdt-ton.png");
  assert.deepEqual(initial.sections, { donations: true, bank: true, crypto: true });

  store.deleteDonation(initial.donations[0].id);
  const added = store.createDonation({ name: "  New service  ", href: " https://example.com/donate " });
  assert.deepEqual(added.donations.map((item) => item.name), ["DonationAlerts", "New service"], "a deleted default must not come back and names are trimmed");

  const bank = store.updateBankCard({ number: " 1234 5678 ", details: " Bank · Name " });
  assert.deepEqual(bank.bank, { number: "1234 5678", details: "Bank · Name" });

  const updated = store.updateCrypto(initial.crypto[0].id, { network: "TRC20", address: "TNEW" });
  assert.equal(updated.crypto[0].network, "TRC20");
  assert.equal(updated.crypto[0].address, "TNEW");

  // Reopening the same database must not reseed the deleted default.
  const reopened = createSupportStore(db);
  assert.deepEqual(
    reopened.getPaymentConfig().donations.map((item) => item.name),
    ["DonationAlerts", "New service"],
    "the seed marker must survive a restart"
  );
});

test("payment sections can be hidden without deleting their data", (t) => {
  const { db, store } = setup(t);
  const bank = store.getPaymentConfig().bank;
  const hidden = store.setSectionVisible("bank", false);
  assert.deepEqual(hidden.sections, { donations: true, bank: false, crypto: true });
  assert.deepEqual(hidden.bank, bank, "hiding a section must keep its details");

  const reopened = createSupportStore(db);
  assert.equal(reopened.getPaymentConfig().sections.bank, false, "the hidden section must survive a restart");
  assert.equal(reopened.setSectionVisible("bank", true).sections.bank, true);
  assert.throws(() => store.setSectionVisible("other", false), /invalid section/);
});

test("payment links and required fields are validated in the store", (t) => {
  const { store } = setup(t);
  assert.equal(normalizeHref("https://example.com/donate"), "https://example.com/donate");
  assert.throws(() => store.createDonation({ name: "Bad", href: "javascript:alert(1)" }), /invalid link|must be/);
  assert.throws(() => store.createDonation({ name: "  ", href: "https://example.com" }), /name is required/);
  assert.throws(() => store.updateBankCard({ number: "" }), /card number is required/);
  assert.throws(() => store.createCrypto({ asset: "", network: "TON", address: "x" }), /asset is required/);
  assert.throws(() => store.createCrypto({ asset: "USDT", network: "", address: "x" }), /network is required/);
  assert.throws(() => store.createCrypto({ asset: "USDT", network: "TON", address: "x".repeat(201) }), /too long/);

  const afterRejected = store.getPaymentConfig();
  assert.equal(afterRejected.donations.length, 2, "a rejected mutation must not write a row");
});

test("a QR upload is normalized, served with a revision URL, and removable", async (t) => {
  const { store } = setup(t);
  const created = store.createCrypto({ asset: "USDT", network: "TRC20", address: "TWallet" });
  const method = created.crypto.at(-1);
  assert.equal(method.qrSrc, null, "a custom method starts without a QR image");

  const qr = await normalizeSupportQr(await pngBase64());
  assert.equal(qr.mime, "image/webp");
  assert.match(qr.revision, /^[a-f0-9]{64}$/);
  const withQr = store.updateCrypto(method.id, { qr });
  const saved = withQr.crypto.find((item) => item.id === method.id);
  assert.equal(saved.qrSrc, `/api/support/qr?id=${method.id}&v=${qr.revision}`);

  const read = store.readCryptoQr(method.id);
  assert.equal(read.mime, qr.mime);
  assert.equal(read.revision, qr.revision);
  assert.ok(read.data.byteLength > 0);

  const removed = store.updateCrypto(method.id, { qr: null });
  assert.equal(removed.crypto.find((item) => item.id === method.id).qrSrc, null);
  assert.equal(store.readCryptoQr(method.id), null);
});

test("only the main admin may write payment details; AXIS roles are not accepted", async (t) => {
  setup(t);
  globalThis.supportPaymentUser = null;
  assert.equal((await adminPaymentPost(adminRequest({ action: "create_donation", name: "X", href: "https://example.com" }))).status, 401);

  // An AXIS editor is a signed-in non-admin as far as this route is concerned.
  globalThis.supportPaymentUser = { sub: "axis-editor", email: "axis@example.test", name: "AXIS", picture: "" };
  assert.equal((await adminPaymentPost(adminRequest({ action: "create_donation", name: "X", href: "https://example.com" }))).status, 403);

  globalThis.supportPaymentUser = { sub: "main-admin", email: "admin@example.test", name: "Admin", picture: "" };
  const created = await adminPaymentPost(adminRequest({ action: "create_donation", name: "Boosty", href: "https://boosty.to/example" }));
  assert.equal(created.status, 200);
  const createdBody = await created.json();
  assert.equal(createdBody.ok, true);
  assert.equal(createdBody.config.donations.at(-1).name, "Boosty");

  const bank = await adminPaymentPost(adminRequest({ action: "update_bank", number: "2200 0000 0000 0000", details: "T-Bank" }));
  assert.equal(bank.status, 200);
  assert.equal((await bank.json()).config.bank.number, "2200 0000 0000 0000");

  const hidden = await adminPaymentPost(adminRequest({ action: "set_section_visibility", section: "bank", visible: false }));
  assert.equal(hidden.status, 200);
  assert.equal((await hidden.json()).config.sections.bank, false);
  assert.equal((await adminPaymentPost(adminRequest({ action: "set_section_visibility", section: "other", visible: false }))).status, 400);

  const crypto = await adminPaymentPost(adminRequest({
    action: "create_crypto",
    asset: "USDT",
    network: "TRC20",
    address: "TWallet",
    qr: await pngBase64(),
  }));
  assert.equal(crypto.status, 200);
  const cryptoConfig = (await crypto.json()).config;
  const method = cryptoConfig.crypto.at(-1);
  assert.match(method.qrSrc, /^\/api\/support\/qr\?id=\d+&v=[a-f0-9]{64}$/);

  const publicBody = await (await publicPaymentGet()).json();
  assert.equal(publicBody.donations.at(-1).name, "Boosty");
  assert.equal(publicBody.bank.details, "T-Bank");
  assert.equal(publicBody.sections.bank, false);
  assert.equal(publicBody.crypto.at(-1).address, "TWallet");

  const qrResponse = await publicQrGet(new Request(`http://localhost${method.qrSrc}`));
  assert.equal(qrResponse.status, 200);
  assert.equal(qrResponse.headers.get("content-type"), "image/webp");
  assert.equal(qrResponse.headers.get("cache-control"), "public, max-age=31536000, immutable");
  assert.ok((await qrResponse.arrayBuffer()).byteLength > 0);

  const deleted = await adminPaymentPost(adminRequest({ action: "delete_crypto", id: method.id }));
  assert.equal(deleted.status, 200);
  assert.equal((await deleted.json()).config.crypto.some((item) => item.id === method.id), false);
  assert.equal((await publicQrGet(new Request(`http://localhost${method.qrSrc}`))).status, 404);
});

test("the public payment route falls back to shipped defaults without storage", async (t) => {
  t.after(() => { globalThis.supportPaymentStore = null; });
  globalThis.supportPaymentStore = null;
  const body = await (await publicPaymentGet()).json();
  assert.deepEqual(body, DEFAULT_SUPPORT_PAYMENT);
  assert.equal((await publicPaymentGet()).headers.get("cache-control"), "public, max-age=15, s-maxage=30");
});

test("the support page gates the inline editor on the exact admin subject", async () => {
  const [page, supportPage, editor, route, dictionary, styles] = await Promise.all([
    readFile("app/support/page.tsx", "utf8"),
    readFile("components/SupportPage.tsx", "utf8"),
    readFile("components/SupportPaymentEditor.tsx", "utf8"),
    readFile("app/api/admin/support-payment/route.ts", "utf8"),
    readFile("lib/i18n/messages.json", "utf8"),
    readFile("app/globals.css", "utf8"),
  ]);
  assert.match(page, /getAdminSession\(\)/);
  assert.match(page, /<SupportPage isAdmin=\{Boolean\(admin\)\}/);
  assert.match(supportPage, /<SupportPaymentEditor isAdmin=\{isAdmin\}/);
  assert.match(editor, /fetch\(PUBLIC_ENDPOINT/);
  assert.match(editor, /const PUBLIC_ENDPOINT = "\/api\/support\/payment"/);
  assert.match(editor, /const ADMIN_ENDPOINT = "\/api\/admin\/support-payment"/);
  assert.match(editor, /method: "POST"/);
  assert.match(editor, /"Content-Type": "application\/json"/);
  for (const action of ["create_donation", "update_donation", "delete_donation", "update_bank", "set_section_visibility", "create_crypto", "update_crypto", "delete_crypto"]) {
    assert.match(route, new RegExp(`"${action}"`));
    assert.match(editor, new RegExp(action));
  }
  assert.match(route, /rejectInvalidAdminMutation\(request\)/);
  assert.match(route, /export const runtime = "nodejs"/);
  assert.doesNotMatch(route, /axis-access|requireAxis/);
  for (const key of ["support.edit.title", "support.edit.start", "support.edit.cardNumber", "support.edit.qrUpload", "support.edit.deleteDonation", "support.edit.hideSection", "support.edit.showSection", "support.edit.sectionHidden"]) {
    const matches = dictionary.match(new RegExp(`"${key}":`, "g")) ?? [];
    assert.equal(matches.length, 2, `${key} must exist in both dictionaries`);
  }
  assert.match(styles, /\.support-editor-bar/);
  assert.match(styles, /\.support-editor-section-head/);
  assert.match(styles, /\.support-editor-qr__preview/);
});

test("Axum serves public payment settings and exact QR revisions without Node", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  const { mkdtempSync, existsSync, unlinkSync, writeFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { removeClosedFixture } = await import("./fixtures/remove-closed-fixture.mjs");
  const dir = mkdtempSync(join(tmpdir(), "rust-support-payment-"));
  const file = join(dir, "pending.db");
  let rust;
  let db;
  t.after(async () => {
    try { await rust?.stop(); }
    finally {
      try { db?.close(); }
      finally { globalThis.supportPaymentStore = null; }
    }
    removeClosedFixture(t, dir);
  });
  rust = await startRustBackend({ ADMIN_ANALYTICS_SQLITE_PATH: file });
  const requestPayment = () => fetch(rust.base + "/api/support/payment", { signal: AbortSignal.timeout(5000) });
  const assertUnavailable = async () => {
    const response = await requestPayment();
    assert.equal(response.status, 503);
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.deepEqual(await response.json(), { error: "Support payment information is unavailable" });
  };
  await assertUnavailable();
  assert.equal(existsSync(file), false, "Rust should not seed or create a missing support database");
  writeFileSync(file, "not a SQLite database: synthetic fixture");
  await assertUnavailable();
  unlinkSync(file);
  db = new DatabaseSync(file);
  const schema = await readFile(new URL("../rust/backend/src/donation_payment/edit.sql", import.meta.url), "utf8");
  db.exec("CREATE TABLE support_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL)");
  await assertUnavailable();
  db.exec(schema);
  db.exec("DROP TABLE support_bank_card");
  await assertUnavailable();
  db.exec("CREATE TABLE support_bank_card (id INTEGER PRIMARY KEY)");
  await assertUnavailable();
  db.exec("DROP TABLE support_bank_card; CREATE VIEW support_bank_card AS SELECT 1 AS id, '' AS number, '' AS details");
  await assertUnavailable();
  db.exec("DROP VIEW support_bank_card");
  db.exec(schema);
  const doc = await requestPayment();
  assert.equal(doc.status, 200);
  assert.equal(doc.headers.get("cache-control"), "public, max-age=15, s-maxage=30");
  assert.deepEqual(Object.keys(await doc.json()).sort(), ["bank", "crypto", "donations", "sections"]);
  assert.equal(db.prepare("SELECT COUNT(*) AS n FROM support_settings").get().n, 0, "reads must not seed a valid virgin store");
  db.exec("BEGIN EXCLUSIVE");
  try { await assertUnavailable(); }
  finally { db.exec("ROLLBACK"); }
  assert.equal((await requestPayment()).status, 200, "a released lock must not leave an unavailable classification cached");
  const store = createSupportStore(db);
  globalThis.supportPaymentStore = store;
  const first = store.getPaymentConfig().donations[0];
  store.deleteDonation(first.id);
  store.createDonation({ name: "Synthetic support", href: "https://example.invalid/support" });
  store.updateBankCard({ number: "0000 0000 0000 0000", details: "Synthetic details" });
  store.setSectionVisible("crypto", false);
  const image = await normalizeSupportQr(await pngBase64());
  const row = store.createCrypto({ asset: "TEST", network: "Fixture", address: "FakeDestination", qr: image });
  const current = store.getPaymentConfig().crypto.at(-1);
  assert.ok(current.qrSrc.startsWith("/api/support/qr?"));
  assert.ok(row);
  const version = db.prepare("PRAGMA data_version").get().data_version;
  const actual = await fetch(rust.base + "/api/support/payment");
  const expected = await publicPaymentGet();
  assert.equal(actual.headers.get("cache-control"), expected.headers.get("cache-control"));
  assert.deepEqual(await actual.json(), await expected.json());
  assert.equal(db.prepare("PRAGMA data_version").get().data_version, version);
  const oldUrl = new URL(current.qrSrc, rust.base);
  const get = await fetch(oldUrl);
  const reference = await publicQrGet(new Request(oldUrl));
  assert.equal(get.status, 200);
  for (const header of ["content-type", "content-length", "content-disposition", "cache-control", "x-content-type-options"]) {
    assert.equal(get.headers.get(header), reference.headers.get(header));
  }
  assert.deepEqual(new Uint8Array(await get.arrayBuffer()), new Uint8Array(await reference.arrayBuffer()));
  const head = await fetch(oldUrl, { method: "HEAD" });
  assert.equal(head.status, 200);
  assert.equal((await head.arrayBuffer()).byteLength, 0);
  const invalid = await fetch(rust.base + "/api/support/qr?id=1e20&v=" + "a".repeat(64));
  assert.equal(invalid.status, 400);
  assert.deepEqual(await invalid.json(), { error: "invalid_qr" });
  db.prepare("UPDATE support_crypto_methods SET qr_mime='text/html' WHERE id=?").run(current.id);
  assert.equal((await fetch(oldUrl)).status, 404);
  db.prepare("UPDATE support_crypto_methods SET qr_mime='image/webp', qr_revision=? WHERE id=?").run("a".repeat(64), current.id);
  assert.equal((await fetch(oldUrl)).status, 404, "Old revisions cannot cache newly uploaded bytes");
  for (const [path, status] of [["/api/support/payment/",308], ["/api/support/qr/",308]]) {
    assert.equal((await fetch(rust.base + path, { redirect: "manual" })).status, status);
  }
});
