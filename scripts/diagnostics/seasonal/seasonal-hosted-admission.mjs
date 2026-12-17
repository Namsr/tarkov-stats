// Hosted transport only. This is not the protected image check or a production comparison.
import assert from "node:assert/strict";
import { readFileSync, readlinkSync, readdirSync, statSync, statfsSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const read = path => readFileSync(path, "utf8").trim();
const source = "c667e781be8db3a8a3befa1c0c8a2d10ea93d47c";
const unitPath = ({ backend, repetition }) => `/sys/fs/cgroup/system.slice/ts-seasonal-${backend}${repetition}.service`;

export function admit(options) {
  assert.equal(process.platform, "linux");
  assert.equal(process.version, "v22.24.0");
  assert.equal(process.env.NODE_ENV, "production");
  assert.equal(process.env.HOME_COUNTER_SAMPLER, "true");
  assert.equal(process.env.RUST_REQUIRE_COHORT_CONTRACT, undefined);
  assert.equal(process.env.BENCHMARK_RUST_HTTP_ISOLATED, undefined);
  assert.deepEqual([options.rows, options.iterations], [30000, 20]);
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
  for (const [path, mib, mode, uid] of [["/tmp", 128, 0o1777, 0], [resolve(".next/cache"), 32, 0o700, 65534]]) {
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

const order = ["typescript1", "next-rust1", "rust1", "rust2", "next-rust2", "typescript2"];
const exactFields = new Map(Object.entries({
  Result: "success", ExecMainCode: "1", ExecMainStatus: "0", ActiveState: "active",
  SubState: "exited", MainPID: "0", "cpu.max": "50000 100000", "memory.max": "939524096",
  "memory.swap.max": "0", "pids.max": "128", TimeoutStartUSec: "240000000", TimeoutStopUSec: "15000000",
}));
const dynamicFields = new Set(["InvocationID", "ExecMainStartTimestampMonotonic", "ExecMainExitTimestampMonotonic"]);
const identityRX = /^[a-f0-9]{64}$/;
const marker = /^(START|REAPED) ([a-z-]+[12]) ([1-9][0-9]*)$/;
function microseconds(value) {
  assert.match(value, /^[1-9][0-9]*$/);
  const n = Number(value);
  assert.ok(Number.isSafeInteger(n));
  return n;
}

export function readReceipt(serial, lane, digest) {
  assert.match(digest, identityRX);
  const lines = serial.replace(/\n$/, "").split("\n");
  const receipts = new Map();
  let previousStamp = 0;
  for (const name of order) {
    const start = lines.shift()?.match(marker);
    assert.ok(start, name + ": missing/malformed START");
    assert.deepEqual(start.slice(1, 3), ["START", name]);
    const startAt = microseconds(start[3]);
    assert.ok(startAt >= previousStamp);
    const values = new Map();
    while (lines.length && !lines[0].startsWith("REAPED ")) {
      const record = lines.shift().match(/^([a-zA-Z0-9_.]+)=(.+)$/);
      assert.ok(record, name + ": malformed field");
      const [, key, value] = record;
      assert.ok(exactFields.has(key) || dynamicFields.has(key), name + ": unknown field " + key);
      assert.ok(!values.has(key), name + ": duplicate field " + key);
      values.set(key, value);
    }
    assert.equal(values.size, exactFields.size + dynamicFields.size, name + ": missing fields");
    for (const [key, expected] of exactFields) assert.equal(values.get(key), expected, name + ": " + key);
    const invocation = values.get("InvocationID");
    assert.match(invocation, /^(?!0+$)[a-f0-9]{32}$/);
    const mainStart = microseconds(values.get("ExecMainStartTimestampMonotonic"));
    const mainExit = microseconds(values.get("ExecMainExitTimestampMonotonic"));
    const stop = lines.shift()?.match(marker);
    assert.ok(stop, name + ": missing/malformed REAPED");
    assert.deepEqual(stop.slice(1, 3), ["REAPED", name]);
    const reapedAt = microseconds(stop[3]);
    assert.ok(startAt <= mainStart && mainStart <= mainExit && mainExit <= reapedAt, name + ": monotonic chronology");
    assert.ok(mainExit - mainStart <= 240_000_000, name + ": runtime exceeded 240s");
    assert.ok(reapedAt - startAt <= 280_000_000, name + ": controller ceiling exceeded (not the unit timeout)");
    previousStamp = reapedAt;
    receipts.set(name, { sourceRevision: source, invocation, digest, startAt, mainStart, mainExit, reapedAt,
      timeoutStartUs: Number(values.get("TimeoutStartUSec")), timeoutStopUs: Number(values.get("TimeoutStopUSec")) });
  }
  assert.equal(lines.length, 0, "unrecognized data after final REAPED");
  assert.ok(previousStamp - receipts.get(order[0]).startAt <= 720_000_000, "six-lane span exceeded the original 12 minutes");
  assert.equal(new Set([...receipts.values()].map(row => row.invocation)).size, order.length);
  return receipts.get(lane) ?? assert.fail("unknown lane " + lane);
}

export function verifyHosted(report, receipt) {
  const { environment, containerResources, methodology, fixture } = report;
  assert.equal(environment.sourceRevision, source);
  assert.equal(environment.node, "v22.24.0");
  assert.equal(environment.next, "16.4.6");
  assert.equal(environment.envelope.uid, 65534);
  assert.equal(environment.envelope.homeSampler, true);
  assert.equal(environment.envelope.appDigest, receipt.digest);
  for (const key of ["hostNet", "net"]) assert.match(environment.envelope[key], /^net:\[\d+\]$/);
  for (const key of ["hostIpc", "ipc"]) assert.match(environment.envelope[key], /^ipc:\[\d+\]$/);
  assert.notEqual(environment.envelope.hostIpc, environment.envelope.ipc);
  assert.notEqual(environment.envelope.hostNet, environment.envelope.net);
  assert.equal(containerResources.path, unitPath(report));
  assert.deepEqual([containerResources.cpu.quotaUs, containerResources.cpu.periodUs], [50000, 100000]);
  assert.deepEqual([fixture.peerAccounts, methodology.iterations], [30000, 20]);
}

async function main() {
  const {validateRun, comparePair} = await import("./summarize-rust-http-hosted.mjs");
  const [, , out, digest] = process.argv;
  assert.equal(process.argv.length, 4);
  const serial = read(join(out, "units.log"));
  const expected = ["units.log", ...order.flatMap(lane => [lane + ".json", lane + ".log"])];
  assert.deepEqual(readdirSync(out).sort(), expected.sort());
  const invocations = new Set();
  const runs = order.map(lane => {
    const receipt = readReceipt(serial, lane, digest);
    invocations.add(receipt.invocation);
    const report = validateRun(JSON.parse(read(join(out, lane + ".json"))), receipt, lane.slice(0, -1), Number(lane.at(-1)));
    // Additional provenance from actual service logs. No fallback can masquerade as the selected compute.
    const log = read(join(out, lane + ".log"));
    const jobs = log.split("\n").filter(line => /^\{.*"event"\s*:\s*"cohort_job_v1"/.test(line)).map(line => JSON.parse(line));
    assert.equal(jobs.length, report.diagnostics.workerJobs);
    assert.ok(jobs.every(j => j.kind === "seasonal" && j.backend === report.workerBackend &&
      j.outcome === "success" && !Object.hasOwn(j, "fallback_from")));
    return report;
  });
  assert.equal(invocations.size, order.length);
  assert.equal(new Set(runs.map(run => run.fixture.ownerPlanSha256)).size, 1);
  const comparisons = [];
  for (const round of [1, 2]) for (const [before, after] of [["typescript", "next-rust"], ["next-rust", "rust"], ["typescript", "rust"]]) {
    comparisons.push(...comparePair(runs.find(row => row.repetition === round && row.backend === before),
      runs.find(row => row.repetition === round && row.backend === after)));
  }
  assert.equal(comparisons.length, 72);
  console.log(JSON.stringify({ formatVersion: 2, benchmark: "hosted-seasonal-http", source, appDigest: digest,
    transport: "CI-only glibc/systemd cgroup v2; not OCI/musl, never a production runtime",
    burden: "Six fresh lanes; each has resident Next, 30000 synthetic peers, 20 iterations and private temp data.",
    requests: runs.reduce((n, run) => n + run.diagnostics.requests, 0), runs, comparisons }, null, 2));
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch(error => { console.error(error); process.exitCode = 1; });
}
