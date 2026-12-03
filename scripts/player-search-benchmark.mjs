import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as pause } from "node:timers/promises";
import { diagnosticStream, distribution, stopOwnedChild, validateIsolation } from "./benchmark-rust-persistent-http.mjs";
import { snapshotContainerResources } from "./benchmark-worker-resources.mjs";
import { createSearchFixture, matchingAid, searchModes } from "./player-search-benchmark-fixture.mjs";

export const revision = "e14ef1595609d75e3fb1c4f940009d786d83601c";
export const rowsPerMode = 80_000;
export const iterations = 32;
export const cases = ["all", ...searchModes].flatMap(mode => [
  { mode, kind: "exact", name: "NeedleExact", count: 1 },
  { mode, kind: "prefix", name: "raid", count: 12 },
  { mode, kind: "miss", name: "zz-no-match", count: 0 },
]).concat({ mode: "all", kind: "alias", name: "NeedleAlias", count: 1 });

function canonicalBody(body) {
  return JSON.stringify(body, (_key, value) => value && typeof value === "object" && !Array.isArray(value)
    ? Object.fromEntries(Object.keys(value).sort().map(key => [key, value[key]]))
    : value);
}

export async function inspectResponse(response, input) {
  const body = await response.json();
  assert.equal(response.status, 200, JSON.stringify(body));
  assert.equal(response.headers.get("cache-control"), "no-store");
  assert.match(response.headers.get("content-type") ?? "", /^application\/json\b/);
  assert.ok(Array.isArray(body));
  assert.equal(body.length, input.count, input.kind + " " + input.mode);
  if (input.kind === "exact" || input.kind === "alias") {
    assert.equal(body[0].aid, matchingAid + Number(input.kind === "alias"));
    const modes = body[0].profiles.map(profile => profile.mode).sort();
    assert.deepEqual(modes, input.mode === "all" ? [...searchModes].sort() : [input.mode]);
  }
  if (input.kind === "prefix") {
    assert.ok(body.every(row => row.name.toLowerCase().startsWith("raid")));
    assert.equal(new Set(body.map(row => row.aid)).size, body.length);
  }
  const hash = createHash("sha256").update(canonicalBody(body)).digest("hex");
  return { hash, count: body.length };
}

export function parseThrottleCounters(source) {
  const values = new Map(source.trim().split("\n").map(line => line.trim().split(/\s+/)));
  function read(name) {
    const value = values.get(name);
    assert.match(value ?? "", /^\d+$/, "missing or invalid cgroup counter " + name);
    const count = Number(value);
    assert.ok(Number.isSafeInteger(count), "unsafe cgroup counter " + name);
    return count;
  }
  return { periods: read("nr_throttled"), timeUs: read("throttled_usec") };
}

function throttleCounters() {
  return parseThrottleCounters(readFileSync("/sys/fs/cgroup/cpu.stat", "utf8"));
}

async function waitForWeb(port, record, signal) {
  const deadline = performance.now() + 60_000;
  do {
    signal.throwIfAborted();
    assert.ifError(record.error);
    assert.equal(record.exited, false);
    try {
      const response = await fetch(`http://127.0.0.1:${port}/healthz`, {
        signal: AbortSignal.any([signal, AbortSignal.timeout(1000)]),
      });
      await response.body?.cancel();
      if (response.status === 200) return;
    } catch { /* Wait for the owned listener only. */ }
    await pause(75, undefined, { signal });
  } while (performance.now() < deadline);
  throw new Error("Unhealthy local listener: " + port);
}

export async function measure(backend) {
  assert.ok(["typescript", "rust"].includes(backend));
  assert.equal(process.platform, "linux");
  assert.equal(process.env.NODE_ENV, "production");
  assert.equal(process.env.BENCHMARK_SOURCE_REVISION, revision);
  assert.ok(existsSync("/.dockerenv") && existsSync("server.js"));
  validateIsolation(snapshotContainerResources());
  const epochMs = Number(process.env.BENCHMARK_EPOCH_MS);
  assert.ok(Number.isSafeInteger(epochMs) && epochMs > 0);
  const imageId = process.env.BENCHMARK_IMAGE_ID;
  assert.match(imageId, /^sha256:[a-f0-9]{64}$/);

  const directory = mkdtempSync(join(tmpdir(), "player-search-benchmark-"));
  const native = backend === "rust";
  let record;
  const controller = new AbortController();
  const cancel = () => controller.abort();
  process.on("SIGTERM", cancel);
  process.on("SIGINT", cancel);
  const groups = [];

  try {
    await createSearchFixture(directory, epochMs, rowsPerMode);
    const child = spawn(process.execPath, ["scripts/start-web.mjs"], {
      env: { ...process.env, WEB_BACKGROUND_WORKERS: "false",
        PORT: "3000", HOSTNAME: "127.0.0.1", RUST_API_BIND: "127.0.0.1:3001",
        PLAYER_SEARCH_API_UPSTREAM: native ? "web:3001" : "web:3000" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    record = { child, exited: false, error: null, startup: [], jobs: [] };
    record.closed = new Promise(resolve => {
      child.once("error", error => { record.error = error; });
      child.once("close", (code, signal) => { record.exited = true; resolve({ code, signal }); });
    });
    for (const stream of [child.stdout, child.stderr]) {
      const collect = diagnosticStream(record);
      stream.on("data", chunk => { process.stderr.write(chunk); collect(chunk); });
    }
    await waitForWeb(3000, record, controller.signal);
    if (native) await waitForWeb(3001, record, controller.signal);
    const root = `http://127.0.0.1:${native ? 3001 : 3000}/api/player/search`;
    const readyAt = performance.now();
    let requestId = 0;
    async function sample(input) {
      const query = new URLSearchParams({ name: input.name, mode: input.mode });
      const id = requestId++;
      const ip = `198.18.${Math.floor(id / 250)}.${1 + id % 250}`;
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]);
      const before = throttleCounters();
      const started = performance.now();
      const response = await fetch(`${root}?${query}`, { signal, headers: { "x-real-ip": ip } });
      // Parse and validate after reading the response bytes so JSON checks
      // and canonical hashing are outside the measured interval.
      const bytes = await response.arrayBuffer();
      const totalMs = performance.now() - started;
      const after = throttleCounters();
      const parsed = await inspectResponse(new Response(bytes, { status: response.status, headers: response.headers }), input);
      return { ...parsed, totalMs, startedAfterReadyMs: started - readyAt,
        throttledPeriods: after.periods - before.periods, throttledTimeUs: after.timeUs - before.timeUs };
    }

    for (const input of cases) {
      const first = await sample(input);
      const samples = [];
      for (let i = 0; i < iterations; i++) {
        await pause(125, undefined, { signal: controller.signal });
        const result = await sample(input);
        assert.equal(result.hash, first.hash);
        samples.push(result);
      }
      groups.push({ input, first, samples, http: distribution(samples.map(value => value.totalMs)) });
    }
  } finally {
    if (record) await stopOwnedChild(record);
    process.off("SIGTERM", cancel);
    process.off("SIGINT", cancel);
    rmSync(directory, { recursive: true, force: true });
  }
  return { revision, imageId, epochMs, backend, groups, rowsPerMode, iterations,
    containerResources: snapshotContainerResources() };
}
