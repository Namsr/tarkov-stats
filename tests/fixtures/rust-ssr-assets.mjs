import { execFileSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { removeClosedFixture } from "./remove-closed-fixture.mjs";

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
