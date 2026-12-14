import assert from "node:assert/strict";
import { closeSync, constants, fstatSync, lstatSync, openSync, readFileSync, readSync, realpathSync, statSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";

const MiB = 1024 * 1024;
const groupRoot = "/sys/fs/cgroup";
const parent = "/tarkovstats.slice";
const http = parent + "/tarkovstats-http.slice";
const background = parent + "/tarkovstats-background.slice";
const policy = Object.freeze({
  site: [http, 768 * MiB, 256 * MiB, -500],
  admission: [parent, 96 * MiB, 32 * MiB, 0],
  caddy: [parent, 256 * MiB, 256 * MiB, 0],
  writer: [background, 512 * MiB, 256 * MiB, 0],
});

function natural(raw) {
  assert.match(raw, /^(?:0|[1-9][0-9]*)$/);
  const number = Number(raw);
  assert.ok(Number.isSafeInteger(number), "unrepresentable cgroup count");
  return number;
}

export function quota(value, expectedRatio) {
  const match = /^(max|[1-9][0-9]*) ([1-9][0-9]*)$/.exec(value);
  assert.ok(match, "unexpected cpu.max format");
  const period = natural(match[2]);
  const budget = match[1] === "max" ? null : natural(match[1]);
  assert.equal(budget === null ? null : budget / period, expectedRatio, "unexpected cgroup CPU quota");
  return { budget, period };
}

function counters(value, mandatory, source) {
  assert.ok(value.length <= 2048, "oversized cgroup counter list: " + source);
  const result = {};
  for (const row of value.split("\n")) {
    // Optional kernel fields can be namespaced, e.g.
    // core_sched.force_idle_usec in CONFIG_SCHED_CORE builds.
    const match = /^([a-z][a-z0-9_]*(?:[.][a-z][a-z0-9_]*)*)[ \t]+([0-9]+)$/.exec(row);
    const key = row.split(/[ \t]/, 1)[0].slice(0, 64).replace(/[^a-zA-Z0-9_.-]/g, "?");
    assert.ok(match && match[1].length <= 64, "unexpected cgroup counter in " + source + ": " + key);
    assert.ok(!Object.hasOwn(result, match[1]), "duplicate cgroup counter in " + source + ": " + key);
    result[match[1]] = natural(match[2]);
  }
  for (const name of mandatory) assert.ok(Object.hasOwn(result, name), "missing cgroup counter in " + source + ": " + name);
  return result;
}

const read = path => readFileSync(path, "utf8").trim();
const identity = path => {
  const { dev, ino } = statSync(path);
  return [dev, ino];
};

function cpuRanges(mask) {
  assert.match(mask, /^\d+(?:-\d+)?(?:,\d+(?:-\d+)?)*$/, "unexpected CPU mask");
  const ranges = [];
  for (const token of mask.split(",")) {
    const [start, finish = start] = token.split("-").map(natural);
    assert.ok(start <= finish, "invalid CPU range");
    const prior = ranges.at(-1);
    assert.ok(!prior || prior[1] < start, "unordered or duplicate CPU range");
    if (prior && prior[1] === start - 1) prior[1] = finish;
    else ranges.push([start, finish]);
  }
  return ranges;
}

function effectiveCpuSet(path, readText, inode) {
  let current = path;
  for (;;) {
    const directory = groupRoot + current;
    const id = inode(directory);
    let cpus;
    try {
      cpus = readText(directory + "/cpuset.cpus.effective");
    } catch (error) {
      // The top-down cgroup rule hides a controller's files in children
      // unless their parent enabled it in cgroup.subtree_control.
      if (error.code !== "ENOENT" || !current) throw error;
      const ancestor = current.slice(0, current.lastIndexOf("/"));
      const controllers = readText(groupRoot + ancestor + "/cgroup.subtree_control");
      assert.match(controllers, /^(?:[a-z][a-z0-9_]*(?: [a-z][a-z0-9_]*)*)?$/,
        "cannot establish cpuset inheritance");
      assert.ok(!controllers.split(" ").includes("cpuset"),
        "enabled cpuset is missing from " + current);
      assert.deepEqual(inode(directory), id, "cgroup changed while resolving inherited cpuset");
      current = ancestor;
      continue;
    }
    cpuRanges(cpus);
    assert.deepEqual(inode(directory), id, "effective cpuset changed identity");
    return { cpus, source: current || "/", id };
  }
}

function inspectInitAffinity(path, cgMask, readText) {
  const values = [...readText(path + "/status").matchAll(/^Cpus_allowed_list:[ \t]+(\S+)$/gm)];
  assert.equal(values.length, 1, "container init has no unambiguous CPU affinity");
  const affinity = values[0][1];
  const available = cpuRanges(cgMask);
  assert.ok(cpuRanges(affinity).every(([start, finish]) =>
    available.some(([lo, hi]) => lo <= start && finish <= hi)), "container init affinity exceeds its cgroup CPU set");
  return affinity;
}

function sample(path, parameters, readText = read, inode = identity) {
  const directory = groupRoot + path;
  const get = name => readText(directory + "/" + name);
  const id = inode(directory);
  const { cpu, memory, swap, ioWeight } = parameters;
  const cpuQuota = quota(get("cpu.max"), cpu);
  const usage = counters(get("cpu.stat"), ["usage_usec", "nr_throttled", "throttled_usec"], "cpu.stat");
  const ram = get("memory.max");
  const swapMax = get("memory.swap.max");
  if (memory !== undefined) assert.equal(ram, String(memory), "unexpected memory.max");
  if (swap !== undefined) assert.equal(swapMax, String(swap), "unexpected memory.swap.max");
  const weight = ioWeight === undefined ? undefined : get("io.weight");
  if (ioWeight !== undefined) {
    // Depending on kernel scheduler systemd may use io.bfq.weight only.
    // Unknown or unenforced weight is not evidence that the limit exists.
    const expected = new RegExp("^default " + ioWeight + "$", "m");
    assert.match(weight, expected, "background I/O weight not applied");
  }
  const memoryKeys = ["high", "max", "oom", "oom_kill"];
  const cpuSet = effectiveCpuSet(path, readText, inode);
  const result = { path, id, cpuQuota, usage, cpuSet, weight,
    cpuWeight: natural(get("cpu.weight")), ram, swapMax,
    current: natural(get("memory.current")), peak: natural(get("memory.peak")),
    swapUsed: natural(get("memory.swap.current")),
    events: counters(get("memory.events"), memoryKeys, "memory.events"),
    localEvents: counters(get("memory.events.local"), memoryKeys, "memory.events.local") };
  assert.deepEqual(inode(directory), id, "cgroup changed while sampling");
  return result;
}

export function sampleEnvelopeAncestors(readText = read, inode = identity) {
  return {
    main: sample(parent, { cpu: 1 }, readText, inode),
    http: sample(http, { cpu: null, memory: 896 * MiB, swap: 256 * MiB }, readText, inode),
    writer: sample(background, { cpu: 0.5, memory: 512 * MiB, swap: 256 * MiB, ioWeight: 10 }, readText, inode),
  };
}

export function sampleEnvelopeRole(role, inspected, image, readText = read, inode = identity) {
  assert.ok(Object.hasOwn(policy, role), "unexpected host envelope role");
  const [slice, memory, swap, oom] = policy[role];
  const { Id, Image, State, RestartCount, HostConfig, Config } = inspected;
  assert.match(Id, /^[0-9a-f]{64}$/);
  assert.match(image, /^sha256:[0-9a-f]{64}$/);
  assert.equal(Image, image, role + " is not running the reviewed image");
  assert.equal(State.Running, true);
  assert.equal(RestartCount, 0);
  assert.ok(Number.isSafeInteger(State.Pid) && State.Pid > 1, "invalid container PID");
  assert.equal(HostConfig.OomScoreAdj, oom);
  assert.equal(HostConfig.Privileged, false);
  assert.equal(HostConfig.ReadonlyRootfs, true);
  assert.deepEqual(Object.keys(HostConfig.PortBindings ?? {}), []);
  assert.deepEqual(HostConfig.CapDrop, ["ALL"]);
  const caps = (HostConfig.CapAdd ?? []).map(cap => cap.replace(/^CAP_/, ""));
  assert.deepEqual(caps, role === "caddy" ? ["NET_BIND_SERVICE"] : []);
  assert.ok(HostConfig.SecurityOpt?.some(option => /^no-new-privileges(?:[:=]true)?$/.test(option)),
    "fixture role did not opt out of new privileges");
  if (role !== "caddy") assert.equal(Config.User, "1001:1001");
  if (role === "writer") assert.equal(HostConfig.NetworkMode, "none");
  const pid = "/proc/" + State.Pid;
  const path = slice + "/docker-" + Id + ".scope";
  assert.equal(readText(pid + "/cgroup"), "0::" + path, role + " PID is not in the reviewed cgroup");
  const expectedOom = readText(pid + "/oom_score_adj");
  assert.equal(expectedOom, String(oom));
  const bounds = sample(path, { cpu: role === "writer" ? 0.5 : role === "site" ? 1 : null, memory, swap }, readText, inode);
  const initAffinity = inspectInitAffinity(pid, bounds.cpuSet.cpus, readText);
  assert.equal(readText(pid + "/cgroup"), "0::" + path, role + " cgroup changed while sampling");
  return { ...bounds, image, container: Id, pid: State.Pid, initAffinity };
}

export function verifyEnvelopeDelta(before, after) {
  for (const key of ["path", "id", "cpuQuota", "cpuSet", "cpuWeight", "ram", "swapMax", "weight", "pid", "container", "image", "initAffinity"]) {
    assert.deepEqual(after[key], before[key], "changed cgroup identity or limit: " + key);
  }
  for (const key of ["events", "localEvents"]) {
    for (const field of ["high", "max", "oom", "oom_kill"]) {
      assert.ok(after[key][field] >= before[key][field], "cgroup counter reset");
    }
    for (const field of ["oom", "oom_kill"]) {
      assert.equal(after[key][field], before[key][field], "OOM observed in " + after.path);
    }
  }
  assert.ok(after.usage.usage_usec >= before.usage.usage_usec, "cgroup CPU usage reset");
  for (const field of ["nr_throttled", "throttled_usec"]) {
    assert.ok(after.usage[field] >= before.usage[field], "cgroup throttling counter reset");
  }
  return {
    path: after.path, cpuSet: after.cpuSet, initAffinity: after.initAffinity,
    cpuUsec: after.usage.usage_usec - before.usage.usage_usec,
    throttledUsec: after.usage.throttled_usec - before.usage.throttled_usec,
    high: after.events.high - before.events.high,
    ramPeakBytes: after.peak,
    swapBytes: after.swapUsed,
  };
}

export function countBracketedReads(reads, growth, writer) {
  assert.ok(Number.isFinite(writer.start) && Number.isFinite(writer.end) && writer.end > writer.start,
    "writer missing a finite active window");
  assert.ok(reads.length > 0 && reads.length <= 64 && growth.length <= 1024, "unbounded fixture evidence");
  const seen = new Set();
  for (const read of reads) {
    assert.ok(Number.isFinite(read.start) && Number.isFinite(read.end) && read.end > read.start,
      "invalid observed read window");
    assert.match(read.path, /^\/(?:healthz|api\/leaderboard\?[A-Za-z0-9%._~+&=:-]{1,512})$/);
    assert.ok(read.status === 200, "unexpected response during a due publication");
  }
  for (const change of growth) {
    assert.ok(Number.isFinite(change.before) && Number.isFinite(change.after) && change.after > change.before,
      "invalid WAL witness");
    assert.ok(Number.isSafeInteger(change.bytesBefore) && Number.isSafeInteger(change.bytesAfter)
      && change.bytesAfter > change.bytesBefore && change.bytesBefore >= 0, "no positive WAL write witnessed");
    // A read must begin before the first sample and finish after the second:
    // neither merely overlapping the writer process nor observing a net WAL
    // change outside the request shows that these operations shared the CPU.
    if (writer.start > change.before || writer.end < change.after) continue;
    for (const [index, read] of reads.entries()) {
      if (read.path.startsWith("/api/leaderboard?")
        && read.start <= change.before && change.after <= read.end) seen.add(index);
    }
  }
  assert.ok(seen.size > 0, "UNPROVEN: no successful leaderboard read bracketing owned WAL growth");
  return seen.size;
}

export function makeSyntheticWal(path, root) {
  // Caller already proved this scratch directory was made by the fixture.
  // Never run PRAGMA on the Docker volume or any mounted input itself.
  assert.ok(/^\/tmp\/native-rank-host-proof-[a-zA-Z0-9]+(?:\/[a-zA-Z0-9._-]+)*$/.test(root),
    "WAL setup only accepts native rank fixture scratch");
  assert.ok(path.startsWith(root + "/") && realpathSync(path) === path,
    "synthetic WAL setup may not touch a different tree");
  const inode = ({dev, ino, uid}) => [dev, ino, uid];
  const info = lstatSync(path);
  assert.ok(info.isFile() && info.nlink === 1);
  const db = new DatabaseSync(path);
  try {
    assert.equal(db.prepare("PRAGMA journal_mode=WAL").get().journal_mode, "wal");
    assert.equal(db.prepare("PRAGMA wal_checkpoint(TRUNCATE)").get().busy, 0);
  } finally { db.close(); }
  for (const suffix of ["-wal", "-shm"]) {
    assert.throws(() => lstatSync(path + suffix), error => error.code === "ENOENT",
      "synthetic source sidecar still present");
  }
  const file = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    assert.deepEqual(inode(fstatSync(file)), inode(info));
    const header = Buffer.alloc(18);
    assert.equal(readSync(file, header), header.length);
    assert.equal(header.subarray(0, 16).toString(), "SQLite format 3\0");
    const format = Buffer.alloc(2);
    assert.equal(readSync(file, format), 2);
    assert.deepEqual([...format], [2, 2], "synthetic WAL header not persisted");
  } finally { closeSync(file); }
}
