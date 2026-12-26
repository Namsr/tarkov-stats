import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import test from "node:test";
import { removeClosedFixture } from "./fixtures/remove-closed-fixture.mjs";

const exec = promisify(execFile);
const fixture = fileURLToPath(new URL("./fixtures/risk-latency-cases.mjs",import.meta.url));
const databases = {SQLITE_PATH:"players", BANS_SQLITE_PATH:"bans", ADMIN_ANALYTICS_SQLITE_PATH:"admin",
  PROGRESSION_SQLITE_PATH:"progression", REPORTS_SQLITE_PATH:"reports"};

function scenario(name, title) {
  test(title, async t => {
    // These stores cache handles on first import. A fresh process, not just new env
    // values in the same process, isolates the endpoint's schema mutations.
    const directory = mkdtempSync(join(tmpdir(),`risk-${name}-`));
    const env = {...process.env};
    delete env.NODE_TEST_CONTEXT;
    for (const [key, file] of Object.entries(databases)) env[key] = join(directory,file+".db");
    try {
      const {stdout} = await exec(process.execPath, ["--experimental-strip-types","--experimental-sqlite",fixture,name],
        {env,timeout:30_000});
      assert.ok(stdout.trimEnd().endsWith("RISK_FIXTURE_OK:"+name),"fixture did not finish its assertions");
    } finally { removeClosedFixture(t,directory); }
  });
}

scenario("endpoint", "risk endpoint diagnoses absence, storage errors and every freshness rejection with Server-Timing");
scenario("worker", "regular worker stores the same evidence as direct scoring and cannot overwrite a newer profile");
scenario("scheduler", "scheduler shares duplicates, coalesces updates and retries the latest version after an older failure");
scenario("scoring", "scoring omits ignored event achievements before SQL and reports separate calculation stages");
scenario("background", "background profile refresh saves its new version before scheduling its risk");
