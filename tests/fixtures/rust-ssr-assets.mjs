import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { removeClosedFixture } from "./remove-closed-fixture.mjs";

// On mixed pages Leptos must skip the React subtree during hydration even if
// React has already replaced the original server placeholder.
export function assertIndependentClientRoot(html, page) {
  const root = new RegExp(`<leptos-children\\b[^>]*>\\s*<div\\b[^>]*\\bid="rust-${page}-client"[^>]*>`);
  const match = html.match(root);
  assert.ok(match, `missing a Leptos-opaque root for the ${page} client`);
  assert.doesNotMatch(match[0], /data-after-rust-shell/);
}

// A clean checkout has no client bundles. Keep test builds isolated when
// suites run in parallel, and never write into an operator-owned directory.
export function pageAssets(t, page) {
  const configured = process.env[`RUST_${page.toUpperCase()}_UI_ASSETS`];
  if (configured) return resolve(configured);
  const assets = mkdtempSync(join(tmpdir(), `rust-${page}-assets-`));
  t.after(() => removeClosedFixture(t, assets));
  execFileSync(process.execPath, [`scripts/build-rust-${page}-client.mjs`, assets],
    { timeout: 30000, stdio: "pipe" });
  return assets;
}

export function assertDocumentMessages(html, lang, page) {
  const block = html.match(/<script[^>]*\bid="rust-ui-messages"[^>]*>([^<]*)<\/script>/);
  assert.ok(block, "one script-safe locale dictionary must reach the browser");
  const actual = JSON.parse(block[1]);
  const catalog = JSON.parse(readFileSync(new URL("../../lib/i18n/messages.json", import.meta.url), "utf8"));
  const expected = { ...catalog.en, ...catalog[lang] };
  delete expected["about.contact.email"];
  if (page === "public") {
    assert.deepEqual(actual, expected);
    return;
  }
  assert.ok(page === "about" || page === "leaderboard", "unknown route fixture");
  // Exercise the full catalog of dynamic FAQ, mode, API metric and rating
  // keys in both languages; checking only visible happy-path labels misses
  // runtime misses, and testing only required keys misses full-map regressions.
  const shell = /^(nav|footer|auth|theme|common|faq|search|fav\.mode)\./;
  const local = page === "about" ? /^about\./ : /^(leaderboard|arena|metric|player|seasonal\.metric)\./;
  const singles = new Set(["home.search", "home.allModes", ...(page === "leaderboard" ?
    ["home.openProfile", "axis.admin.unlinked", "profile.portrait", "profile.portraitUnavailable"] : [])]);
  assert.deepEqual(actual, Object.fromEntries(Object.entries(expected)
    .filter(([key]) => shell.test(key) || local.test(key) || singles.has(key))));
  const shared = ["nav.settings", "auth.logoutFailed", "common.close", "theme.toLight", "footer.navigation",
    "faq.q9", "faq.a4.before", "faq.a9.short", "search.indexUnavailable", "fav.mode.seasonal"];
  const needed = page === "about" ? ["about.title", "about.contact.github"] :
    ["leaderboard.error", "leaderboard.retry", "axis.admin.unlinked", "profile.portraitUnavailable",
     "arena.counter.wins", "arena.tsr.provisional", "arena.metric.kd_ratio", "metric.kd_ratio",
     "seasonal.metric.pmcKillsPerRaid", "player.totalKills"];
  for (const k of [...shared, ...needed]) {
    assert.equal(typeof expected[k], "string", k);
    assert.equal(actual[k], expected[k], k);
  }
  for (const k of ["about.contact.email", page === "about" ? "leaderboard.title" : "about.title"])
    assert.equal(Object.hasOwn(actual, k), false, k);
}
