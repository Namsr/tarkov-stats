import assert from "node:assert/strict";
import test from "node:test";
import { countBracketedReads, quota, sampleEnvelopeAncestors, sampleEnvelopeRole, verifyEnvelopeDelta } from "./fixtures/native-host-envelope-evidence.mjs";

const MiB = 1024 * 1024;
const prefix = "/sys/fs/cgroup";
const parent = "/tarkovstats.slice";
const http = parent + "/tarkovstats-http.slice";
const bg = parent + "/tarkovstats-background.slice";
const id = "a".repeat(64);
const image = "sha256:" + "b".repeat(64);
const site = http + "/docker-" + id + ".scope";
const writer = bg + "/docker-" + id + ".scope";
const pid = "/proc/567";
const inode = () => [11, 22];

function group(cpu, ram, swap, extra = {}) {
  return {
    "cpu.max": cpu, "cpu.stat": "usage_usec 1234\nnr_throttled 2\nthrottled_usec 8",
    "cpu.weight": "100", "cpuset.cpus.effective": "0-3",
    "memory.max": ram === null ? "max" : String(ram * MiB),
    "memory.swap.max": swap === null ? "max" : String(swap * MiB),
    "memory.current": "1234", "memory.peak": "4321", "memory.swap.current": "0",
    "memory.events": "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0",
    "memory.events.local": "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0",
    ...extra,
  };
}

function fixture() {
  const values = new Map([
    [pid + "/cgroup", "0::" + site], [pid + "/oom_score_adj", "-500"],
    [pid + "/status", "Name:\ttarkov-backend\nCpus_allowed_list:\t0-3"],
  ]);
  const input = {
    [parent]: group("100000 100000", null, null),
    [http]: group("max 100000", 896, 256),
    [bg]: group("50000 100000", 512, 256, { "io.weight": "default 10" }),
    [site]: group("100000 100000", 768, 256),
    [writer]: group("50000 100000", 512, 256),
  };
  for (const [dir, data] of Object.entries(input)) {
    for (const [key, value] of Object.entries(data)) values.set(prefix + dir + "/" + key, value);
  }
  return {
    values,
    read(path) {
      if (!values.has(path)) throw Object.assign(new Error("fixture lacks " + path), { code: "ENOENT" });
      return values.get(path);
    },
    container: {
      Id: id, Image: image, RestartCount: 0, State: { Running: true, Pid: 567 },
      HostConfig: { OomScoreAdj: -500, Privileged: false, ReadonlyRootfs: true, PortBindings: {},
        CapDrop: ["ALL"], SecurityOpt: ["no-new-privileges:true"] },
      Config: { User: "1001:1001" },
    },
  };
}

test("actual cpu.max needs a quota; multiple allowed CPUs are not evidence of a shared one-CPU limit", () => {
  assert.deepEqual(quota("100000 100000", 1), { budget: 100000, period: 100000 });
  assert.throws(() => quota("max 100000", 1), /unexpected cgroup CPU quota/);
  assert.throws(() => quota("0 100000", 1), /format/);
  assert.throws(() => quota("9999999999999999999999 100000", 1), /unrepresentable/);
  const proof = fixture();
  assert.equal(sampleEnvelopeAncestors(proof.read, inode).writer.weight, "default 10");
  proof.values.set(prefix + bg + "/io.weight", "default 100");
  assert.throws(() => sampleEnvelopeAncestors(proof.read, inode), /weight not applied/);
});

test("valid optional kernel counter namespaces do not waive required numeric evidence", () => {
  const { values, read } = fixture();
  const file = prefix + parent + "/cpu.stat";
  const core = "usage_usec 1234\nnr_throttled 2\nthrottled_usec 8";
  values.set(file, core + "\ncore_sched.force_idle_usec 0\nnr_bursts\t2");
  const sampled = sampleEnvelopeAncestors(read, inode).main.usage;
  assert.equal(sampled["core_sched.force_idle_usec"], 0);
  assert.equal(sampled.nr_bursts, 2);
  values.set(file, core + "\ncore_sched.force_idle_usec invalid");
  assert.throws(() => sampleEnvelopeAncestors(read, inode), /unexpected cgroup counter in cpu.stat: core_sched.force_idle_usec/);
  values.set(file, core + "\nusage_usec 1200");
  assert.throws(() => sampleEnvelopeAncestors(read, inode), /duplicate cgroup counter in cpu.stat: usage_usec/);
  values.set(file, "usage_usec 1234\ncore_sched.force_idle_usec 0");
  assert.throws(() => sampleEnvelopeAncestors(read, inode), /missing cgroup counter in cpu.stat: nr_throttled/);
});

test("non-delegated cpuset inherits the nearest checked mask, while an enabled missing controller fails", () => {
  const { values, read, container } = fixture();
  values.delete(prefix + http + "/cpuset.cpus.effective");
  values.delete(prefix + site + "/cpuset.cpus.effective");
  values.set(prefix + http + "/cgroup.subtree_control", "cpu memory");
  values.set(prefix + parent + "/cgroup.subtree_control", "cpu io memory");
  const role = sampleEnvelopeRole("site", container, image, read, inode);
  assert.deepEqual(role.cpuSet, { source: parent, cpus: "0-3", id: [11, 22] });
  assert.equal(role.initAffinity, "0-3");
  values.set(pid + "/status", "Name:\ttarkov-backend\nCpus_allowed_list:\t2-5");
  assert.throws(() => sampleEnvelopeRole("site", container, image, read, inode), /affinity exceeds its cgroup CPU set/);
  values.set(pid + "/status", "Name:\ttarkov-backend\nCpus_allowed_list:\t1-2");
  assert.equal(sampleEnvelopeRole("site", container, image, read, inode).initAffinity, "1-2");
  values.set(prefix + parent + "/cgroup.subtree_control", "cpu cpuset io memory");
  assert.throws(() => sampleEnvelopeRole("site", container, image, read, inode), /enabled cpuset is missing/);
  values.set(prefix + parent + "/cgroup.subtree_control", "cpu io memory");
  values.delete(prefix + parent + "/cpuset.cpus.effective");
  assert.throws(() => sampleEnvelopeRole("site", container, image, read, inode), { code: "ENOENT" });
});

test("site PID, image, ports, budget and permissions must match observed kernel and Docker state", () => {
  const { values, read, container } = fixture();
  const verified = sampleEnvelopeRole("site", container, image, read, inode);
  assert.equal(verified.path, site);
  assert.equal(verified.peak, 4321);
  assert.throws(() => sampleEnvelopeRole("site", { ...container, RestartCount: 1 }, image, read, inode));
  assert.throws(() => sampleEnvelopeRole("site", { ...container, Image: "sha256:" + "f".repeat(64) }, image, read, inode),
    /reviewed image/);
  assert.throws(() => sampleEnvelopeRole("site", { ...container,
    HostConfig: { ...container.HostConfig, PortBindings: { "3001/tcp": [{}] } } }, image, read, inode));
  values.set(pid + "/cgroup", "0::/" + id);
  assert.throws(() => sampleEnvelopeRole("site", container, image, read, inode), /not in the reviewed cgroup/);
});

test("writer must be network-none and observed at one half CPU", () => {
  const { values, read, container } = fixture();
  values.set(pid + "/cgroup", "0::" + writer);
  values.set(pid + "/oom_score_adj", "0");
  container.HostConfig.OomScoreAdj = 0;
  container.HostConfig.NetworkMode = "none";
  assert.equal(sampleEnvelopeRole("writer", container, image, read, inode).cpuQuota.budget, 50000);
  container.HostConfig.NetworkMode = "bridge";
  assert.throws(() => sampleEnvelopeRole("writer", container, image, read, inode));
});

test("pressure is diagnostic; changed ownership, restarted process and new OOM fail", () => {
  const { values, read } = fixture();
  const before = sampleEnvelopeAncestors(read, inode).main;
  values.set(prefix + parent + "/cpu.stat", "usage_usec 1500\nnr_throttled 5\nthrottled_usec 50");
  values.set(prefix + parent + "/memory.events", "high 1\nmax 0\noom 0\noom_kill 0");
  const after = sampleEnvelopeAncestors(read, inode).main;
  const delta = verifyEnvelopeDelta(before, after);
  assert.equal(delta.cpuUsec, 266);
  assert.equal(delta.throttledUsec, 42);
  assert.equal(delta.high, 1);
  assert.throws(() => verifyEnvelopeDelta(before, { ...after, id: [4, 5] }), /changed cgroup identity/);
  assert.throws(() => verifyEnvelopeDelta(before, { ...after, events: { ...after.events, oom_kill: 1 } }), /OOM observed/);
  assert.throws(() => verifyEnvelopeDelta(before, { ...after, usage: { ...after.usage, throttled_usec: 2 } }), /counter reset/);
});

test("overlap requires actual growth inside both a successful read bracket and the live writer", () => {
  const path = "/api/leaderboard?mode=regular&limit=500";
  const reads = [{ path, start: 5, end: 9, status: 200 }, { path, start: 8, end: 12, status: 200 }];
  const witness = { before: 6, after: 8, bytesBefore: 0, bytesAfter: 8192 };
  assert.equal(countBracketedReads(reads, [witness, witness], { start: 4, end: 20 }), 1);
  assert.throws(() => countBracketedReads([{ ...reads[0], path: "/healthz" }], [witness], { start: 4, end: 20 }),
    /UNPROVEN: no successful leaderboard read/);
  assert.throws(() => countBracketedReads(reads, [witness], { start: 7, end: 20 }), /UNPROVEN/);
  assert.throws(() => countBracketedReads(reads, [{ ...witness, after: 10 }], { start: 4, end: 20 }), /UNPROVEN/);
  assert.throws(() => countBracketedReads(reads, [{ ...witness, bytesAfter: 0 }], { start: 4, end: 20 }), /positive WAL/);
  assert.throws(() => countBracketedReads([{ ...reads[0], status: 503 }], [witness], { start: 4, end: 20 }), /unexpected response/);
});

test("traffic scheduler reports finite pressure evidence only after a real bracket", async () => {
  const { rehearseEnvelopeBurst } = await import("./fixtures/native-host-envelope-traffic.mjs");
  const { setTimeout: delay } = await import("node:timers/promises");
  const { read } = fixture();
  const running = { image, path: writer };
  const make = ({ good = true, grows = true, owns = true } = {}) => {
    let calls = 0, bytes = 0;
    return {
      async request(path) {
        calls++;
        await delay(25);
        return path === "/healthz" ? { status: good ? 200 : 503, body: { service: "rust-api" } }
          : { status: 200, cacheControl: "private, no-store", body: { meta: { generation: 1 }, top: [] } };
      },
      async launchWriter() { await delay(65); return "writer receipt"; },
      measureWal: () => { if (calls > 0 && grows) bytes += 4096; return bytes; },
      captureSteady: () => sampleEnvelopeAncestors(read, inode),
      captureWriter: async () => running,
      writerStillOwned: () => owns,
    };
  };
  const { writer: result, proof } = await rehearseEnvelopeBurst(make());
  assert.equal(result, "writer receipt");
  assert.ok(proof.requests >= 4 && proof.requests <= 64 && proof.bracketedReads > 0);
  assert.throws(() => quota("200000 100000", 1));
  await assert.rejects(rehearseEnvelopeBurst(make({ grows: false })), /UNPROVEN/);
  await assert.rejects(rehearseEnvelopeBurst(make({ owns: false })), /UNPROVEN/);
  await assert.rejects(rehearseEnvelopeBurst(make({ good: false })), /Caddy request failed/);
});

test("publication launch pins bind the exact dedicated wrapper inputs and reject unpinned roles", async () => {
  const { syntheticPublicationPins } = await import("./fixtures/native-host-envelope-traffic.mjs");
  const rev = "c".repeat(40);
  const volume = "synthetic-envelope-volume";
  assert.deepEqual(syntheticPublicationPins({ image, rev, volume }), {
    TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID: image,
    TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION: rev,
    TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME: volume,
    TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS: "35",
  });
  assert.throws(() => syntheticPublicationPins({ image: "mutable:latest", rev, volume }));
  assert.throws(() => syntheticPublicationPins({ image, rev: "main", volume }));
  assert.throws(() => syntheticPublicationPins({ image, rev, volume: "/data" }));
});

test("an early wrapper refusal reports its status without mistaking it for a missed writer witness", async () => {
  const { rehearseEnvelopeBurst } = await import("./fixtures/native-host-envelope-traffic.mjs");
  const fixture = {
    captureSteady: () => ({}), captureWriter: async () => null,
    request: () => assert.fail("must not start traffic without a witnessed writer"),
    measureWal: () => assert.fail("must not sample WAL without a witnessed writer"),
    writerStillOwned: () => assert.fail("must not certify an unwitnessed writer"),
  };
  await assert.rejects(rehearseEnvelopeBurst({
    ...fixture,
    launchWriter: async () => { throw Object.assign(new Error("not emitted fixture subprocess details"), { code: 64 }); },
  }), { message: "synthetic writer failed before cgroup sampling (exit 64)" });
  await assert.rejects(rehearseEnvelopeBurst({
    ...fixture, launchWriter: async () => ({ stdout: "successful-but-not-observed" }),
  }), /UNPROVEN: no stable running writer cgroup witnessed/);
});

test("admission wire health requires exact plain response and cannot replace JSON", async () => {
  const { decodeRankHttp, rankCaddyfile } = await import("./fixtures/native-rank-caddy-proof.mjs");
  const env = { PATH: "/usr/bin:/bin", LANG: "C" };
  const wire = (body, contentType) => Buffer.from("HTTP/1.1 200 OK\r\nX-Tarkov-Rank-Fixture: native\r\n"
    + "Content-Type: " + contentType + "\r\nContent-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body);
  assert.deepEqual(decodeRankHttp(wire("ok", "text/plain"), env, 262144, true).body, { admission: "ok" });
  assert.throws(() => decodeRankHttp(wire("ok", "text/plain"), env));
  assert.throws(() => decodeRankHttp(wire("ok", "text/html"), env, 262144, true), /unexpected synthetic admission/);
  assert.equal(decodeRankHttp(wire('{"service":"rust-api"}', "application/json"), env).body.service, "rust-api");
  assert.doesNotMatch(rankCaddyfile(false), /rank-admission/);
  assert.doesNotMatch(rankCaddyfile(true), /rank-mismatch/);
});

test("owned synthetic rollback-journal source becomes WAL without losing journal or leaving sidecars", async () => {
  const { mkdtempSync, lstatSync, readFileSync, rmSync, symlinkSync } = await import("node:fs");
  const { DatabaseSync } = await import("node:sqlite");
  const { join } = await import("node:path");
  const { makeSyntheticWal } = await import("./fixtures/native-host-envelope-evidence.mjs");
  const root = mkdtempSync("/tmp/native-rank-host-proof-");
  const file = join(root, "players.db");
  try {
    const source = new DatabaseSync(file);
    try {
      source.exec("CREATE TABLE players(aid INTEGER PRIMARY KEY, nickname TEXT); "
        + "CREATE TABLE changes(id INTEGER PRIMARY KEY AUTOINCREMENT, aid INTEGER); "
        + "CREATE TRIGGER saved_journal AFTER UPDATE ON players BEGIN INSERT INTO changes(aid) VALUES (old.aid); END; "
        + "INSERT INTO players VALUES (4, 'first'); UPDATE players SET nickname='pre-restored' WHERE aid=4;");
    } finally { source.close(); }
    assert.deepEqual([...readFileSync(file).subarray(18, 20)], [1, 1]);
    const symlink = join(root, "external-link");
    symlinkSync(file, symlink);
    assert.throws(() => makeSyntheticWal(file, "/tmp"), /only accepts/);
    assert.throws(() => makeSyntheticWal(symlink, root), /different tree/);
    makeSyntheticWal(file, root);
    assert.deepEqual([...readFileSync(file).subarray(18, 20)], [2, 2]);
    for (const suffix of ["-wal", "-shm"]) assert.throws(() => lstatSync(file + suffix), { code: "ENOENT" });
    const check = new DatabaseSync(file);
    try {
      check.exec("UPDATE players SET nickname='updated' WHERE aid=4");
      assert.deepEqual(check.prepare("SELECT id FROM changes ORDER BY id").all().map(row => row.id), [1, 2]);
    } finally { check.close(); }
  } finally { rmSync(root, { recursive: true }); }
});

test("the private resource admission fixture uses valid fake inputs accepted by native startup", async () => {
  const { syntheticEnvelopeAdmissionSettings } = await import("./fixtures/native-rank-caddy-proof.mjs");
  const config = syntheticEnvelopeAdmissionSettings();
  assert.equal(config.PROFILE_ADMISSION_BIND, "0.0.0.0:3119");
  assert.match(config.PROFILE_CHALLENGE_HOSTS,
    /^(?:www[.])?tarkovstats[.](?:ru|online)$/);
  assert.match(config.TURNSTILE_SITE_KEY, /^[A-Za-z0-9_-]{16,100}$/);
  assert.match(config.TURNSTILE_SECRET_KEY, /^[A-Za-z0-9_-]{16,120}$/);
  assert.match(config.PROFILE_ADMISSION_PROXY_KEY, /^[a-f0-9]{64}$/);
  assert.match(config.PROFILE_CHALLENGE_SIGNING_KEY, /^[a-f0-9]{64}$/);
  assert.notEqual(config.PROFILE_ADMISSION_PROXY_KEY, config.PROFILE_CHALLENGE_SIGNING_KEY);
});
