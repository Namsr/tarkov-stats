import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import test from "node:test";
import { rustBackendBinary } from "./fixtures/rust-seasonal-http.mjs";

const caddy = process.env.CADDY_BIN;
const listen = async server => {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
};
const close = server => new Promise(resolve => {
  server.closeAllConnections();
  server.close(resolve);
});

test("split Caddy topology dials only the selected real native upstream, never a healthy legacy native peer", {
  skip: (!caddy || !existsSync(rustBackendBinary())) && "real Caddy and native backend CLI required",
  timeout: 30000,
}, async t => {
  const directory = mkdtempSync(join(tmpdir(), "rust-caddy-topology-"));
  const old = createServer((_req, res) => res.end("legacy Rust"));
  const split = createServer((_req, res) => res.end("split Rust"));
  let nextHits = 0;
  const next = createServer((_req, res) => { nextHits++; res.end("web"); });
  const admission = createServer((_req, res) => res.end("admission"));
  const reservation = createServer();
  const sockets = [old, split, next, admission];
  let proxy;
  t.after(async () => {
    if (proxy && proxy.exitCode === null) {
      const closed = once(proxy, "close"); proxy.kill(); await closed;
    }
    await Promise.all(sockets.filter(x => x.listening).map(close));
    try { rmSync(directory, { recursive: true, force: true }); } catch { }
  });
  const targets = new Map(await Promise.all(
    ["web:3001", "rust-api:3001", "web:3000", "profile-challenge:3119"]
      .map(async (name, i) => [name, `127.0.0.1:${await listen(sockets[i])}`]),
  ));
  const port = await listen(reservation); await close(reservation);
  const caddyfile = readFileSync("ops/Caddyfile", "utf8")
    .replace("{", "{\n admin off\n persist_config off\n auto_https off\n default_bind 127.0.0.1")
    .replace(/^tarkovstats\.ru, www\.tarkovstats\.ru \{/m, `http://tarkovstats.ru:${port} {`)
    .replace(/^tarkovstats\.online, www\.tarkovstats\.online \{/m, `http://tarkovstats.online:${port} {`);
  const source = join(directory, "Caddyfile");
  writeFileSync(source, caddyfile);
  const env = {
    PATH: process.env.PATH, XDG_DATA_HOME: directory, XDG_CONFIG_HOME: directory, GOMEMLIMIT: "128MiB",
    HOME_SHOWCASE_API_UPSTREAM: "web:3001", LEADERBOARD_API_UPSTREAM: "web:3000",
  };
  const adapted = execFileSync(caddy, ["adapt", "--config", source, "--adapter", "caddyfile"], { env });
  const mapDials = value => {
    if (value && typeof value === "object") {
      if (value.handler === "reverse_proxy") for (const upstream of value.upstreams ?? []) {
        if (targets.has(upstream.dial)) upstream.dial = targets.get(upstream.dial);
      }
      Object.values(value).forEach(mapDials);
    }
  };
  const stage = async target => {
    const raw = execFileSync(rustBackendBinary(), ["stage-caddy-native-upstream", target], { input: adapted, env: { PATH: "" } });
    const data = JSON.parse(raw);
    mapDials(data);
    const file = join(directory, "Caddy.json");
    writeFileSync(file, JSON.stringify(data));
    execFileSync(caddy, ["validate", "--config", file], { env });
    proxy = spawn(caddy, ["run", "--config", file], { env, stdio: ["ignore", "ignore", "pipe"] });
    let logs = "";
    proxy.stderr.on("data", chunk => { logs = `${logs}${chunk}`.slice(-16000); });
    const deadline = Date.now() + 7000;
    while (true) {
      assert.equal(proxy.exitCode, null, logs);
      try { await request("/healthz"); break; }
      catch { assert.ok(Date.now() < deadline, logs); await delay(50); }
    }
  };
  async function request(path) {
    // Node's fetch controls Host itself. The test host is only Caddy's local
    // vhost label, never a remote network destination.
    const { request } = await import("node:http");
    return new Promise((ok, reject) => {
      const req = request({ host: "127.0.0.1", port, path, headers: { Host: "tarkovstats.online" }, timeout: 10000 }, res => {
        let body = "";
        res.on("data", chunk => { body += chunk; });
        res.on("end", () => ok({ status: res.statusCode, body }));
      });
      req.on("error", reject);
      req.on("timeout", () => req.destroy(new Error("proxy fixture timed out")));
      req.end();
    });
  }
  const axis = ["/api/axis-league/statistics?season=current", "/api/axis-league/statistics/"];
  for (const [target, selected, response] of [
    ["rust-api:3001", split, "split Rust"],
    ["web:3001", old, "legacy Rust"],
  ]) {
    await stage(target);
    assert.deepEqual(await request("/api/home/showcase"), { status: 200, body: response });
    assert.deepEqual(await request("/api/leaderboard"), { status: 200, body: "web" });
    assert.deepEqual(await request("/__profile-check"), { status: 200, body: "admission" });
    for (const path of axis) assert.deepEqual(await request(path), { status: 200, body: response });
    await close(selected);
    const before = nextHits;
    for (const path of [...axis, "/api/home/showcase"]) assert.equal((await request(path)).status, 502, path);
    assert.equal(nextHits, before, "no native failure reaches Next");
    const stopped = once(proxy, "close"); proxy.kill(); await stopped;
  }
});
