import assert from "node:assert/strict";
import { execFile, spawnSync } from "node:child_process";
import { promisify } from "node:util";
import { randomBytes } from "node:crypto";
import { lstatSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { assertRankReadback, assertRankPolicyFailsClosed } from "./rust-rank-readback.mjs";

const CADDY = "caddy@sha256:040e9f7480b80b6d4a7e5013a21159b950a63dcbdb956e38abe2387fb28d9ec0";
const exec = promisify(execFile);
const LABEL = "org.tarkovstats.synthetic-rank-readback";
const transport = "exec 3<>/dev/tcp/rank-edge/$1; "
  + "printf 'GET %s HTTP/1.1\\r\\nHost: rank-fixture.invalid\\r\\nAccept: application/json\\r\\nConnection: close\\r\\n\\r\\n' \"$2\" >&3; "
  + "head -c \"$3\" <&3";
const parse = `import http.client, io, json, sys
class Wire:
    def makefile(self, *_):
        return io.BytesIO(sys.stdin.buffer.read())
response = http.client.HTTPResponse(Wire())
response.begin()
body = response.read(int(sys.argv[1]) + 1)
if len(body) > int(sys.argv[1]):
    raise ValueError("fixture response exceeded cap")
kind = response.getheader("Content-Type","").split(";",1)[0].strip().lower()
if sys.argv[2] == "admission":
    if kind != "text/plain" or body != b"ok":
        raise ValueError("unexpected synthetic admission health response")
    value = {"admission":"ok"}
else:
    value = json.loads(body)
print(json.dumps({"status":response.status,"proxy":response.getheader("X-Tarkov-Rank-Fixture"),
    "cacheControl":response.getheader("Cache-Control"),
    "averageSource":response.getheader("X-Average-Source"),
    "averageGeneration":response.getheader("X-Average-Generation"),
    "averageGeneratedAt":response.getheader("X-Average-Generated-At"),
    "statisticsGeneratedAt":response.getheader("X-Statistics-Generated-At"),"body":value}))
`;
export function decodeRankHttp(wire, cliEnv, cap = 262144, admission = false) {
  assert.ok(cap === 262144 || cap === 2 * 1024 * 1024);
  assert.ok(wire.length <= cap, "rank fixture wire response exceeded limit");
  const parsed = spawnSync("python3", ["-I", "-c", parse, String(cap), admission ? "admission" : "json"], { env: cliEnv, timeout: 1000, input: wire,
    encoding: "utf8", maxBuffer: 2 * cap });
  if (parsed.error) throw parsed.error;
  assert.equal(parsed.status, 0, parsed.stderr);
  const reply = JSON.parse(parsed.stdout);
  assert.equal(reply.proxy, "native");
  return reply;
}

export function rankCaddyfile(envelope = false) {
  return "{\n admin off\n persist_config off\n auto_https off\n}\n"
    + "http://rank-fixture.invalid:8080 {\n header X-Tarkov-Rank-Fixture native\n reverse_proxy /healthz rank-site:3001\n reverse_proxy /api/leaderboard rank-site:3001\n"
    + (envelope ? " reverse_proxy /__health rank-admission:3119\n reverse_proxy /api/average rank-site:3001\n reverse_proxy /api/progression/average rank-site:3001\n" : "")
    + "}\n"
    + (envelope ? "" : "http://rank-fixture.invalid:8081 {\n header X-Tarkov-Rank-Fixture native\n reverse_proxy /healthz rank-mismatch:3001\n reverse_proxy /api/leaderboard rank-mismatch:3001\n}\n");
}

// The private resource fixture still starts the real admission binary. Match
// its key validation and known-host constraints without needing credentials
// or a provider. The fixture alias is used only for the public-health check.
export function syntheticEnvelopeAdmissionSettings() {
  return {
    PROFILE_ADMISSION_BIND: "0.0.0.0:3119", PROFILE_CHALLENGE_HOSTS: "tarkovstats.ru",
    PROFILE_ADMISSION_PROXY_KEY: randomBytes(32).toString("hex"),
    PROFILE_CHALLENGE_SIGNING_KEY: randomBytes(32).toString("hex"),
    TURNSTILE_SITE_KEY: "synthetic-site-key-only", TURNSTILE_SECRET_KEY: "synthetic-secret-key-only",
  };
}

export async function assertRankThroughHostedCaddy({ docker, image, volume, nonce, scratch, cycle, receipt, cliEnv }) {
  return withRankThroughHostedCaddy({ docker, image, volume, nonce, scratch, cycle, cliEnv }, async ({ request }) => {
    assert.equal(await assertRankReadback(path => request("8080", path), receipt, { cycle, arpSeason: "initial" }), 13);
    await assertRankPolicyFailsClosed(path => request("8081", path));
  });
}

export async function withRankThroughHostedCaddy({ docker, image, volume, nonce, scratch, cycle, cliEnv, envelope = false }, work) {
  const project = "native-rank-preview-" + nonce;
  assert.match(nonce, /^[0-9a-f]{16}$/);
  assert.equal(volume, "native-rank-test-" + nonce);
  assert.equal(docker("volume", "inspect", "--format", '{{index .Labels "org.tarkovstats.synthetic-rank-fixture"}}', volume), nonce);
  // The earlier split smoke already loaded this digest. This gate never
  // pulls/tags and has no access to a live, external or private image alias.
  const caddyImage = docker("image", "inspect", "--format", "{{.Id}}", CADDY);
  assert.match(caddyImage, /^sha256:[0-9a-f]{64}$/);
  const caddyfile = join(scratch, "Caddyfile-rank-review");
  writeFileSync(caddyfile, rankCaddyfile(envelope), { flag: "wx", mode: 0o644 });
  const caddyfileId = lstatSync(caddyfile);
  const network = project + "-net";
  const common = ["--pull", "never", "--network", network, "--label", LABEL + "=" + nonce, "--read-only",
    "--cap-drop", "ALL", "--security-opt", "no-new-privileges:true", "--pids-limit", "128",
    ...(!envelope ? ["--memory", "512m", "--memory-swap", "768m", "--cpus", "0.5"] : []),
    "--tmpfs", "/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777"];
  const names = [];
  function ownContainer(name) {
    const ids = docker("container", "ls", "--all", "--no-trunc", "--filter", "name=^/" + name + "$", "--format", "{{.ID}}");
    if (!ids) return null;
    assert.match(ids, /^[0-9a-f]{64}$/);
    const info = JSON.parse(docker("container", "inspect", ids))[0];
    assert.equal(info.Id, ids);
    assert.equal(info.Name, "/" + name);
    assert.equal(info.Config.Labels[LABEL], nonce);
    return info;
  }
  function launch(role, containerImage, options, args = []) {
    const name = project + "-" + role;
    assert.equal(ownContainer(name), null, "refuse to reuse a fixture role");
    names.push(name); // Also reconcile owned outcomes if create times out.
    const id = docker("create", "--name", name, ...common, ...options, containerImage, ...args);
    assert.match(id, /^[0-9a-f]{64}$/);
    docker("start", id);
    const spec = ownContainer(name);
    assert.equal(spec.Id, id);
    assert.equal(spec.Image, containerImage);
    assert.equal(spec.State.Running, true);
    assert.deepEqual(Object.keys(spec.HostConfig.PortBindings ?? {}), []);
    assert.deepEqual(Object.keys(spec.NetworkSettings.Networks), [network]);
    assert.equal(spec.HostConfig.ReadonlyRootfs, true);
    return id;
  }
  const readers = {
    LEADERBOARD_ENABLED: "true", LEADERBOARD_ACTIVITY_CUTOFF_MS: "0", LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS: "0",
    LEADERBOARD_REGULAR_MINIMUM_RAIDS: "6", LEADERBOARD_PVE_MINIMUM_RAIDS: "6", LEADERBOARD_SEASONAL_MINIMUM_RAIDS: "6",
    LEADERBOARD_ARENA_MINIMUM_MATCHES: "6", LEADERBOARD_LAST_HERO_MINIMUM_MATCHES: "6",
    LEADERBOARD_ARP_SEASON_ID: "initial", LEADERBOARD_ARP_SEASON_CONFIRMED: "true",
    SEASONAL_CYCLE_ID: cycle, SEASONAL_ENABLED: "true", SEASONAL_STARTS_AT: "2020-01-01",
    SEASONAL_UPSTREAM_CONTRACT: "direct_profile", SQLITE_PATH: "/data/players.db",
    PROGRESSION_SQLITE_PATH: "/data/progression.db", LEADERBOARD_SQLITE_PATH: "/data/leaderboards.db",
  };
  const settings = values => Object.entries(values).flatMap(([key, value]) => ["--env", key + "=" + value]);
  function reader(alias, values, budget = []) {
    const id = launch(alias, image, ["--network-alias", "rank-" + alias, "--user", "1001:1001", ...budget,
      "--mount", "type=volume,source=" + volume + ",target=/data,volume-nocopy", ...settings(values)]);
    const readerSpec = JSON.parse(docker("container", "inspect", id))[0];
    assert.equal(readerSpec.Config.User, "1001:1001");
    const data = readerSpec.Mounts.filter(mount => mount.Destination === "/data");
    assert.equal(data.length, 1);
    assert.deepEqual([data[0].Type, data[0].Name, data[0].RW], ["volume", volume, true]);
    return id;
  }
  const existsNetwork = () => docker("network", "ls", "--format", "{{.Name}}").split("\n").includes(network);
  assert.equal(existsNetwork(), false);
  let canOwnNetwork = false;
  let failure, result;
  try {
    canOwnNetwork = true;
    docker("network", "create", "--internal", "--label", LABEL + "=" + nonce, network);
    const spec = JSON.parse(docker("network", "inspect", network))[0];
    assert.equal(spec.Labels[LABEL], nonce);
    assert.equal(spec.Internal, true);
    assert.equal(spec.Driver, "bridge");
    const site = reader("site", { ...readers, ...(envelope ? { RUST_COHORT_BIN: "/app/tarkov-cohort-worker",
      RUST_REQUIRE_COHORT_CONTRACT: "true", AVERAGE_PUBLICATIONS_ENABLED: "true",
      AVERAGE_PUBLICATION_SQLITE_PATH: "/data/average-publications.db" } : {}) }, envelope
      ? ["--cgroup-parent", "tarkovstats-http.slice", "--memory", "768m", "--memory-swap", "1024m", "--oom-score-adj", "-500", "--cpus", "1"] : []);
    let admission;
    if (envelope) {
      admission = launch("admission", image, ["--network-alias", "rank-admission", "--user", "1001:1001",
        "--cgroup-parent", "tarkovstats.slice", "--memory", "96m", "--memory-swap", "128m",
        ...settings(syntheticEnvelopeAdmissionSettings())], ["serve-profile-admission"]);
    } else reader("mismatch", { ...readers, LEADERBOARD_ACTIVITY_CUTOFF_MS: "1" });
    const probe = launch("probe", image, ["--user", "1001:1001", "--entrypoint", "/bin/sleep",
      ...(envelope ? ["--memory", "64m", "--memory-swap", "64m", "--pids-limit", "64"] : [])], ["infinity"]);
    assert.equal(docker("exec", probe, "/bin/bash", "-ec",
      "test \"$(id -u)\" = 1001; if command -v node >/dev/null; then exit 1; fi; id -u"), "1001");
    const caddy = launch("caddy", caddyImage, ["--network-alias", "rank-edge", "--cap-add", "NET_BIND_SERVICE",
      ...(envelope ? ["--cgroup-parent", "tarkovstats.slice", "--memory", "256m", "--memory-swap", "512m"] : []),
      "--tmpfs", "/config", "--tmpfs", "/data", "--mount", "type=bind,source=" + caddyfile + ",target=/etc/caddy/Caddyfile,readonly",
      "--entrypoint", "caddy"], ["run", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"]);

    async function ask(port, path) {
      assert.ok(port === "8080" || (!envelope && port === "8081"));
      assert.match(path, envelope
        ? /^\/(?:healthz|__health|api\/(?:leaderboard|average|progression\/average)\?[A-Za-z0-9%._~+&=:-]{1,512})$/
        : /^\/(?:healthz|api\/leaderboard\?[A-Za-z0-9%._~+&=:-]{1,512})$/);
      const cap = envelope ? 2 * 1024 * 1024 : 262144;
      const wire = await exec("docker", ["--host", "unix:///var/run/docker.sock", "exec", probe,
        "/bin/bash", "-ec", transport, "request", port, path, String(cap + 1)],
      { env: cliEnv, timeout: 5000, encoding: "buffer", maxBuffer: cap + 1 });
      return decodeRankHttp(wire.stdout, cliEnv, cap, path === "/__health");
    }
    for (const port of envelope ? ["8080"] : ["8080", "8081"]) {
      let up = false;
      const deadline = Date.now() + 15000;
      while (Date.now() < deadline) {
        try {
          const response = await ask(port, "/healthz");
          if (response.status === 200 && response.body?.service === "rust-api") { up = true; break; }
        }
        catch { /* Connection race before both isolated services are ready. */ }
        await delay(150);
      }
      assert.ok(up, "native rank Caddy endpoint did not become ready");
    }
    if (envelope) {
      const deadline = Date.now() + 15000;
      let ready = false;
      while (Date.now() < deadline) {
        try { const health = await ask("8080", "/__health"); if (health.status === 200 && health.body.admission === "ok") { ready = true; break; } }
        catch { /* Wait for private admission to open. */ }
        await delay(150);
      }
      assert.ok(ready, "actual admission process did not become ready through the internal Caddy");
    }
    const inspectPeer = (id, role) => {
      const actual = ownContainer(project + "-" + role);
      assert.equal(actual?.Id, id);
      assert.deepEqual(Object.keys(actual.NetworkSettings.Networks), [network]);
      assert.equal(actual.NetworkSettings.Networks[network].NetworkID, spec.Id);
      return actual;
    };
    result = await work({ request: ask, site, admission, caddy, caddyImage, inspectPeer });
  } catch (error) { failure = error; }
  finally {
    const errors = failure ? [failure] : [];
    for (const name of names.reverse()) {
      try {
        const info = ownContainer(name);
        if (info) {
          if (failure && name !== project + "-probe") {
            try { console.error(name, docker("logs", "--tail", "20", info.Id).slice(0, 3000)); }
            catch { /* Cleanup must still proceed for an inspected owned peer. */ }
          }
          docker("container", "rm", "-f", info.Id);
        }
        assert.equal(ownContainer(name), null);
      } catch (error) { errors.push(error); }
    }
    try {
      if (canOwnNetwork && existsNetwork()) {
        const spec = JSON.parse(docker("network", "inspect", network))[0];
        assert.equal(spec.Labels[LABEL], nonce);
        assert.equal(Object.keys(spec.Containers).length, 0);
        docker("network", "rm", spec.Id);
      }
    } catch (error) { errors.push(error); }
    try {
      const current = lstatSync(caddyfile);
      assert.deepEqual([current.dev, current.ino, current.uid], [caddyfileId.dev, caddyfileId.ino, caddyfileId.uid]);
      unlinkSync(caddyfile);
    } catch (error) { errors.push(error); }
    if (errors.length) throw new AggregateError(errors, "synthetic rank native HTTP/Caddy readback failed");
  }
  return result;
}
