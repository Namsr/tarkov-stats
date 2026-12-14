import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import { countBracketedReads, verifyEnvelopeDelta } from "./native-host-envelope-evidence.mjs";

const routes = Object.freeze([
  "/healthz",
  "/api/leaderboard?mode=regular&limit=500",
  "/api/leaderboard?mode=pve&limit=500",
  "/api/leaderboard?mode=arena&arenaMode=teamFight&arenaPeriod=before-pve&limit=500",
]);

// The opt-in publications entrypoint does not accept the generic writer pins.
export function syntheticPublicationPins({ image, rev, volume }) {
  assert.match(image, /^sha256:[a-f0-9]{64}$/);
  assert.match(rev, /^[a-f0-9]{40}$/);
  assert.match(volume, /^[a-zA-Z0-9][a-zA-Z0-9_.-]+$/);
  return {
    TARKOVSTATS_NATIVE_PUBLICATIONS_IMAGE_ID: image,
    TARKOVSTATS_NATIVE_PUBLICATIONS_REVISION: rev,
    TARKOVSTATS_NATIVE_PUBLICATIONS_VOLUME: volume,
    TARKOVSTATS_NATIVE_PUBLICATIONS_TIMEOUT_SECONDS: "35",
  };
}

// The caller owns the systemd unit, Docker peers and synthetic WAL. A rejected
// observation must not implicitly stop/unlink those processes or their fences.
export async function rehearseEnvelopeBurst({ request, launchWriter, measureWal, captureSteady, captureWriter, writerStillOwned }) {
  const steady = captureSteady();
  const writerDone = launchWriter();
  let end;
  const completed = writerDone.then(result => ({ result, end: end = performance.now() }), error => ({
    error, end: end = performance.now(),
  }));
  // The actual running OCI PID (not systemd-run's lifetime) opens the observed
  // window. Absence of that PID or shared WAL frames is not a pass.
  let running;
  const readiness = performance.now() + 4000;
  while (end === undefined && performance.now() < readiness) {
    const detected = await captureWriter();
    if (performance.now() >= readiness || end !== undefined) break;
    running = detected;
    if (running) break;
    await delay(25);
  }
  if (!running && end !== undefined) {
    const final = await completed;
    if (final.error) {
      // Do not print command arguments, environment or output; allowlisted
      // exit statuses distinguish wrapper refusal from an unwitnessed success.
      const raw = final.error.code;
      const code = Number.isInteger(raw) && raw >= 0 && raw <= 255 ? String(raw) : "unknown";
      throw new Error("synthetic writer failed before cgroup sampling (exit " + code + ")");
    }
  }
  assert.ok(running, "UNPROVEN: no stable running writer cgroup witnessed");
  const start = performance.now();
  const trafficStop = start + 12_000;
  let previous = { bytes: measureWal(), at: performance.now(), running: writerStillOwned(running) };
  const growth = [];
  const window = [];
  let stopped = false;
  const sampling = (async () => {
    while (!stopped && end === undefined && performance.now() < trafficStop) {
      await delay(5);
      if (stopped || end !== undefined) break;
      const bytes = measureWal();
      const after = { bytes, at: performance.now(), running: writerStillOwned(running) };
      if (previous.running && after.running && after.bytes > previous.bytes && growth.length < 1024) growth.push({
        before: previous.at, after: after.at, bytesBefore: previous.bytes, bytesAfter: after.bytes,
      });
      previous = after;
    }
  })().then(() => null, error => error);
  let issue = 0;
  try {
    await Promise.allSettled(Array.from({ length: 4 }, async () => {
      while (issue < 64 && end === undefined && performance.now() < trafficStop) {
        const path = routes[issue++ % routes.length];
        const from = performance.now();
        const response = await request(path, { timeout: 5000 });
        const to = performance.now();
        window.push({ path, start: from, end: to, status: response.status });
        assert.ok(to - from <= 5500, "internal request missed its deadline");
        assert.equal(response.status, 200, path + " unexpected response");
        if (path === "/healthz") assert.equal(response.body?.service, "rust-api");
        else {
          assert.equal(response.cacheControl, "private, no-store");
          assert.ok(response.body?.meta?.generation > 0);
          assert.ok(Array.isArray(response.body?.top) && response.body.top.length <= 500);
        }
      }
    })).then(results => {
      const failures = results.filter(item => item.status === "rejected");
      if (failures.length) throw new AggregateError(failures.map(item => item.reason), "synthetic Caddy request failed");
    });
  } finally {
    stopped = true;
    const sampleError = await sampling;
    if (sampleError) throw sampleError;
  }

  assert.ok(window.length >= routes.length, "UNPROVEN: not enough traffic during writer");
  assert.ok(end !== undefined || performance.now() < trafficStop, "writer did not finish in the overlap window");
  const final = await Promise.race([completed, delay(Math.max(0, trafficStop - performance.now()), null, { ref: false })]);
  assert.ok(final, "writer missed the reviewed pressure window");
  if (final.error) throw final.error;
  assert.ok(final.end <= trafficStop, "writer missed the reviewed pressure window");
  const writerDelta = countBracketedReads(window, growth, { start, end: final.end });
  const after = captureSteady();
  const pressure = Object.entries(steady).map(([role, before]) => verifyEnvelopeDelta(before, after[role]));
  const times = window.map(read => read.end - read.start).sort((a, b) => a - b);
  return { writer: final.result, proof: { image: running.image, writerCgroup: running.path,
    requests: window.length, bracketedReads: writerDelta, durationMs: Math.round(final.end - start),
    dockerExecInclusiveP95Ms: Math.round(times[Math.ceil(times.length * 0.95) - 1]),
    pressure } };
}
