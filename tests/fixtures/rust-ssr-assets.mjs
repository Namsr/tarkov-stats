import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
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
