// Hosted transport only. This is not the protected image check or a production comparison.
import assert from "node:assert/strict";
import { readFileSync, readlinkSync, readdirSync, statSync, statfsSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const read = path => readFileSync(path, "utf8").trim();
const source = "c667e781be8db3a8a3befa1c0c8a2d10ea93d47c";
const unitPath = ({ backend, repetition }) => `/sys/fs/cgroup/system.slice/ts-persistent-${backend}${repetition}.service`;

export function admit(options) {
  assert.equal(process.platform, "linux");
  assert.equal(process.version, "v22.24.0");
  assert.equal(process.env.NODE_ENV, "production");
  assert.equal(process.env.HOME_COUNTER_SAMPLER, "true");
  assert.equal(process.env.RUST_REQUIRE_COHORT_CONTRACT, "true");
  assert.equal(process.env.BENCHMARK_SOURCE_REVISION, source);
  assert.match(process.env.APP_DIGEST, /^[a-f0-9]{64}$/);
  assert.deepEqual([process.getuid(), process.getgid()], [65534, 65534]);
  assert.ok(process.getgroups().every(id => id === 65534));
  const status = read("/proc/self/status");
  assert.match(status, /^NoNewPrivs:\s+1$/m);
  for (const key of ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"]) {
    assert.match(status, new RegExp("^" + key + ":\\s+0+$", "m"));
  }
  const net = readlinkSync("/proc/self/ns/net"), ipc = readlinkSync("/proc/self/ns/ipc");
  assert.match(process.env.HOST_NET, /^net:\[\d+\]$/);
  assert.match(process.env.HOST_IPC, /^ipc:\[\d+\]$/);
  assert.notEqual(net, process.env.HOST_NET);
  assert.notEqual(ipc, process.env.HOST_IPC);
  assert.deepEqual(read("/proc/net/dev").split("\n").slice(2).map(v => v.split(":")[0].trim()), ["lo"]);
  assert.equal(read("/proc/net/route").split("\n").length, 1);
  assert.throws(() => readdirSync("/run"), { code: "EACCES" });
  assert.throws(() => writeFileSync(".must-fail", "", { flag: "wx" }), { code: "EROFS" });
  assert.equal(read("/proc/self/cgroup"), "0::" + unitPath(options).slice("/sys/fs/cgroup".length));
  assert.equal(read(join(unitPath(options), "pids.max")), "128");
  assert.equal(read(join(unitPath(options), "cpu.max")), "50000 100000");
  const mounts = read("/proc/self/mountinfo").split("\n").map(line => line.split(" "));
  for (const [path, mib, mode, uid] of [["/tmp", 384, 0o1777, 0], [resolve(".next/cache"), 32, 0o700, 65534]]) {
    const fs = statfsSync(path), info = statSync(path);
    assert.equal(fs.type, 0x01021994);
    assert.equal(fs.blocks * fs.bsize, mib * 1024 * 1024);
    assert.deepEqual([info.mode & 0o7777, info.uid, info.gid], [mode, uid, uid]);
    const flags = mounts.find(row => row[4] === path)[5].split(",");
    for (const flag of ["rw", "noexec", "nosuid", "nodev"]) assert.ok(flags.includes(flag));
    assert.deepEqual(readdirSync(path), []);
  }
  return { net, ipc, hostNet: process.env.HOST_NET, hostIpc: process.env.HOST_IPC,
    appDigest: process.env.APP_DIGEST, uid: process.getuid(), homeSampler: true };
}

export function verifyHosted(report, rawLog) {
  const { environment, resources, fixture, diagnostics, backend } = report;
  assert.equal(environment.sourceRevision, source);
  assert.equal(environment.node, "v22.24.0");
  assert.equal(environment.next, "16.4.6");
  assert.equal(environment.envelope.uid, 65534);
  assert.equal(environment.envelope.homeSampler, true);
  assert.notEqual(environment.envelope.hostIpc, environment.envelope.ipc);
  assert.notEqual(environment.envelope.hostNet, environment.envelope.net);
  assert.equal(resources.path, unitPath(report));
  assert.deepEqual([resources.cpu.quotaUs, resources.cpu.periodUs], [50000, 100000]);
  assert.deepEqual([report.rows, report.iterations, report.samples.length, report.analytics.rows], [30000, 20, 281, 279]);
  assert.deepEqual(report.analytics.operations, { average: 277, average_achievements: 2 });
  assert.ok(!Object.hasOwn(fixture, "seedMethod"));
  assert.equal(fixture.normalizedSha256, "7bffa3628a454cc7bdba88c19bfa0eb518c951bfc4d23ec678636cdfa565c362");
  assert.equal(fixture.planSha256, "b6e20791b06b28e590a7bb0e8ec764b723fb2873a2d49522e07a27c3f9e70491");
  for (const mode of ["regular", "pve"]) assert.equal(fixture.population[mode]["90d"], 24000);
  const jobs = rawLog.split("\n").filter(line => line.includes('"cohort_job_v1"')).map(line => JSON.parse(line));
  assert.ok(jobs.every(j => j.event === "cohort_job_v1" && !Object.hasOwn(j, "fallback_from") &&
    j.backend === backend && j.outcome === "success"));
  assert.deepEqual(jobs.map(({ kind, backend, outcome }) => ({ kind, backend, outcome })), diagnostics.jobs);
  if (backend === "typescript") {
    assert.equal(jobs.length, 8);
    assert.ok(jobs.every(j => j.kind === "average_metrics"));
  } else {
    assert.equal(jobs.length, 198);
    assert.equal(jobs.filter(j => j.kind === "native_worker_contract").length, 1);
  }
}

async function main() {
  const { validateRun, comparePair } = await import("./summarize-rust-persistent-http-benchmark.mjs");
  const [, , out, digest] = process.argv;
  assert.match(digest, /^[a-f0-9]{64}$/);
  const serial = read(join(out, "units.log"));
  const order = ["typescript1", "rust1", "rust2", "typescript2"];
  assert.deepEqual([...serial.matchAll(/^(START|REAPED) (\w+) \d+$/gm)].map(m => m[1] + " " + m[2]),
    order.flatMap(lane => ["START " + lane, "REAPED " + lane]));
  const invocations = new Set();
  const runs = order.map(lane => {
    const lines = serial.split("START " + lane + " ")[1].split("REAPED " + lane + " ")[0].split("\n");
    for (const value of ["Result=success", "ExecMainCode=1", "ExecMainStatus=0", "ActiveState=active",
      "SubState=exited", "MainPID=0", "cpu.max=50000 100000", "memory.max=939524096",
      "memory.swap.max=0", "pids.max=128"]) assert.ok(lines.includes(value), lane + ": " + value);
    invocations.add(lines.find(line => /^InvocationID=[a-f0-9]{32}$/.test(line)) ?? assert.fail(lane));
    const report = JSON.parse(read(join(out, lane + ".json")));
    assert.equal(report.environment.envelope.appDigest, digest);
    return validateRun(report, read(join(out, lane + ".log")), lane.slice(0, -1), Number(lane.at(-1)));
  });
  assert.equal(invocations.size, 4);
  assert.equal(comparePair(runs[0], runs[1]).length, 12);
  assert.equal(comparePair(runs[3], runs[2]).length, 12);
  console.log(JSON.stringify({ source, appDigest: digest, pairedRequests: 562, profiles: runs.map(r => ({
    backend: r.backend, repetition: r.repetition, requests: r.samples.length, analytics: r.analytics.rows,
    jobs: r.diagnostics.jobs.length, resources: r.resources })),
    scope: "Synthetic hosted systemd, resident Next in both lanes; not OCI, production, browser or other suites." }, null, 2));
}

// The generated modules import the admission helpers above; no top-level await cycle.
if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch(error => { console.error(error); process.exitCode = 1; });
}
