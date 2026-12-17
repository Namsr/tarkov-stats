import assert from "node:assert/strict";

export const DEFAULT_SECURITY_CONTACT = "namsrr@protonmail.com";

// [configured value, documented address, legacy input if different].
export const securityContacts = [
  [undefined, DEFAULT_SECURITY_CONTACT],
  ["", DEFAULT_SECURITY_CONTACT],
  ["  ", DEFAULT_SECURITY_CONTACT],
  ["security@example.com", "security@example.com"],
  ["mailto:security@example.com", "security@example.com"],
  ["MAILTO: security@example.com", "security@example.com"],
  ["mailto:   ", DEFAULT_SECURITY_CONTACT],
  ["security+site@example.com?subject=Report", "security+site@example.com?subject=Report"],
  ["alice@example.com\nExpires: 2099-01-01", DEFAULT_SECURITY_CONTACT, ""],
];

export async function assertSecurityDocument(response, address) {
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "text/plain; charset=utf-8");
  assert.equal(response.headers.get("cache-control"), "public, max-age=86400");
  assert.equal(await response.text(), `Contact: mailto:${address}
Expires: 2027-06-25T00:00:00.000Z
Preferred-Languages: en, ru
Canonical: https://tarkovstats.ru/.well-known/security.txt
Canonical: https://tarkovstats.online/.well-known/security.txt
`);
}

// Existing request matrix with explicit expected locations. An omitted expected
// location means the request should fall back to the same-host referrer or "/".
const targets = [
  [undefined],
  ["/player/regular/42?cmp=123#history", "/player/regular/42?cmp=123#history"],
  ["/a/../leaderboard?filter=1", "/leaderboard?filter=1"],
  ["/stats?empty=#", "/stats?empty="],
  ["/a/%2e%2e//example.invalid"],
  ["/%2Fexample.invalid", "/%2Fexample.invalid"],
  ["//example.invalid"],
  ["/\\example.invalid"],
  ["/\u0009/example.invalid"],
  ["/\r\nLocation: https://example.invalid"],
  ["/foo\u007f"],
  ["https://example.invalid"],
  ["/api/language/?lang=en"],
  ["/a/%2e%2e/api/language"],
  ["/профиль?fighter=слон#раздел",
    "/%D0%BF%D1%80%D0%BE%D1%84%D0%B8%D0%BB%D1%8C?fighter=%D1%81%D0%BB%D0%BE%D0%BD#%D1%80%D0%B0%D0%B7%D0%B4%D0%B5%D0%BB"],
];
const referers = [
  [undefined],
  ["https://tarkov.example:8443/compare?a=42#ignored", "/compare?a=42"],
  ["https://tarkov.example/compare"],
  ["https://tarkov.example:8444/compare"],
  ["https://tarkov.example:8443@elsewhere.invalid/compare"],
  ["ftp://tarkov.example:8443/compare"],
  ["https://tarkov.example:8443//example.invalid"],
  ["https://tarkov.example:8443/api/language"],
  ["http://tarkov.example:8443/compare", "/compare"],
  ["invalid"],
];
export const languageHost = "tarkov.example:8443";

export const languageCases = [
  ...targets.flatMap(([returnTo, target]) => referers.map(([referer, fallback]) => {
    const lang = returnTo === undefined ? "ru" : "en";
    const query = returnTo === undefined ? { lang } : { lang, returnTo };
    return [query, referer, lang, target ?? fallback ?? "/"];
  })),
  ["lang=en&lang=ru", undefined, "en", "/"],
  ["lang=fr&lang=en"],
  ["lang=%65n", undefined, "en", "/"],
  ["lang="],
  ["returnTo=/foo"],
].map(([query, referer, lang, location]) => ({
  path: "/api/language?" + new URLSearchParams(query),
  headers: { host: languageHost, ...(referer ? { referer } : {}) },
  lang, location,
}));

export async function assertLanguageResponse(response, { path, headers, lang, location }) {
  const context = path + " :: " + headers.referer;
  assert.equal(response.status, lang ? 303 : 400, context);
  const actualLocation = response.headers.get("location");
  assert.equal(actualLocation, location ?? null, context);
  assert.equal(response.headers.get("cache-control"), lang ? "private, no-store" : null, context);
  assert.equal(await response.text(), "", context);
  const cookie = response.headers.get("set-cookie");
  if (!lang) {
    assert.equal(cookie, null, context);
    return;
  }
  const expires = /Expires=([^;]+)/.exec(cookie);
  assert.ok(expires, context);
  assert.ok(Math.abs(Date.parse(expires[1]) - Date.now() - 31_536_000_000) < 5000, context);
  assert.deepEqual(cookie.replace(expires[0], "Expires=one year").split("; "),
    [`lang=${lang}`, "Path=/", "Expires=one year", "Max-Age=31536000", "SameSite=lax"], context);
  assert.equal(new URL(actualLocation, "https://" + languageHost).host, languageHost, context);
}
