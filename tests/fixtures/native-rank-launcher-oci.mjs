// Only the dedicated, disposable hosted runner may execute this fixture.
// The hardcoded resources are the launcher contract: never run on a VPS.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { closeSync, constants, copyFileSync, existsSync, fstatSync, ftruncateSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, realpathSync, rmSync, rmdirSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { ARENA_TEST_MODES, syntheticArenaRows } from "./rust-arena-seasonal-data.mjs";
import { syntheticCohortRows } from "./rust-cohort-data.mjs";
import { createSeasonalPopulationFixture, seasonalPopulationRows, SEASONAL_TEST_CYCLE } from "./rust-seasonal-population-data.mjs";
import { assertRankThroughHostedCaddy } from "./native-rank-caddy-proof.mjs";

const rev = process.env.GITHUB_SHA ?? "";
assert.equal(process.platform, "linux");
assert.equal(process.getuid(), 0, "root only on the dedicated disposable runner");
assert.equal(process.env.GITHUB_ACTIONS, "true");
assert.equal(process.env.RUNNER_ENVIRONMENT, "github-hosted");
assert.equal(process.env.GITHUB_REPOSITORY, "Namsr/tarkov-stats");
assert.equal(process.env.GITHUB_EVENT_NAME, "push");
assert.equal(process.env.GITHUB_REF, "refs/heads/dot/rust-site-image-preview");
assert.match(rev, /^[0-9a-f]{40}$/);
assert.equal(readFileSync("/proc/1/comm", "utf8").trim(), "systemd");
const tmp = realpathSync(process.env.RUNNER_TEMP ?? ".");
assert.equal(tmp, process.env.RUNNER_TEMP);
assert.equal(tmp, process.env.TMPDIR);
assert.ok(tmp.startsWith("/home/runner/") && !tmp.includes(",") && !tmp.includes("\n"));
assert.equal(statSync(tmp).uid, 1001, "workflow scratch must belong to the runner");
const env = { PATH: "/usr/sbin:/usr/bin:/sbin:/bin", LANG: "C", HOME: "/nonexistent" };
const docker = (...args) => check("docker", ["--host", "unix:///var/run/docker.sock", ...args]);
function run(file, args, timeout = 20_000) {
  const result = spawnSync(file, args, { env, encoding: "utf8", timeout, maxBuffer: 2 * 1024 * 1024 });
  if (result.error) throw result.error;
  return result;
}
function check(file, args) {
  const result = run(file, args);
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}
function absent(path) {
  try { lstatSync(path); return false; }
  catch (error) { if (error.code === "ENOENT") return true; throw error; }
}
function inode(stat) { return [stat.dev, stat.ino, stat.uid]; }
function ownedFile(path, contents, mode) {
  const fd = openSync(path, "wx", mode);
  try {
    const identity = inode(fstatSync(fd));
    writeFileSync(fd, contents);
    return identity;
  } finally { closeSync(fd); }
}
function assertOwned(path, identity) { assert.deepEqual(inode(lstatSync(path)), identity, "resource changed: " + path); }
function updateOwned(path, identity, value) {
  const fd = openSync(path, constants.O_WRONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    assert.deepEqual(inode(fstatSync(fd)), identity, "resource changed: " + path);
    ftruncateSync(fd, 0);
    writeFileSync(fd, value);
  } finally { closeSync(fd); }
}
function removeOwned(path, identity, remove = unlinkSync) { assertOwned(path, identity); remove(path); }

const slice = "tarkovstats-background.slice";
const parentSlice = "tarkovstats.slice";
const unitPath = "/run/systemd/system/" + slice;
const readyDir = "/run/tarkovstats-native-writes";
const ready = readyDir + "/ready";
const lockPaths = ["/run/tarkovstats-data-sync.lock", "/run/tarkovstats-leaderboard.lock", "/run/tarkovstats-background-job.lock"];
for (const path of [unitPath, readyDir, ...lockPaths]) assert.ok(absent(path), "cannot reuse installed resources");
function vacantSlice(unit) {
  // systemd synthesizes implicit .slice units for a valid name, even without
  // a unit file. Permit only that inactive, entirely unconfigured shape.
  const keys = ["LoadState", "ActiveState", "SubState", "FragmentPath", "SourcePath", "DropInPaths", "ControlGroup", "Transient"];
  const lines = check("systemctl", ["show", "--all", "--property=" + keys.join(","), unit]).split("\n");
  const pairs = lines.map(line => {
    const equals = line.indexOf("=");
    assert.ok(equals > 0, "missing slice property");
    return [line.slice(0, equals), line.slice(equals + 1)];
  });
  const properties = new Map(pairs);
  assert.equal(pairs.length, keys.length, "incomplete slice properties");
  assert.equal(properties.size, keys.length, "duplicate slice properties");
  assert.ok(["not-found", "loaded"].includes(properties.get("LoadState")), "not a vacant fixture slice");
  assert.equal(properties.get("ActiveState"), "inactive");
  assert.equal(properties.get("SubState"), "dead");
  assert.equal(properties.get("Transient"), "no");
  for (const key of ["FragmentPath", "SourcePath", "DropInPaths", "ControlGroup"]) {
    assert.ok(properties.get(key) === "", "preexisting " + key + " for fixture slice");
  }
  const installed = check("systemctl", ["list-unit-files", "--type=slice", "--no-legend", "--no-pager"]);
  assert.ok(installed.split("\n").every(row => row.trim().split(/\s+/)[0] !== unit), "slice unit file already installed");
  const pending = check("systemctl", ["list-jobs", "--no-legend", "--no-pager"]);
  assert.ok(pending.split("\n").every(row => row.trim().split(/\s+/)[1] !== unit), "fixture slice already has a systemd job");
}
vacantSlice(parentSlice);
vacantSlice(slice);
assert.equal(docker("info", "--format", "{{.OSType}} {{.CgroupDriver}} {{.CgroupVersion}}"), "linux systemd 2");
const nativeContainers = () => docker("container", "ls", "--all", "--filter", "label=org.tarkovstats.native-job-owner", "--format", "{{.ID}}");
assert.equal(nativeContainers(), "");
assert.equal(docker("container", "ls", "--all", "--filter", "name=^/tarkovstats-public-profile-importer$", "--format", "{{.ID}}"), "");
const identity = docker("image", "inspect", "--format",
  '{{.Id}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{json .Config.Entrypoint}} {{.Config.User}}',
  "tarkovstats-native-site-preview:ci");
const image = identity.split(" ")[0];
assert.match(image, /^sha256:[0-9a-f]{64}$/);
assert.equal(identity, image + " " + rev + ' ["/app/tarkov-backend"] 1001:1001');

const nonce = randomBytes(8).toString("hex");
const volume = "native-rank-test-" + nonce;
const started = Math.floor(Date.now() / 1000) - 1;
const imageOptions = ["--rm", "--pull", "never", "--network", "none", "--read-only", "--cap-drop", "ALL",
  "--security-opt", "no-new-privileges:true", "--memory", "512m", "--memory-swap", "768m", "--cpus", "0.5",
  "--pids-limit", "128", "--user", "1001:1001", "--tmpfs", "/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777"];
// The sticky parent plus the root-owned inner directory isolates the fixture
// from the ordinary runner user, whose workspace remains untouched.
const tmpStat = lstatSync("/tmp");
assert.equal(tmpStat.uid, 0);
assert.ok(tmpStat.isDirectory() && (tmpStat.mode & 0o1000));
const scratch = mkdtempSync("/tmp/native-rank-host-proof-");
const scratchId = inode(lstatSync(scratch));
assert.equal(lstatSync(scratch).mode & 0o777, 0o700);
process.env.TMPDIR = scratch;
const cleanups = [() => removeOwned(scratch, scratchId, rmdirSync)];
const launched = [];
let failure;
try {
  const fixture = await createSeasonalPopulationFixture("rank-host-oci-");
  const source = fixture.directory;
  cleanups.push(() => fixture.cleanup());
  assert.ok(source.startsWith(scratch + "/rank-host-oci-"), "fixture must be inside private runner scratch");
  assert.equal(realpathSync(source), source);
  const now = Date.now();
  fixture.seed(seasonalPopulationRows(61, now), now);
  const active = [...syntheticCohortRows(61)].map(row => ({ ...row, last_played_at: now - 60_000 }));
  for (const mode of ["regular", "pve"]) fixture.seedPlayers(active, now, mode);
  fixture.playersDb.exec("UPDATE players SET pmc_deaths=20; UPDATE mode_players SET pmc_deaths=20 WHERE mode='pve'");
  for (const mode of ARENA_TEST_MODES) fixture.seedArena(syntheticArenaRows(61, { arenaMode: mode }));
  for (const name of ["bans", "community-reports", "admin-analytics", "leaderboards", "system-metrics", "average-publications"]) {
    const db = new DatabaseSync(join(source, name + ".db"));
    try { db.exec("CREATE TABLE rank_host_fixture(value TEXT); INSERT INTO rank_host_fixture VALUES ('synthetic');"); }
    finally { db.close(); }
  }
  check("chown", ["-Rh", "1001:1001", "--", source]);
  const backup = (...command) => JSON.parse(docker("run", ...imageOptions,
    "--mount", "type=bind,source=" + source + ",target=/fixture",
    "--entrypoint", "/app/tarkov-backend", image, ...command));
  const saved = backup("archive-sqlite-backup-set", "--cutover-inventory", "/fixture", "/fixture/backup-rank", "0");
  assert.deepEqual(saved.absent, ["achievement-tempo"]);
  const restored = backup("restore-sqlite-backup-set", "/fixture/backup-rank", "/fixture/restored", "0");
  assert.deepEqual(restored.absent, ["achievement-tempo"]);
  assert.equal(restored.verified, true);
  assert.deepEqual(Object.keys(restored.databases).sort(),
    ["admin-analytics", "average-publications", "bans", "community-reports", "leaderboards", "players", "progression", "system-metrics"]);

  const volumeLabel = () => docker("volume", "inspect", "--format", '{{index .Labels "org.tarkovstats.synthetic-rank-fixture"}}', volume);
  assert.equal(docker("volume", "create", "--driver", "local", "--label", "org.tarkovstats.synthetic-rank-fixture=" + nonce, volume), volume);
  assert.equal(volumeLabel(), nonce);
  cleanups.push(() => { assert.equal(volumeLabel(), nonce); docker("volume", "rm", volume); });
  const stamp = docker("volume", "inspect", "--format", "{{.Name}}|{{.Driver}}|{{.Mountpoint}}|{{.CreatedAt}}", volume);
  const mount = stamp.split("|")[2];
  assert.equal(mount, join(docker("info", "--format", "{{.DockerRootDir}}"), "volumes", volume, "_data"));
  assert.equal(realpathSync(mount), mount);
  assert.ok(stamp.startsWith(volume + "|local|"));
  const digest = createHash("sha256").update(stamp).digest("hex");
  check("cp", ["-a", "--", join(source, "restored") + "/.", mount]);
  check("chown", ["1001:1001", "--", mount]);

  const sliceId = ownedFile(unitPath, "[Unit]\nDescription=Disposable TarkovStats rank fixture slice\n[Slice]\nMemoryMax=512M\nMemorySwapMax=256M\n", 0o644);
  cleanups.push(() => check("systemctl", ["daemon-reload"]));
  cleanups.push(() => removeOwned(unitPath, sliceId));
  check("systemctl", ["daemon-reload"]);
  check("systemctl", ["start", slice]);
  // The parent was also proven vacant before starting this disposable unit.
  cleanups.push(() => check("systemctl", ["stop", parentSlice]));
  cleanups.push(() => check("systemctl", ["stop", slice]));
  const cgroup = check("systemctl", ["show", "--property=ControlGroup", "--value", slice]);
  assert.equal(cgroup, "/tarkovstats.slice/tarkovstats-background.slice");
  assert.equal(readFileSync("/sys/fs/cgroup" + cgroup + "/memory.max", "utf8").trim(), "536870912");
  assert.equal(readFileSync("/sys/fs/cgroup" + cgroup + "/memory.swap.max", "utf8").trim(), "268435456");
  for (const path of lockPaths) {
    const id = ownedFile(path, "", 0o600);
    cleanups.push(() => removeOwned(path, id));
  }
  mkdirSync(readyDir, { mode: 0o700 });
  const readyDirId = inode(lstatSync(readyDir));
  cleanups.push(() => removeOwned(readyDir, readyDirId, rmdirSync));
  const receipt = image + " " + rev + " " + volume + "\n";
  const receiptId = ownedFile(ready, receipt, 0o600);
  cleanups.push(() => { assertOwned(readyDir, readyDirId); removeOwned(ready, receiptId); });
  const settings = {
    ...env, TMPDIR: scratch, TARKOVSTATS_NATIVE_JOB_ROLE: "rank-all", TARKOVSTATS_NATIVE_IMAGE_ID: image,
    TARKOVSTATS_NATIVE_REVISION: rev, TARKOVSTATS_NATIVE_VOLUME: volume,
    TARKOVSTATS_NATIVE_VOLUME_STAMP_SHA256: digest, TARKOVSTATS_NATIVE_JOB_TIMEOUT_SECONDS: "25",
    SEASONAL_ENABLED: "true", SEASONAL_CYCLE_ID: SEASONAL_TEST_CYCLE, SEASONAL_STARTS_AT: "2020-01-01",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS: "0",
    TARKOVSTATS_NATIVE_ARENA_RANK_CUTOFF_MS: "0", TARKOVSTATS_NATIVE_REGULAR_RANK_MIN_SAMPLE: "6",
    TARKOVSTATS_NATIVE_PVE_RANK_MIN_SAMPLE: "6", TARKOVSTATS_NATIVE_ARENA_RANK_MIN_SAMPLE: "6",
    TARKOVSTATS_NATIVE_ARENA_LAST_HERO_SAMPLE: "6", TARKOVSTATS_NATIVE_ARENA_ARP_SEASON: "initial",
    TARKOVSTATS_NATIVE_ARENA_ARP_CONFIRMED: "true", TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY: "enabled",
    TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE: "6",
  };
  function launch(phase, extra = {}) {
    const unit = "native-rank-proof-" + nonce + "-" + phase + ".service";
    launched.push(unit);
    return run("systemd-run", ["--unit", unit, "--quiet", "--wait", "--pipe", "--collect",
      "--property=TimeoutStartSec=10s", "--property=RuntimeMaxSec=70s", "--property=TimeoutStopSec=45s",
      ...Object.entries({ ...settings, ...extra }).map(([key, value]) => "--setenv=" + key + "=" + value),
      "/bin/sh", resolve("ops/run-native-pinned-role.sh")], 135_000);
  }
  function current() {
    // Copy the physical database and optional WAL only while the writer and
    // the HTTP test peers are stopped. Host root never opens the site volume
    // with SQLite (which can create root-owned sidecars even for RO handles).
    const snapshot = mkdtempSync(join(scratch, "rank-receipt-"));
    try {
      for (const suffix of ["", "-wal"]) {
        const from = join(mount, "leaderboards.db" + suffix);
        if (suffix && absent(from)) continue;
        assert.ok(lstatSync(from).isFile());
        copyFileSync(from, join(snapshot, "leaderboards.db" + suffix), constants.COPYFILE_EXCL);
      }
      const db = new DatabaseSync(join(snapshot, "leaderboards.db"), { readOnly: true });
      try {
        return db.prepare("SELECT c.scope,c.generation,g.generated_at,g.ranked_count AS ranked FROM leaderboard_current c "
          + "JOIN leaderboard_generations g USING(scope,generation) ORDER BY c.scope").all();
      } finally { db.close(); }
    } finally { rmSync(snapshot, { recursive: true }); }
  }
  const badStamp = launch("bad-volume", { TARKOVSTATS_NATIVE_VOLUME_STAMP_SHA256: "0".repeat(64) });
  assert.notEqual(badStamp.status, 0);
  assert.match(badStamp.stderr, /differs from the reviewed identity/);
  assertOwned(readyDir, readyDirId);
  updateOwned(ready, receiptId, receipt.replace(rev, "0".repeat(40)));
  const badReceipt = launch("bad-receipt");
  assert.notEqual(badReceipt.status, 0);
  assert.match(badReceipt.stderr, /authority missing, unsafe, or for a different immutable release/);
  assertOwned(readyDir, readyDirId);
  updateOwned(ready, receiptId, receipt);
  // Avoid opening a SQLite file as host root before the UID 1001 writer:
  // a WAL-mode readonly handle can still leave root-owned sidecar files.
  assert.equal(nativeContainers(), "");
  const first = launch("publish");
  assert.equal(first.status, 0, first.stderr);
  const proof = JSON.parse(first.stdout);
  assert.equal(proof.ok, true);
  assert.deepEqual(proof.scopes.map(item => [item.scope, item.status]),
    [["regular", "published"], ["pve", "published"], ["arena", "published"], ["seasonal", "published"]]);
  assert.equal(proof.scopes[2].report.scopes.length, 10);
  const persisted = current();
  assert.equal(persisted.length, 13);
  assert.ok(persisted.every(row => row.generation > 0));
  for (const scope of ["regular", "pve"]) {
    assert.ok(persisted.some(row => row.scope === scope && row.ranked > 0), "real ranked members in " + scope);
  }
  assert.equal(existsSync(join(mount, "achievement-tempo.db")), false);

  // The actual daemon confirms one child in all three attempts, including
  // real start, successful exit, and destruction by the wrapper.
  const events = docker("events", "--since", String(started), "--until", String(Math.floor(Date.now() / 1000) + 1),
    "--filter", "type=container", "--filter", "label=org.tarkovstats.native-job-owner", "--format", "{{json .}}")
    .split("\n").filter(Boolean).map(line => JSON.parse(line));
  const child = events.filter(event => ["create", "start", "die", "destroy"].includes(event.Action));
  assert.deepEqual(child.map(event => event.Action), ["create", "start", "die", "destroy"]);
  assert.equal(new Set(child.map(event => event.Actor.ID)).size, 1);
  assert.equal(child[0].Actor.Attributes.name, "tarkovstats-native-rank-all-job");
  assert.equal(child[2].Actor.Attributes.exitCode, "0");
  assert.equal(nativeContainers(), "");
  await assertRankThroughHostedCaddy({ docker, image, volume, nonce, scratch, cycle: SEASONAL_TEST_CYCLE, receipt: persisted, cliEnv: env });
  assert.deepEqual(current(), persisted, "readback must not change any ranked publication");
  assert.equal(existsSync(join(mount, "achievement-tempo.db")), false);
  console.log("Pinned host wrapper: one real child, four modes/13 persisted and Caddy-read scopes, drift rejected with 503; identity/authority refusals and successful child removal.");
} catch (error) {
  failure = error;
} finally {
  // Do not unlink the real lock paths or destroy scratch if systemd and the
  // actual daemon cannot both prove the test writer has stopped. An expired
  // systemd-run client alone is not evidence that the unit/child terminated.
  try {
    for (const unit of launched) {
      const state = () => {
        const row = check("systemctl", ["list-units", "--all", "--full", "--plain", "--no-legend", unit]);
        if (!row) return "collected";
        const fields = row.split(/\s+/);
        assert.equal(fields[0], unit, "expected exact fixture unit");
        return fields[2];
      };
      const terminal = ["inactive", "failed", "collected"];
      if (!terminal.includes(state())) {
        const stopped = run("systemctl", ["stop", unit], 55_000);
        assert.equal(stopped.status, 0, stopped.stderr);
      }
      assert.ok(terminal.includes(state()), "transient role remains active: " + unit);
    }
    if (launched.length) assert.equal(nativeContainers(), "", "an owned native job still exists");
  } catch (error) {
    throw new AggregateError([failure, error].filter(Boolean), "retained fixture writer barriers until runner disposal");
  }
  const errors = failure ? [failure] : [];
  for (const clean of cleanups.reverse()) {
    try { await clean(); } catch (error) { errors.push(error); }
  }
  if (errors.length) throw new AggregateError(errors, "disposable rank fixture failed");
}
