import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import http from "node:http";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";

const caddy = process.env.CADDY_BIN;
const request = (port, path, host = "tarkovstats.ru", extraHeaders = {}, method = "GET") => new Promise((resolve, reject) => {
  const req = http.request({ host: "127.0.0.1", port, path, method, headers: { Host: host, ...extraHeaders }, timeout: 10000 }, (res) => {
    let body = ""; res.setEncoding("utf8"); res.on("data", (chunk) => { body += chunk; });
    res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body }));
  });
  req.on("error", reject); req.on("timeout", () => req.destroy(new Error("proxy fixture timed out")));
  req.end();
});
async function listen(server, port = 0) {
  server.listen(port, "127.0.0.1"); await once(server, "listening"); return server.address().port;
}
async function close(server) {
  server.closeAllConnections(); await new Promise((resolve) => server.close(resolve));
}

test("production proxy selects the Rust endpoint, bounds each upstream and never retries on Next", {
  skip: !caddy && "Set CADDY_BIN for the real production-proxy integration test", timeout: 40000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "rust-http-proxy-"));
  let nextCount = 0, rustCount = 0, hold = false, fail = false, reset = false;
  const heldNext = [], heldRust = [];
  const handler = (backend, held) => (req, res) => {
    if (backend === "rust") rustCount++; else nextCount++;
    if (backend === "rust" && reset) { req.socket.destroy(); return; }
    if (hold) { held.push(res); return; }
    res.writeHead(backend === "rust" && fail ? 503 : 200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ backend, path: req.url, clientIp: req.headers["x-real-ip"] }));
  };
  const next = http.createServer(handler("next", heldNext));
  const native = http.createServer(handler("rust", heldRust));
  const nextPort = await listen(next), rustPort = await listen(native);
  const probe = http.createServer(); const port = await listen(probe); await close(probe);
  const source = await readFile("ops/Caddyfile", "utf8");
  const config = source.replace("{", `{\n    admin off\n    persist_config off\n    auto_https off\n    default_bind 127.0.0.1`)
    .replaceAll("web:3000", `127.0.0.1:${nextPort}`)
    .replaceAll("web:3001", `127.0.0.1:${rustPort}`)
    .replace(/^tarkovstats\.ru, www\.tarkovstats\.ru \{/m, `http://tarkovstats.ru:${port}, http://www.tarkovstats.ru:${port} {`)
    .replace(/^tarkovstats\.online, www\.tarkovstats\.online \{/m, `http://tarkovstats.online:${port}, http://www.tarkovstats.online:${port} {`);
  await mkdir(join(directory, "data"));
  const path = join(directory, "Caddyfile"); await writeFile(path, config);
  const child = spawn(caddy, ["run", "--config", path, "--adapter", "caddyfile"], {
    cwd: directory, windowsHide: true, stdio: ["ignore", "ignore", "pipe"],
    env: { ...process.env, LEADERBOARD_API_UPSTREAM: `127.0.0.1:${rustPort}`, SEASONAL_API_UPSTREAM: `127.0.0.1:${rustPort}`, HOME_SHOWCASE_API_UPSTREAM: `127.0.0.1:${rustPort}`, HOME_COVERAGE_API_UPSTREAM: `127.0.0.1:${rustPort}`, PROGRESSION_TIMELINE_API_UPSTREAM: `127.0.0.1:${rustPort}`, ARENA_UI_UPSTREAM: `127.0.0.1:${rustPort}`, ARENA_COHORT_API_UPSTREAM: `127.0.0.1:${rustPort}`, ARENA_BATCH_API_UPSTREAM: `127.0.0.1:${rustPort}`, PLAYER_RISK_API_UPSTREAM: `127.0.0.1:${rustPort}`, BASELINE_API_UPSTREAM: `127.0.0.1:${rustPort}`, GOMEMLIMIT: "192MiB",
      APPDATA: directory, XDG_DATA_HOME: directory, XDG_CONFIG_HOME: directory },
  });
  let logs = ""; child.stderr.setEncoding("utf8"); child.stderr.on("data", (chunk) => { logs = `${logs}${chunk}`.slice(-16000); });
  const stopped = once(child, "close");
  t.after(async () => {
    for (const res of [...heldNext, ...heldRust]) res.destroy();
    child.kill(); await stopped;
    await close(next); await close(native);
    assert.equal(dirname(resolve(directory)), resolve(tmpdir()));
    assert.ok(basename(directory).startsWith("rust-http-proxy-"));
    await rm(directory, { recursive: true, force: true });
  });
  const deadline = Date.now() + 10000;
  while (true) {
    assert.equal(child.exitCode, null, logs);
    try { await request(port, "/proxy-ready"); break; } catch { assert.ok(Date.now() < deadline, logs); await delay(20); }
  }
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    for (const path of ["/api/seasonal/cohort?aid=1", "/api/seasonal/cohort/?aid=1", "/api/home/showcase", "/api/home/showcase/?x=1", "/api/home/coverage", "/api/home/coverage/?x=1", "/api/progression/timeline?view=home", "/api/progression/timeline/?x=1&view=home", "/api/progression/timeline?%76iew=%68%6Fme&view=full", "/population/arena", "/average/arena?x=1", "/_rust/arena/hash/tarkov_ui.js", "/api/average?mode=arena", "/api/average?mode=arena&mode=pve", "/api/average?m%6Fde=%61r%65%6Ea", "/api/average/cohort/batch?mode=arena", "/api/average/cohort/batch/?m%6Fde=%61rena&mode=pve", "/api/average/cohort/?mode=arena", "/api/average/cohort?m%6Fde=%61r%65%6Ea&mode=pve", "/api/player/risk", "/api/player/risk/?mode=arena", "/api/player/risk?mode=seasonal", "/api/baseline", "/api/baseline/?mode=arena", "/api/baseline?mode=seasonal"]) {
      const result = await request(port, path, host);
      assert.equal(result.status, 200); assert.equal(JSON.parse(result.body).backend, "rust");
      assert.equal(JSON.parse(result.body).path, path);
      assert.equal(JSON.parse(result.body).clientIp, "127.0.0.1");
      assert.equal(result.headers.server, undefined);
      assert.match(result.headers["strict-transport-security"], /max-age=31536000/);
    }
    for (const path of ["/api/seasonal/profile", "/api/seasonal/cohort-extra", "/api/home/showcase-extra", "/api/home/coverage-extra", "/api/progression/timeline-extra?view=home", "/api/progression/timeline", "/api/progression/timeline?view=full&view=home", "/api/progression/timeline?%76iew&view=home", "/api/progression/timeline?view=home+", "/healthz", "/population/pve", "/api/average", "/api/average/metrics", "/api/average/achievements", "/api/progression/average", "/api/average?mode=pve&mode=arena", "/api/average?mode=&mode=arena", "/api/average?MODE=arena", "/api/average?mode=arenax", "/api/average?mode=arena%20", "/api/average?mode=pve", "/api/average/cohort?mode=pve&mode=arena", "/api/average/cohort?mode=&mode=arena", "/api/average/cohort/batch?mode=pve&mode=arena", "/api/average/cohort/batch-extra?mode=arena", "/api/player/risk-extra", "/api/baseline-extra"]) {
      assert.equal(JSON.parse((await request(port, path, host)).body).backend, "next");
    }
  }
  // The literal, case-sensitive path and the presence of any form-decoded
  // aid key decide admission before the value can be interpreted by Rust.
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    for (const path of [
      "/api/leaderboard",
      "/api/leaderboard?mode=arena&limit=2",
      "/api/leaderboard?AID=1&x=foo%26aid%3D1",
      "/api/leaderboard?notaid=1&aid%3D=1",
      "/api/leaderboard?x=1;aid=2",
    ]) {
      const result = await request(port, path, host);
      assert.equal(result.status, 200, path);
      assert.equal(JSON.parse(result.body).backend, "rust", path);
      assert.equal(JSON.parse(result.body).path, path);
    }
    for (const path of [
      "/api/leaderboard?aid", "/api/leaderboard?aid=", "/api/leaderboard?aid=42",
      "/api/leaderboard?aid=42&aid=", "/api/leaderboard?aid=&aid=42",
      "/api/leaderboard?mode=pve&%61i%64", "/api/leaderboard?%61%69%64=42&mode=pve",
      "/api/leaderboard?x=1&a%69d=42", "/api/leaderboard?x=1;foo&aid=2",
      "/api/leaderboard/rank?aid=42", "/api/leaderboard/", "/api/leaderboards",
      "/api/Leaderboard", "/api/%6ceaderboard",
    ]) {
      const result = await request(port, path, host);
      assert.equal(result.status, 200, path);
      assert.equal(JSON.parse(result.body).backend, "next", path);
    }
    const beforeMethods = rustCount;
    for (const method of ["HEAD", "OPTIONS", "POST"]) {
      assert.equal((await request(port, "/api/leaderboard", host, {}, method)).status, 200);
    }
    assert.equal(rustCount, beforeMethods, "non-GET requests stay on Next");
  }
  const before = nextCount, nativeBefore = rustCount;
  fail = true;
  assert.equal((await request(port, "/api/seasonal/cohort?aid=1")).status, 503);
  assert.equal(rustCount, nativeBefore + 1); assert.equal(nextCount, before);
  assert.equal((await request(port, "/api/average/cohort/batch?mode=arena")).status, 503);
  assert.equal((await request(port, "/api/home/showcase")).status, 503);
  assert.equal((await request(port, "/api/home/coverage")).status, 503);
  assert.equal((await request(port, "/api/progression/timeline?view=home")).status, 503);
  assert.equal(nextCount, before);
  assert.equal((await request(port, "/api/baseline")).status, 503);
  assert.equal(nextCount, before);
  assert.equal((await request(port, "/api/player/risk")).status, 503);
  assert.equal((await request(port, "/api/leaderboard")).status, 503);
  assert.equal(nextCount, before);
  fail = false; reset = true;
  assert.equal((await request(port, "/api/player/risk")).status, 502);
  assert.equal((await request(port, "/api/baseline")).status, 502);
  assert.equal((await request(port, "/api/seasonal/cohort?aid=1")).status, 502);
  assert.equal((await request(port, "/api/home/showcase")).status, 502);
  assert.equal((await request(port, "/api/leaderboard")).status, 502);
  assert.equal(nextCount, before); reset = false;

  for (const path of ["/api/player/risk", "/api/baseline", "/population/arena", "/api/seasonal/cohort", "/api/home/showcase", "/api/average?mode=arena"]) {
    const result = await request(port, path, "tarkovstats.online", { RSC: "1", "Next-Router-Prefetch": "1" });
    assert.equal(result.status, 200);
    assert.equal(JSON.parse(result.body).backend, "rust", "prefetch admission must not reroute native paths to Next");
  }

  // The two real upstream addresses have separate 32-request bounds. Confirm
  // the mixed limit instead of retaining the former one-address global claim.
  hold = true;
  const heldPaths = ["/api/seasonal/cohort", "/api/home/showcase", "/api/average?mode=arena", "/population/arena", "/_rust/arena/hash/tarkov_ui.js"];
  const heldRequests = Array.from({ length: 32 }, (_, i) => request(port, heldPaths[i % heldPaths.length], i % 2 ? "tarkovstats.online" : "tarkovstats.ru"));
  const nextRequests = Array.from({ length: 32 }, (_, i) => request(port, i % 2 ? "/api/average?mode=pve" : "/api/seasonal/profile", i % 2 ? "tarkovstats.online" : "tarkovstats.ru"));
  while (heldRust.length !== 32 || heldNext.length !== 32) {
    assert.ok(Date.now() < deadline + 10000, `mixed admission did not fill both pools: ${heldRust.length}/${heldNext.length} ${logs}`);
    await delay(10);
  }
  assert.equal((await request(port, "/api/seasonal/cohort")).status, 503);
  assert.equal((await request(port, "/api/seasonal/profile")).status, 503);
  assert.equal((await request(port, "/api/average?mode=pve")).status, 503);
  hold = false;
  for (const res of [...heldNext, ...heldRust]) { res.writeHead(200); res.end("released"); }
  for (const result of await Promise.all([...heldRequests, ...nextRequests])) assert.equal(result.status, 200);

  await close(native);
  const refused = await Promise.all([
    request(port, "/api/leaderboard"),
    request(port, "/api/player/risk"), request(port, "/api/baseline"), request(port, "/api/seasonal/cohort"), request(port, "/api/progression/timeline?view=home"),
  ]);
  assert.deepEqual(refused.map(response => response.status), [502, 502, 502, 502, 502]);
  assert.equal(nextCount, before + 32);
  // Enter handle_errors on refused dial first, then accept and reset. A GET
  // retry policy here would replay after the application accepted this request.
  reset = true;
  const acceptedBefore = rustCount;
  const resumed = new Promise((resolve, reject) => {
    setTimeout(() => listen(native, rustPort).then(resolve, reject), 650);
  });
  const afterRefused = await request(port, "/api/home/coverage");
  await resumed;
  assert.equal(afterRefused.status, 502);
  assert.equal(rustCount, acceptedBefore + 1, "no replay after refused dial recovers to a connected reset");
  assert.equal(nextCount, before + 32, "refused native APIs never fall back to Next");
  reset = false;
  const recoveredHome = await request(port, "/api/home/coverage");
  assert.equal(recoveredHome.status, 200);
  assert.equal((await request(port, "/api/progression/timeline?view=home")).status, 200);
  const recovered = await request(port, "/api/seasonal/cohort");
  assert.equal(recovered.status, 200); assert.equal(JSON.parse(recovered.body).backend, "rust");
});


test("population API routing is independent and preserves first-mode semantics", {
  skip: !caddy && "Set CADDY_BIN for the real production-proxy integration test", timeout: 60000,
}, async t => {
  const directory = await mkdtemp(join(tmpdir(), "rust-population-proxy-"));
  let failing = false, nextCount = 0, nativeCount = 0;
  const heldPrefetches = [];
  const next = http.createServer((req, res) => {
    nextCount++;
    if (req.url === "/saturate-next-prefetch") { heldPrefetches.push(res); return; }
    res.end(JSON.stringify({ backend: "next", path: req.url }));
  });
  const native = http.createServer((req, res) => { nativeCount++; res.writeHead(failing ? 503 : 200); res.end(JSON.stringify({ backend: "rust", path: req.url })); });
  const nextPort = await listen(next), rustPort = await listen(native);
  const probe = http.createServer(), port = await listen(probe); await close(probe);
  const source = await readFile("ops/Caddyfile", "utf8");
  const config = source.replace("{", "{\n admin off\n persist_config off\n auto_https off\n default_bind 127.0.0.1")
    .replaceAll("web:3000", `127.0.0.1:${nextPort}`)
    .replace(/^tarkovstats\.ru, www\.tarkovstats\.ru \{/m, `http://tarkovstats.ru:${port} {`)
    .replace(/^tarkovstats\.online, www\.tarkovstats\.online \{/m, `http://tarkovstats.online:${port} {`);
  const file = join(directory, "Caddyfile"); await writeFile(file, config);
  const env = { ...process.env };
  delete env.HOME_COVERAGE_API_UPSTREAM;
  delete env.PROGRESSION_TIMELINE_API_UPSTREAM;
  delete env.ARENA_COHORT_API_UPSTREAM;
  delete env.ARENA_BATCH_API_UPSTREAM;
  delete env.PLAYER_RISK_API_UPSTREAM;
  delete env.BASELINE_API_UPSTREAM;
  const child = spawn(caddy, ["run", "--config", file, "--adapter", "caddyfile"], {
    cwd: directory, windowsHide: true, stdio: ["ignore", "ignore", "pipe"],
    env: { ...env, PERSISTENT_POPULATION_API_UPSTREAM: `127.0.0.1:${rustPort}`,
      AXIS_STATISTICS_API_UPSTREAM: `127.0.0.1:${rustPort}`, ARENA_UI_UPSTREAM: `127.0.0.1:${nextPort}`,
      SEASONAL_API_UPSTREAM: `127.0.0.1:${nextPort}`, HOME_SHOWCASE_API_UPSTREAM: `127.0.0.1:${nextPort}`,
      APPDATA: directory, XDG_CONFIG_HOME: directory, XDG_DATA_HOME: directory },
  });
  let logs = ""; child.stderr.on("data", value => { logs = (logs + value).slice(-16000); });
  const stopped = once(child, "close");
  t.after(async () => { for (const res of heldPrefetches) res.destroy(); child.kill(); await stopped; await close(next); await close(native);
    assert.equal(dirname(resolve(directory)), resolve(tmpdir())); assert.ok(basename(directory).startsWith("rust-population-proxy-"));
    await rm(directory, { recursive: true, force: true }); });
  const deadline = Date.now() + 15000;
  while (true) { assert.equal(child.exitCode, null, logs); try { await request(port, "/proxy-ready"); break; } catch { assert.ok(Date.now() < deadline, logs); await delay(20); } }
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    const response = await request(port, "/api/home/coverage", host);
    assert.equal(JSON.parse(response.body).backend, "next", "coverage defaults to Next");
    assert.equal(JSON.parse((await request(port, "/api/progression/timeline?view=home", host)).body).backend, "next");
    for (const path of ["/api/player/risk", "/api/player/risk/?mode=pve", "/api/baseline", "/api/baseline/?mode=pve", "/api/average/cohort?mode=arena", "/api/average/cohort/?m%6Fde=%61rena&mode=pve", "/api/average/cohort/batch?mode=arena"]) {
      const cohort = await request(port, path, host);
      assert.deepEqual(JSON.parse(cohort.body), { backend: "next", path });
    }
  }
  const families = ["/api/average", "/api/average/metrics", "/api/average/achievements", "/api/progression/average"];
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    for (const path of families) {
      for (const suffix of ["", "/"]) {
        for (const query of ["", "?mode=regular", "?mode=pve", "?mode=pve&mode=arena", "?m%6Fde=%70v%65"]) {
          const result = await request(port, path + suffix + query, host); assert.equal(JSON.parse(result.body).backend, "rust", path + suffix + query);
        }
        for (const query of ["?mode=", "?mode=seasonal", "?mode=arena", "?mode=invalid&mode=pve", "?mode=pve%20"]) {
          const result = await request(port, path + suffix + query, host); assert.equal(JSON.parse(result.body).backend, "next", path + suffix + query);
        }
      }
    }
    for (const path of ["/population/pve", "/population/regular", "/api/average-extra?mode=pve"]) assert.equal(JSON.parse((await request(port, path, host)).body).backend, "next", path);
    assert.equal(JSON.parse((await request(port, "/api/axis-league/statistics", host)).body).backend, "rust");
  }
  const before = nextCount, nativeBefore = nativeCount; failing = true;
  assert.equal((await request(port, "/api/average?mode=pve")).status, 503);
  assert.equal(nextCount, before); assert.equal(nativeCount, nativeBefore + 1);

  const prefetch = { RSC: "1", "Next-Router-Prefetch": "1" };
  const parked = Array.from({ length: 8 }, () => request(port, "/saturate-next-prefetch", "tarkovstats.ru", prefetch));
  const arena = "/api/average/cohort/?mode=arena";
  try {
    while (heldPrefetches.length !== 8) { assert.ok(Date.now() < deadline, "prefetch admission did not fill"); await delay(10); }
    const compact = "/api/progression/timeline?%76iew=%68%6Fme&view=full";
    for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
      for (const path of [compact, arena]) {
        assert.equal((await request(port, path, host, prefetch)).status, 503);
        assert.deepEqual(JSON.parse((await request(port, path, host)).body), { backend: "next", path });
      }
    }
  } finally {
    for (const res of heldPrefetches) res.end("released");
    await Promise.all(parked);
  }
  await close(next);
  const resumed = new Promise((resolve, reject) => setTimeout(() => listen(next, nextPort).then(resolve, reject), 650));
  const recovered = await request(port, arena, "tarkovstats.online");
  await resumed;
  assert.deepEqual(JSON.parse(recovered.body), { backend: "next", path: arena });
  assert.equal(nativeCount, nativeBefore + 1, "disabled Arena must not be sent to native after a refused Next dial");
  await close(native);
  const nextAfter = nextCount;
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    for (const path of ["/api/axis-league/statistics?season=current", "/api/axis-league/statistics/"]) {
      assert.equal((await request(port, path, host)).status, 502, path);
    }
  }
  assert.equal(nextCount, nextAfter, "refused AXIS must never reach Next");

});

test("Seasonal population selector is independent, bounded and never falls back", {
  skip: !caddy && "Set CADDY_BIN for the real production-proxy integration test", timeout: 60000,
}, async t => {
  const directory = await mkdtemp(join(tmpdir(), "rust-seasonal-population-proxy-"));
  let hold = false, fail = false, reset = false, nextCount = 0, nativeCount = 0;
  const held = [];
  const next = http.createServer((req, res) => { nextCount++; res.end(JSON.stringify({ backend: "next" })); });
  const native = http.createServer((req, res) => { nativeCount++; if (reset) { req.socket.destroy(); return; } if (hold) { held.push(res); return; } res.writeHead(fail ? 503 : 200); res.end(JSON.stringify({ backend: "rust" })); });
  const nextPort = await listen(next), rustPort = await listen(native);
  const probe = http.createServer(), port = await listen(probe); await close(probe);
  const source = await readFile("ops/Caddyfile", "utf8");
  const config = source.replace("{", "{\n admin off\n persist_config off\n auto_https off\n default_bind 127.0.0.1")
    .replaceAll("web:3000", `127.0.0.1:${nextPort}`)
    .replace(/^tarkovstats\.ru, www\.tarkovstats\.ru \{/m, `http://tarkovstats.ru:${port} {`)
    .replace(/^tarkovstats\.online, www\.tarkovstats\.online \{/m, `http://tarkovstats.online:${port} {`);
  const file = join(directory, "Caddyfile"); await writeFile(file, config);
  const child = spawn(caddy, ["run", "--config", file, "--adapter", "caddyfile"], {
    cwd: directory, windowsHide: true, stdio: ["ignore", "ignore", "pipe"],
    env: { ...process.env, SEASONAL_POPULATION_API_UPSTREAM: `127.0.0.1:${rustPort}`,
      PERSISTENT_POPULATION_API_UPSTREAM: `127.0.0.1:${nextPort}`, SEASONAL_API_UPSTREAM: `127.0.0.1:${nextPort}`,
      ARENA_UI_UPSTREAM: `127.0.0.1:${nextPort}`, AXIS_STATISTICS_API_UPSTREAM: `127.0.0.1:${nextPort}`,
      APPDATA: directory, XDG_CONFIG_HOME: directory, XDG_DATA_HOME: directory },
  });
  let logs = ""; child.stderr.on("data", value => { logs = (logs + value).slice(-16000); });
  const stopped = once(child, "close");
  t.after(async () => { for (const res of held) res.destroy(); child.kill(); await stopped; await close(next); await close(native);
    assert.equal(dirname(resolve(directory)), resolve(tmpdir())); assert.ok(basename(directory).startsWith("rust-seasonal-population-proxy-"));
    await rm(directory, { recursive: true, force: true }); });
  const deadline = Date.now() + 15000;
  while (true) { assert.equal(child.exitCode, null, logs); try { await request(port, "/proxy-ready"); break; } catch { assert.ok(Date.now() < deadline, logs); await delay(20); } }
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    for (const path of ["/api/seasonal/average", "/api/seasonal/average/?cycle=x", ...["/api/average/metrics", "/api/average/achievements", "/api/progression/average"].flatMap(path => [path + "?mode=seasonal", path + "/?m%6Fde=%73easona%6C&mode=pve"])]) {
      assert.equal(JSON.parse((await request(port, path, host)).body).backend, "rust", path);
    }
    for (const path of ["/api/seasonal/cohort", "/api/seasonal/average-extra", "/population/pvp-season", "/api/average?mode=seasonal", "/api/average/metrics", "/api/average/metrics?mode=pve&mode=seasonal", "/api/average/metrics?mode=&mode=seasonal", "/api/average/metrics?mode=seasonal%20"]) {
      assert.equal(JSON.parse((await request(port, path, host)).body).backend, "next", path);
    }
  }
  const before = nextCount, nativeBefore = nativeCount; fail = true;
  assert.equal((await request(port, "/api/seasonal/average?cycle=x")).status, 503);
  assert.equal(nextCount, before); assert.equal(nativeCount, nativeBefore + 1); fail = false;
  hold = true;
  const pending = Array.from({ length: 32 }, (_, i) => request(port, i % 2 ? "/api/seasonal/average?cycle=x" : "/api/average/metrics?mode=seasonal", i % 2 ? "tarkovstats.online" : "tarkovstats.ru"));
  const fillDeadline = Date.now() + 10000;
  while (held.length !== 32) { assert.ok(Date.now() < fillDeadline, `held ${held.length}: ${logs}`); await delay(10); }
  assert.equal((await request(port, "/api/seasonal/average?cycle=x")).status, 503);
  assert.equal((await request(port, "/api/average/metrics?mode=seasonal")).status, 503);
  assert.equal(JSON.parse((await request(port, "/api/seasonal/cohort")).body).backend, "next");
  hold = false; for (const res of held) res.end("released");
  for (const result of await Promise.all(pending)) assert.equal(result.status, 200);
  await close(native);
  const priorNext = nextCount, priorNative = nativeCount; reset = true;
  const resumed = new Promise((resolve, reject) => setTimeout(() => listen(native, rustPort).then(resolve, reject), 650));
  const afterRefused = await request(port, "/api/seasonal/average?cycle=x");
  await resumed;
  assert.equal(afterRefused.status, 502);
  assert.equal(nativeCount, priorNative + 1, "connected reset must not replay the request");
  assert.equal(nextCount, priorNext, "refused Seasonal dial must never fall back to Next");
  reset = false;
  assert.equal(JSON.parse((await request(port, "/api/seasonal/average?cycle=x")).body).backend, "rust");
});

// Exercise the search selector against the actual production Caddyfile without a load test.
test("production proxy routes player search independently on both hosts", {
  skip: !caddy && "Set CADDY_BIN for the real production-proxy integration test", timeout: 30000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "rust-search-proxy-"));
  let nextCount = 0, rustCount = 0, fail = false, nativeClosed = false;
  const next = http.createServer((req, res) => { nextCount++; res.end("next"); });
  const native = http.createServer((req, res) => { rustCount++; res.writeHead(fail ? 503 : 200); res.end("rust"); });
  const nextPort = await listen(next), rustPort = await listen(native);
  const probe = http.createServer(); const port = await listen(probe); await close(probe);
  const source = await readFile("ops/Caddyfile", "utf8");
  const config = source.replace("{", `{\n    admin off\n    persist_config off\n    auto_https off\n    default_bind 127.0.0.1`)
    .replaceAll("web:3000", `127.0.0.1:${nextPort}`)
    .replace(/^tarkovstats\.ru, www\.tarkovstats\.ru \{/m, `http://tarkovstats.ru:${port}, http://www.tarkovstats.ru:${port} {`)
    .replace(/^tarkovstats\.online, www\.tarkovstats\.online \{/m, `http://tarkovstats.online:${port}, http://www.tarkovstats.online:${port} {`);
  await mkdir(join(directory, "data"));
  const path = join(directory, "Caddyfile"); await writeFile(path, config);
  const child = spawn(caddy, ["run", "--config", path, "--adapter", "caddyfile"], {
    cwd: directory, windowsHide: true, stdio: ["ignore", "ignore", "pipe"],
    env: { ...process.env, PLAYER_SEARCH_API_UPSTREAM: `127.0.0.1:${rustPort}`, PROFILE_CHALLENGE_UPSTREAM: `127.0.0.1:${nextPort}`, APPDATA: directory, XDG_DATA_HOME: directory, XDG_CONFIG_HOME: directory },
  });
  let logs = ""; child.stderr.setEncoding("utf8"); child.stderr.on("data", chunk => { logs += chunk; });
  const stopped = once(child, "close");
  t.after(async () => {
    child.kill(); await stopped; await close(next); if (!nativeClosed) await close(native);
    assert.equal(dirname(resolve(directory)), resolve(tmpdir()));
    assert.ok(basename(directory).startsWith("rust-search-proxy-"));
    await rm(directory, { recursive: true, force: true });
  });
  const deadline = Date.now() + 10000;
  while (true) {
    assert.equal(child.exitCode, null, logs);
    try { await request(port, "/proxy-ready"); break; } catch { assert.ok(Date.now() < deadline, logs); await delay(20); }
  }
  for (const host of ["tarkovstats.ru", "tarkovstats.online"]) {
    for (const url of ["/api/player/search?name=abc", "/api/player/search/?name=abc"]) {
      const response = await request(port, url, host);
      assert.equal(response.status, 200); assert.equal(response.body, "rust");
    }
    assert.equal((await request(port, "/api/player/search-extra", host)).body, "next");
    assert.equal((await request(port, "/api/player/search?name=abc", host, { RSC: "1", "Next-Router-Prefetch": "1" })).body, "rust");
  }
  const before = nextCount, nativeBefore = rustCount;
  fail = true;
  assert.equal((await request(port, "/api/player/search?name=abc")).status, 503);
  assert.equal(rustCount, nativeBefore + 1); assert.equal(nextCount, before);
  await close(native); nativeClosed = true;
  assert.equal((await request(port, "/api/player/search?name=abc")).status, 502);
  assert.equal(nextCount, before);
});
