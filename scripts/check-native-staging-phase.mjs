import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const sandbox = mkdtempSync(join(tmpdir(), "tarkov-native-job-contract-"));
const data = join(sandbox, "data"), state = join(sandbox, "state");
const mock = join(sandbox, "backend"), trace = join(state, "trace");
const script = resolve("ops/run-native-staging-phase.sh");
const run = (...args) => spawnSync("/bin/sh", [script, sandbox, ...args], {
  env: { PATH: process.env.PATH, TRACE: trace, TARKOVSTATS_STAGING_BACKEND: mock, TARKOVSTATS_STAGING_WORKER: mock },
  encoding: "utf8", timeout: 5000,
});
try {
  mkdirSync(data); mkdirSync(state);
  writeFileSync(mock, `#!/bin/sh
[ "$NODE_ENV" = production ] || exit 78
[ "$NO_PROXY" = 127.0.0.1,localhost,::1 ] || exit 78
printf '%s\n' "$PROFILE_QUEUE_DEADLINE_MS|$PROFILE_ADMISSION_BIND" "$@" > "$TRACE"
`, { mode: 0o700 });
  assert.equal(run("publications").status, 64, "no fixture marker must prevent spawning");
  writeFileSync(join(sandbox, ".tarkov-native-fixture"), "synthetic");
  const flows = [
    [["index", "regular"], ["|", "sync-nickname-index", "regular"]],
    [["index", "pve"], ["|", "sync-nickname-index", "pve"]],
    [["index", "arena"], ["|", "sync-nickname-index", "arena"]],
    [["index", "seasonal"], ["|", "sync-nickname-index", "seasonal"]],
    [["profiles", "1234"], ["1234|", "run-native-profile-night", join(data,"players.db"), join(data,"progression.db"), join(state,"parser-refresh.json"), join(state,"parser-refresh.lock")]],
    [["publications"], ["|", "run-native-publications", ...["players","progression","average-publications","achievement-tempo"].map(x=>join(data,x+".db")), mock]],
    [["ranks", "regular", "10", "6"], ["|", "refresh-leaderboard-standard", "regular", join(data,"players.db"), join(data,"leaderboards.db"), "10", "6"]],
    [["ranks", "pve", "10", "6"], ["|", "refresh-leaderboard-standard", "pve", join(data,"players.db"), join(data,"leaderboards.db"), "10", "6"]],
    [["ranks", "seasonal", "10", "6", "cycle-test"], ["|", "refresh-leaderboard-seasonal", "cycle-test", join(data,"progression.db"), join(data,"players.db"), join(data,"leaderboards.db"), "10", "6"]],
    [["ranks", "arena", "10", "6", "8", "initial", "false"], ["|", "refresh-leaderboard-arena", join(data,"players.db"), join(data,"leaderboards.db"), "10", "6", "8", "initial", "false"]],
    [["home-coverage"], ["|", "sample-home-coverage", "--once"]],
    [["axis", "http://127.0.0.1:1/archives", "http://127.0.0.1:1/standings"], ["|", "run-axis-worker", "--once", "--archive-url", "http://127.0.0.1:1/archives", "--standings-url", "http://127.0.0.1:1/standings"]],
    [["admission"], ["|127.0.0.1:0", "serve-profile-admission"]],
    [["backup", "backup-synthetic"], ["|", "archive-sqlite-backup-set", "--with-publications", data, join(state,"backup-synthetic")]],
  ];
  for (const [args, expected] of flows) {
    const reply = run(...args);
    assert.equal(reply.status, 0, reply.stderr);
    assert.deepEqual(readFileSync(trace, "utf8").trim().split("\n"), expected);
  }
  for (const args of [["backup","../outside"], ["backup","new-set"], ["backup","backup-"], ["ranks","arena","10","6","8","initial","typo"], ["profiles","tomorrow"], ["admission","extra"]]) {
    assert.equal(run(...args).status, 64);
  }
  const lock = join(state, "data-sync.lock");
  const held = execFileSync("flock", ["-x", lock, process.execPath, "-e", `
    let r=require("child_process").spawnSync("/bin/sh", ${JSON.stringify([script,sandbox,"publications"])});
    process.stdout.write(String(r.status));
  `], { env: { PATH: process.env.PATH, TARKOVSTATS_STAGING_BACKEND: mock, TARKOVSTATS_STAGING_WORKER: mock } });
  assert.equal(String(held), "75", "a competing writer cannot acquire the existing writer lock");
  if (process.env.RUST_BACKEND_BIN && process.env.RUST_COHORT_BIN) {
    for (const name of ["players", "bans", "progression", "community-reports", "admin-analytics", "leaderboards", "average-publications", "achievement-tempo"]) {
      const fixture = new DatabaseSync(join(data, name + ".db"));
      fixture.exec("CREATE TABLE staging_marker (n); INSERT INTO staging_marker VALUES (1)");
      fixture.close();
    }
    const env = { PATH: process.env.PATH, TARKOVSTATS_STAGING_BACKEND: process.env.RUST_BACKEND_BIN, TARKOVSTATS_STAGING_WORKER: process.env.RUST_COHORT_BIN };
    const backup = spawnSync("/bin/sh", [script, sandbox, "backup", "backup-real"], { env, encoding: "utf8", timeout: 10000 });
    assert.equal(backup.status, 0, backup.stderr);
    assert.equal(Object.keys(JSON.parse(backup.stdout).archives).length, 8);
    assert.equal(readFileSync(join(state, "backup-real", ".complete-v2"), "utf8"), "tarkovstats-sqlite-backup-v2\n");
    const admission = spawn("/bin/sh", [script, sandbox, "admission"], { env, stdio: ["ignore", "pipe", "ignore"] });
    const admissionExit = once(admission, "exit");
    try {
      const [data] = await Promise.race([
        once(admission.stdout, "data"),
        admissionExit.then(([exitCode]) => { throw new Error("native admission exited with " + exitCode); }),
        new Promise((_, reject) => setTimeout(() => reject(new Error("native admission not ready")), 4000).unref()),
      ]);
      const ready = JSON.parse(String(data));
      assert.equal(ready.event, "profile_admission_ready");
      assert.match(ready.address, /^127\.0\.0\.1:\d+$/);
      assert.equal((await fetch("http://" + ready.address + "/__health")).status, 200);
    } finally { admission.kill(); await admissionExit; }
    console.log("real staging adapters: v2 backup 8/8 and local profile admission GET");
  } else console.log("real staging adapters skipped: native binaries unavailable");
  if (!process.env.RUST_BACKEND_BIN || !process.env.RUST_COHORT_BIN) symlinkSync(trace, join(data, "players.db"));
  else symlinkSync(trace, join(state, "parser-refresh.json"));
  assert.equal(run("publications").status, 64, "fixture DB symlinks are rejected");
  console.log(`native staging dispatch ${flows.length} command mappings + lock/argument/fixture gates passed`);
} finally {
  rmSync(sandbox, { force: true, recursive: true });
}
