"""Offline Caddy contract smoke: python3 tests/native-host-caddy.test.py /abs/caddy."""

from contextlib import ExitStack, contextmanager
import gzip
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time


ROOT = Path(__file__).resolve().parents[1]
HOSTS = ("tarkovstats.ru", "www.tarkovstats.ru", "tarkovstats.online", "www.tarkovstats.online")
TAG, COOKIE, PRIVATE_QS, CLIENT_HEADER = (
    "fixture-private-proxy-tag", "fixture-private-cookie", "fixture-private-query", "fixture-client-assertion",
)
HSTS = "max-age=31536000; includeSubDomains"
APP_PROXY_TAG = "fixture-app-v3-proxy-key"
APP_AUTH_TAG = "fixture-app-v3-bearer"



@contextmanager
def origin(role, state):
    class Handler(BaseHTTPRequestHandler):
        def respond(self):

            if self.command == "POST":
                length = int(self.headers.get("Content-Length", "0"))
                self.connection.settimeout(2)
                try:
                    if len(self.rfile.read(length)) != length:
                        return
                except (ConnectionResetError, TimeoutError):
                    return
            state[role].append((self.command, self.path, dict(self.headers.items())))
            if role == "admission":
                if self.path == "/internal/profile-admission":
                    status = state["deny"]
                    if status == "slow":
                        time.sleep(1.1)
                        status = 204
                    if status == 302:
                        self.send_response(status)
                        self.send_header("Location", "/__profile-check?return=%2Fplayer%2F1")
                        self.end_headers()
                        return
                    body = b"" if status == 204 else b"admission refused"
                else:
                    status, body = 200, b"challenge fixture"
            else:
                status, body = 200, b"native web " * 512
            self.send_response(status)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Via", "synthetic-origin")
            try:
                self.end_headers()
                if self.command != "HEAD":
                    self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        do_GET = do_HEAD = do_POST = respond

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_address[1]
        finally:
            server.shutdown()
            thread.join(timeout=2)


def objects(value):
    if isinstance(value, dict):
        yield value
        for node in value.values():
            yield from objects(node)
    elif isinstance(value, list):
        for node in value:
            yield from objects(node)


def main(binary, work):
    version = subprocess.run([binary, "version"], check=True, timeout=5, capture_output=True, text=True).stdout
    assert version.split()[0].removeprefix("v") == "2.11.2", "replay requires stock Caddy 2.11.2"
    state = {"admission": [], "web": [], "deny": 204}
    with ExitStack() as stack:
        web_guard = stack.enter_context(ExitStack())
        web = web_guard.enter_context(origin("web", state))
        admission_guard = stack.enter_context(ExitStack())
        admission = admission_guard.enter_context(origin("admission", state))
        sockets = [stack.enter_context(socket.socket()) for _ in range(2)]
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        http_port, https_port = (sock.getsockname()[1] for sock in sockets)
        env = {
            "PATH": os.environ["PATH"], "HOME": str(work), "XDG_CONFIG_HOME": str(work), "XDG_DATA_HOME": str(work),
            "GOMEMLIMIT": "128MiB", "TARKOVSTATS_HOST_STAGE_STORAGE_ROOT": str(work / "caddy-state"),
            "TARKOVSTATS_HOST_STAGE_ADMISSION_PORT": str(admission), "TARKOVSTATS_HOST_STAGE_RUST_PORT": str(web),
            "TARKOVSTATS_HOST_STAGE_HTTP_PORT": str(http_port), "TARKOVSTATS_HOST_STAGE_HTTPS_PORT": str(https_port),
            "TARKOVSTATS_HOST_STAGE_PROXY_TAG": TAG,
            "APP_V3_PROXY_KEY": APP_PROXY_TAG,
        }
        trust_bundle = work / "fixture-trust.pem"
        for zone, names in (("RU", HOSTS[:2]), ("ONLINE", HOSTS[2:])):
            cert, key = work / f"fixture-{zone}.pem", work / f"fixture-{zone}.key"
            subprocess.run(
                ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                 "-subj", f"/CN=offline {zone} Caddy fixture",
                 "-addext", "subjectAltName=" + ",".join("DNS:" + name for name in names),
                 "-out", cert, "-keyout", key],
                env=env, check=True, capture_output=True, timeout=10,
            )
            assert key.stat().st_mode & 0o077 == 0
            env[f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_CERT"] = str(cert)
            env[f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_KEY"] = str(key)
            with trust_bundle.open("ab") as bundle:
                bundle.write(cert.read_bytes())

        def adapt(name):
            return subprocess.run(
                [binary, "adapt", "--config", ROOT / "ops" / name, "--adapter", "caddyfile"],
                env=env, check=True, capture_output=True, timeout=10,
            ).stdout

        adapted = adapt("Caddyfile.rust-site-host-staging")
        assert TAG.encode() not in adapted and APP_PROXY_TAG.encode() not in adapted
        config = json.loads(adapted)
        http_cfg = config["apps"]["http"]
        assert config["admin"] == {"disabled": True, "config": {"persist": False}}
        assert config["storage"]["root"] == env["TARKOVSTATS_HOST_STAGE_STORAGE_ROOT"]
        old_https = next(iter(json.loads(adapt("Caddyfile"))["apps"]["http"]["servers"].values()))
        for name in ("trusted_proxies", "client_ip_headers", "trusted_proxies_strict", "read_timeout",
                     "read_header_timeout", "write_timeout", "idle_timeout", "max_header_bytes"):
            assert all(s[name] == old_https[name] for s in http_cfg["servers"].values()), name
        assert sorted(s["listen"] for s in http_cfg["servers"].values()) == sorted(
            [[f"127.0.0.1:{http_port}"], [f"127.0.0.1:{https_port}"]]
        )
        assert all(s["protocols"] == ["h1", "h2"] for s in http_cfg["servers"].values())
        assert all(o.get("handler") != "reverse_proxy" for s in http_cfg["servers"].values() for o in objects(s.get("errors")))
        proxies = [o for o in objects(config) if o.get("handler") == "reverse_proxy"]
        assert all(not p.get("load_balancing", {}).get("try_duration") for p in proxies)
        assert proxies and {u["dial"] for p in proxies for u in p["upstreams"]} == {
            f"127.0.0.1:{web}", f"127.0.0.1:{admission}",
        }
        assert {p["health_checks"]["passive"]["unhealthy_request_count"] for p in proxies if "health_checks" in p} == {8, 16, 32}
        assert {o["max_size"] for o in objects(config) if o.get("handler") == "request_body"} == {8000, 256000, 524288, 14000000}
        # Adapted graph itself disables automatic certificate management and
        # contains only the explicitly provisioned per-zone TLS pairs.
        assert all(s["automatic_https"] == {"disable": True} for s in http_cfg["servers"].values())
        certificate_files = config["apps"]["tls"]
        assert set(certificate_files) == {"certificates"}
        assert set(certificate_files["certificates"]) == {"load_files"}
        assert {(pair["certificate"], pair["key"]) for pair in certificate_files["certificates"]["load_files"]} == {
            (env[f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_CERT"], env[f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_KEY"])
            for zone in ("RU", "ONLINE")
        }
        # Run the Caddyfile itself, not a test-modified adapted JSON.
        source = ROOT / "ops/Caddyfile.rust-site-host-staging"
        validate = [binary, "validate", "--adapter", "caddyfile", "--config", source]
        subprocess.run(validate, env=env, check=True, capture_output=True, timeout=10)
        for zone in ("RU", "ONLINE"):
            missing = dict(env)
            missing.pop(f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_KEY")
            assert subprocess.run(validate, env=missing, capture_output=True, timeout=10).returncode != 0
        bad_path = dict(env, TARKOVSTATS_HOST_STAGE_RU_TLS_KEY=str(work / "missing.key"))
        run = [binary, "run", "--adapter", "caddyfile", "--config", source]
        for sock in sockets:
            sock.close()
        rejected = subprocess.run(run, env=bad_path, capture_output=True, timeout=10)
        assert rejected.returncode != 0 and b"missing.key" in rejected.stderr
        logs = work / "caddy.log"
        with logs.open("w") as stream:
            proxy = subprocess.Popen(run, env=env, stdout=stream, stderr=stream)

        def stop():
            proxy.terminate()
            try:
                proxy.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proxy.kill()
                proxy.wait(timeout=3)

        stack.callback(stop)
        ctx = ssl.create_default_context(cafile=trust_bundle)

        def request(host, path, *, secure=True, method="GET", body=None, **headers):
            port = https_port if secure else http_port
            if secure:
                conn = http.client.HTTPSConnection(host, port, context=ctx, timeout=3)
                # Retain the real SNI/verified hostname but never dial DNS or a WAN address.
                conn._create_connection = lambda _address, timeout, sa: socket.create_connection(("127.0.0.1", port), timeout, sa)
            else:
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
            try:
                conn.request(method, path, body=body, headers={"Host": host, **headers})
                response = conn.getresponse()
                return response.status, {k.lower(): v for k, v in response.getheaders()}, response.read()
            finally:
                conn.close()

        for _ in range(100):
            try:
                assert request(HOSTS[0], "/healthz", secure=False)[0] == 308
                break
            except ConnectionRefusedError:
                assert proxy.poll() is None, "Caddy exited before the loopback listener"
                time.sleep(0.03)
        else:
            raise AssertionError("loopback listener did not start")

        for host in HOSTS:
            status, headers, _ = request(host, "/healthz", secure=False)
            assert status == 308 and headers["location"] == f"https://{host}:{https_port}/healthz"
            status, headers, content = request(host, "/healthz", **{"Accept-Encoding": "gzip"})
            assert status == 200 and gzip.decompress(content).startswith(b"native web")
            assert headers["strict-transport-security"] == HSTS and "server" not in headers and "via" not in headers
            path = "/api/player/profile?aid=42&fixture=" + PRIVATE_QS
            spoof = {"CF-Connecting-IP": "198.51.100.9", "X-Profile-Client-IP": CLIENT_HEADER,
                     "X-Profile-Proxy-Auth": CLIENT_HEADER, "X-Forwarded-Uri": CLIENT_HEADER,
                     "X-Forwarded-Method": CLIENT_HEADER, "X-Forwarded-Host": CLIENT_HEADER,
                     "X-Real-IP": CLIENT_HEADER, "X-Request-ID": CLIENT_HEADER, "Cookie": COOKIE}
            assert request(host, path, method="HEAD", **spoof)[0] == 200
            method, target, sent = state["admission"][-1]
            assert (method, target, sent["Host"]) == ("GET", "/internal/profile-admission", host), (method, target.split("?")[0], "?" in target, sent["Host"])
            assert sent["X-Profile-Proxy-Auth"] == TAG and sent["X-Profile-Client-Ip"] == "127.0.0.1"
            assert sent["X-Forwarded-Uri"] == path and sent["X-Forwarded-Method"] == "HEAD"
            sent = state["web"][-1][2]
            assert sent["X-Real-Ip"] == "127.0.0.1" and sent["X-Forwarded-Host"] == host
            assert len(sent["X-Request-Id"]) == 36 and not any(name.startswith("X-Profile-") for name in sent)
            assert "X-Forwarded-Uri" not in sent and "X-Forwarded-Method" not in sent
            assert request(host, "/__profile-check?return=%2Fplayer%2F1",
                           Host=f"{host}:{https_port}", **spoof)[2] == b"challenge fixture"
            sent = state["admission"][-1][2]
            assert sent["Host"] == host and sent["X-Profile-Client-Ip"] == "127.0.0.1"
            assert sent["X-Profile-Proxy-Auth"] == TAG
            assert "X-Forwarded-Uri" not in sent and "X-Forwarded-Method" not in sent

        host = HOSTS[0]
        for host in HOSTS:
            forged={"X-App-V3-Proxy":CLIENT_HEADER,"X-Real-IP":CLIENT_HEADER,"Authorization":"Bearer "+APP_AUTH_TAG}
            status,_,_=request(host,"/api/app/v3/raids?fixture="+PRIVATE_QS,method="POST",body=b"x"*300_000,**forged)
            assert status==200
            method,target,sent=state["web"][-1]
            assert method=="POST" and target.startswith("/api/app/v3/raids")
            assert sent["X-App-V3-Proxy"]==APP_PROXY_TAG and sent["X-Real-Ip"]=="127.0.0.1"
            before=len(state["web"])
            assert request(host,"/api/app/v3/raids",method="POST",body=b"x"*524_289,**forged)[0]==413
            assert len(state["web"])==before
        host=HOSTS[0]
        assert request(host, "/api/axis-league/match-submission", method="POST", body=b"x" * 300_000)[0] == 200
        for path, size in (("/api/unrelated", 256_001), ("/__profile-check", 8_001)):
            before = (len(state["web"]), len(state["admission"]))
            status, _, _ = request(host, path, method="POST", body=b"x" * size)
            assert status == 413, (path, status)
            assert before == (len(state["web"]), len(state["admission"]))
        before = (len(state["web"]), len(state["admission"]))
        assert request(host, "/internal/profile-admission")[0] == 404
        assert request(host, "/internal/profile-admission/nested")[0] == 404
        assert request(host, "/__health")[0] == 404
        assert request(host, "/.env")[0] == 404
        assert request(host, "/player/1", **{"User-Agent": "Mozilla Chrome/120.0"})[0] == 403
        status, headers, _ = request(host, "/api/player/profile")
        assert status == 400 and headers["cache-control"] == "no-store"
        assert before == (len(state["web"]), len(state["admission"]))

        gated = ("/player/1?fixture=" + PRIVATE_QS, "/api/player/profile?aid=42&fixture=" + PRIVATE_QS)
        for denied, expected in ((302, 302), (429, 429), (503, 503), ("slow", 504)):
            state["deny"] = denied
            for path in gated:
                status, headers, _ = request(host, path, **{"Cookie": COOKIE})
                assert status == expected, (denied, status)
                assert headers["strict-transport-security"] == HSTS
        admission_guard.close()
        for path in (*gated, "/__profile-check?return=%2Fplayer%2F1"):
            status, headers, _ = request(host, path, **{"Cookie": COOKIE})
            assert status == 502 and headers["strict-transport-security"] == HSTS
        assert before[0] == len(state["web"]), "negative admission cases must never hit the web"
        assert request(host, "/healthz")[0] == 200
        web_guard.close()
        assert request(host, "/healthz")[0] == 502
        stop()
        output = logs.read_text()
        assert "profile_access_v1" in output
        for secret in (TAG, COOKIE, PRIVATE_QS, CLIENT_HEADER,APP_PROXY_TAG,APP_AUTH_TAG):
            assert secret not in output, "Caddy retained synthetic credential or query text"


if __name__ == "__main__":
    if len(sys.argv) != 2 or not Path(sys.argv[1]).is_absolute():
        sys.exit("usage: python3 tests/native-host-caddy.test.py /absolute/path/to/caddy")
    with tempfile.TemporaryDirectory(prefix="native-host-caddy-") as directory:
        main(Path(sys.argv[1]).resolve(strict=True), Path(directory))
    print("native host Caddy: four TLS/SNI hosts, guards, refusal isolation and log redaction passed")
