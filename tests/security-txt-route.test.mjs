import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import test from "node:test";

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "next/server") return nextResolve("next/server.js", context);
    return nextResolve(specifier, context);
  },
});

const { GET } = await import("../app/api/security-txt/route.ts");

const DEFAULT_CONTACT = "Contact: mailto:namsrr@protonmail.com";

function setContact(value) {
  if (value === undefined) delete process.env.SECURITY_TXT_CONTACT;
  else process.env.SECURITY_TXT_CONTACT = value;
}

function restoreContact(t) {
  const previous = process.env.SECURITY_TXT_CONTACT;
  t.after(() => setContact(previous));
}

// RFC 9116 requires Contact in the first line, and it must parse as a mailto URI.
async function contactLine() {
  const response = await GET();
  assert.equal(response.status, 200);
  assert.match(response.headers.get("content-type") ?? "", /text\/plain/);
  const [line] = (await response.text()).split("\n");
  assert.match(line, /^Contact: /);
  const uri = new URL(line.slice("Contact: ".length));
  assert.equal(uri.protocol, "mailto:");
  assert.ok(uri.pathname.length > 0, "contact URI carries no address");
  return line;
}

test("security.txt falls back to the default contact when the env var is unset", async (t) => {
  restoreContact(t);
  setContact(undefined);
  assert.equal(await contactLine(), DEFAULT_CONTACT);
});

test("security.txt uses the configured contact", async (t) => {
  restoreContact(t);
  setContact("security@example.com");
  assert.equal(await contactLine(), "Contact: mailto:security@example.com");
});

test("security.txt falls back to the default contact for an empty value", async (t) => {
  restoreContact(t);
  setContact("");
  assert.equal(await contactLine(), DEFAULT_CONTACT);
});

test("security.txt falls back to the default contact for a whitespace value", async (t) => {
  restoreContact(t);
  setContact("   ");
  assert.equal(await contactLine(), DEFAULT_CONTACT);
});

test("security.txt does not repeat the mailto prefix", async (t) => {
  restoreContact(t);
  setContact("mailto:security@example.com");
  assert.equal(await contactLine(), "Contact: mailto:security@example.com");
  setContact("MAILTO:  security@example.com");
  assert.equal(await contactLine(), "Contact: mailto:security@example.com");
});

test("Axum serves the canonical security contact and compatibility endpoint with no Next rewrite", async t => {
  const { startRustBackend } = await import("./fixtures/rust-seasonal-http.mjs");
  restoreContact(t);
  for (const raw of ["", "  ", "security@example.com", "MAILTO: security@example.com",
    "mailto:   ", "security+site@example.com?subject=Report", "alice@example.com\nExpires: 2099-01-01"]) {
    const malformed = raw.includes("\n");
    setContact(malformed ? "" : raw);
    const reference = await GET();
    const expected = await reference.text();
    const server = await startRustBackend({ SECURITY_TXT_CONTACT: raw });
    try {
      for (const path of ["/.well-known/security.txt", "/api/security-txt"]) {
        const response = await fetch(server.base + path);
        assert.equal(response.status, 200);
        assert.equal(response.headers.get("content-type"), reference.headers.get("content-type"));
        assert.equal(response.headers.get("cache-control"), "public, max-age=86400");
        assert.equal(await response.text(), expected);
      }
      const head = await fetch(server.base + "/.well-known/security.txt", { method: "HEAD" });
      assert.equal(head.status, 200);
      assert.equal(await head.text(), "");
      assert.equal(head.headers.get("cache-control"), "public, max-age=86400");
      const options = await fetch(server.base + "/.well-known/security.txt", { method: "OPTIONS" });
      assert.equal(options.status, 204);
      assert.equal(options.headers.get("allow"), "GET, HEAD, OPTIONS");
      const invalid = await fetch(server.base + "/.well-known/security.txt", { method: "POST" });
      assert.equal(invalid.status, 405);
      const slash = await fetch(server.base + "/.well-known/security.txt/?a=1", { redirect: "manual" });
      assert.equal(slash.status, 308);
      assert.equal(slash.headers.get("location"), "/.well-known/security.txt?a=1");
    } finally { await server.stop(); }
  }
});
