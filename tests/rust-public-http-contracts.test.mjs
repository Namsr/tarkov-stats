import assert from "node:assert/strict";
import { get as httpGet } from "node:http";
import test from "node:test";
import { assertLanguageResponse, assertSecurityDocument, languageCases, securityContacts } from "./fixtures/public-http-contracts.mjs";
import { startRustBackend } from "./fixtures/rust-seasonal-http.mjs";

test("Axum serves the canonical security contact and compatibility endpoint with no Next rewrite", async () => {
  for (const [raw, address] of securityContacts) {
    const server = await startRustBackend({ PATH: "", SECURITY_TXT_CONTACT: raw });
    try {
      for (const path of ["/.well-known/security.txt", "/api/security-txt"]) {
        await assertSecurityDocument(await fetch(server.base + path), address);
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

test("Axum language cookies and redirects follow the public HTTP contract independently of Next", async t => {
  const server = await startRustBackend({ PATH: "" });
  t.after(() => server.stop());
  // Fetch rewrites Host to the bind address. Use HTTP directly to exercise
  // the actual forwarded authority that Caddy passes to the Rust server.
  const direct = (path, headers) => new Promise((resolve, reject) => {
    httpGet(server.base + path, { headers }, (response) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", chunk => { body += chunk; });
      response.once("error", reject);
      response.once("end", () => resolve({
        status: response.statusCode,
        headers: new Headers(Object.entries(response.headers).flatMap(([k, v]) =>
          Array.isArray(v) ? v.map(item => [k, item]) : [[k, String(v)]])),
        text: async () => body,
      }));
    }).once("error", reject);
  });
  for (const expected of languageCases) {
    await assertLanguageResponse(await direct(expected.path, expected.headers), expected);
  }
  for (const [method, status] of [["HEAD",303],["OPTIONS",204],["POST",405]]) {
    const response = await fetch(server.base + "/api/language?lang=en", { method, redirect: "manual" });
    assert.equal(response.status, status);
    assert.equal(await response.text(), "");
  }
  const normalized = await fetch(server.base + "/api/language/?lang=en", { redirect: "manual" });
  assert.equal(normalized.status, 308);
  assert.equal(normalized.headers.get("location"), "/api/language?lang=en");
  assert.equal(normalized.headers.get("set-cookie"), null);
});
