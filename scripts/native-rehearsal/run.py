"""Disposable guest only; no install, production paths or caller-provided environment."""
import base64
import hashlib
import hmac
import json
import os
import re
import secrets
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import time
from contextlib import contextmanager, closing
from http.client import HTTPConnection
from pathlib import Path

BASE = Path("/opt/tarkovstats-native-smoke")
SCRATCH = Path("/run/ts-smoke")
CADDY = BASE / "ops/Caddyfile.rust-site-staging"
PROBE = BASE / "scripts/smoke-rust-site-staging.sh"


def check(ok, label):
    if not ok:
        raise RuntimeError(label)


def preflight(archive):
    check(61184 <= os.geteuid() <= 65519 and Path.cwd() == BASE, "expected disposable dynamic user")
    check([s.split(":")[0].strip() for s in Path("/proc/net/dev").read_text().splitlines()[2:]] == ["lo"],
          "expected loopback only")
    for path in (CADDY, PROBE, archive, Path(__file__)):
        check(path.resolve(strict=True) == path and path.is_file() and path.stat().st_nlink == 1,
              f"unexpected input: {path.name}")
        for node in (path, *path.parents):
            check(node.stat().st_uid == 0 and not node.stat().st_mode & 0o022, "inputs must be root-owned")
    mounts = [line.split() for line in Path("/proc/self/mountinfo").read_text().splitlines()]
    check(not any(Path(m[4]).is_relative_to("/opt") or SCRATCH in Path(m[4]).parents for m in mounts),
          "no input or nested fixture mounts allowed")
    scratch = [m for m in mounts if m[4] == str(SCRATCH)]
    check(len(scratch) == 1 and scratch[0][3] == "/" and scratch[0][-3] == "tmpfs"
          and SCRATCH.resolve(strict=True) == SCRATCH and not any(SCRATCH.iterdir()), "need fresh private tmpfs")


def unpack(archive, root, revision, digest):
    with archive.open("rb") as src:
        check(hashlib.file_digest(src, "sha256").hexdigest() == digest, "archive digest mismatch")
        src.seek(0)
        with tarfile.open(fileobj=src, mode="r|gz") as tar:
            for member in tar:
                check(member.isfile() and not member.name.startswith("/") and ".." not in Path(member.name).parts,
                      "expected relative regular files")
                tar.extract(member, root, filter="data")
    check((root / "REVISION").read_text() == revision + "\n", "archive revision mismatch")


def backend(root, data):
    # Admin SSR requires an immediate ban-repair writer. Leave both disabled in this rehearsal.
    env = dict(COMMUNITY_REVIEW_ENABLED="true", HELPER_COOKIE_SECRET=secrets.token_hex(32),
               NODE_ENV="production", RUST_API_BIND="127.0.0.1:38081", RUST_SITE_ENTRY_ENABLED="true",
               RUST_COHORT_BIN=str(root / "bin/tarkov-cohort-worker"), RUST_REQUIRE_COHORT_CONTRACT="true",
               RUST_ABOUT_CONTACT_ADDRESS="test@example.org", RUST_SUPPORT_GITHUB_URL="https://github.com/example",
               RUST_SUPPORT_DISCORD_URL="https://discord.gg/example", AUTH_SECRET=secrets.token_hex(32),
               ACHIEVEMENTS_CACHE_DIR=str(data), AVERAGE_PUBLICATIONS_ENABLED="false", OBSERVABILITY_SAMPLE_RATE="0",
               SEASONAL_CYCLE_ID="fixture", SEASONAL_STARTS_AT="1", SEASONAL_ENABLED="true",
               SEASONAL_UPSTREAM_CONTRACT="direct_profile", SEASONAL_COLLECTION_SOURCE="operator")
    for prefix in ("", "BANS_", "PROGRESSION_", "ADMIN_ANALYTICS_", "AVERAGE_PUBLICATION_", "REPORTS_",
                   "LEADERBOARD_", "SYSTEM_METRICS_", "ACHIEVEMENT_TEMPO_"):
        env[prefix + "SQLITE_PATH"] = str(data / (prefix + "fixture.db"))
    for page in "ABOUT ACCOUNT COMMUNITY COMPARE HOME LEADERBOARD PLAYER POPULATION SUPPORT".split():
        env[f"RUST_{page}_SSR_ENABLED"] = "true"
    for api in ("REGULAR_PROFILE", "PVE_PROFILE", "ARENA_PROFILE", "SEASONAL_PROFILE",
                "PERSISTENT_COHORT", "FAVORITE_STATS", "PERSISTENT_LEADERBOARD_PREVIEW",
                "ARENA_LEADERBOARD_PREVIEW", "SEASONAL_LEADERBOARD_PREVIEW"):
        env[f"RUST_{api}_API_ENABLED"] = "true"
    for name in ("ARENA_UI", "ARENA_COHORT_API", "PLAYER_RISK_API", "PROGRESSION_TIMELINE_API", "HOME_COVERAGE_API"):
        env[name + "_UPSTREAM"] = "web:3001"  # Axum route selectors, not network destinations

    now = time.time_ns() // 1_000_000
    entry = dict(id="test", name="Test", nameEn="Test", nameRu=None, side="pmc", rarity="common",
                 descriptionEn=None, descriptionRu=None, imageUrl=None, playersCompletedPercent=0,
                 adjustedPlayersCompletedPercent=0)
    (data / "achievements-regular.json").write_text(json.dumps(
        dict(version=2, mode="regular", savedAt=now, entries=[entry])))
    stats = dict(nickname="Synthetic", pvpStatsParserVersion=2, profileUpdatedAt=now, pmcRaids=100, hoursPlayed=150)
    with closing(sqlite3.connect(env["PROGRESSION_SQLITE_PATH"])) as db, db:
        db.executescript("""
            CREATE TABLE progression_snapshots(id,mode,cycle_id,aid,profile_updated_at,
                upstream_updated_at,captured_at,series_id,stats_json,achievements);
            CREATE INDEX idx_progression_snapshots_identity_time
                ON progression_snapshots(mode,cycle_id,aid,profile_updated_at DESC);
        """)
        db.execute("INSERT INTO progression_snapshots VALUES(1,'regular','persistent',101,?1,?1,?1,1,?2,'[]')",
                   (now, json.dumps(stats)))
    return env


def get(port, path, status=200, *, expected_json=None):
    with closing(HTTPConnection("127.0.0.1", port, timeout=5)) as client:
        client.request("GET", path, headers={"Host": "tarkovstats.online"})
        response = client.getresponse()
        check(response.status == status, f"{port} {path}: HTTP {response.status}, expected {status}")
        if expected_json is None:
            return response.read()
        # A plain 404 from an unmounted router must not pass the rehearsal.
        check(response.headers.get_content_type() == "application/json",
              f"{port} {path}: expected a Rust preview JSON error")
        if status == 404:
            check(response.getheader("Cache-Control") == "no-store",
                  f"{port} {path}: preview miss must not be cached")
        check(json.loads(response.read(4096)) == expected_json, f"{port} {path}: wrong preview error")


def probe_previews(port):
    queries = ["mode=regular", "mode=pve", "mode=pvp-season&cycle=fixture"]
    queries += [f"mode=arena&arenaMode={mode}" for mode in
                ("blastGang", "teamFight", "lastHero", "checkpoint", "shootOutDuo")]
    # Use a nonexistent player, not the saved profile placeholder. This
    # verifies ingress and selectors without a cohort job or any writes.
    base = "/api/leaderboard/preview?aid=999999&"
    for query in queries:
        get(port, base + query, 404, expected_json={"error": "preview_unavailable"})
    get(port, base + "mode=pvp-season&cycle=retired", 400,
        expected_json={"error": "invalid_preview_request"})


@contextmanager
def serve(root, args, env, port):
    with subprocess.Popen(args, cwd=root, env=env, stdin=subprocess.DEVNULL) as child:
        try:
            until = time.monotonic() + 25
            while child.poll() is None and time.monotonic() < until:
                try:
                    if port == 38082:
                        check(get(port, "/__health") == b"ok", "wrong admission listener")
                    else:
                        check(json.loads(get(port, "/healthz"))["service"] == "rust-api", "wrong API listener")
                    break
                except ConnectionRefusedError:
                    time.sleep(0.1)
            else:
                raise RuntimeError(f"listener not ready: {port}")
            yield
            check(child.poll() is None, f"server exited: {port}")
        finally:
            child.terminate()
            try:
                child.wait(4)
            except subprocess.TimeoutExpired:
                child.kill()
                raise


def smoke(root):
    data = root / "fixture"
    data.mkdir()
    common = dict(PATH="/usr/bin", TMPDIR=str(data), HOME=str(data))
    key = secrets.token_bytes(32)
    mac = hmac.digest(key, b"tarkovstats-profile-admission-proxy-v1", "sha256")
    proxy = dict(common, TARKOVSTATS_STAGING_PROXY_TAG=base64.urlsafe_b64encode(mac).decode().rstrip("="))
    admission = dict(common, PROFILE_ADMISSION_BIND="127.0.0.1:38082", PROFILE_ADMISSION_PROXY_KEY=key.hex(),
                     PROFILE_CHALLENGE_SIGNING_KEY=secrets.token_hex(32), TURNSTILE_SITE_KEY="fixture-site-key",
                     TURNSTILE_SECRET_KEY="fixture-secret-key")
    binary = "./bin/tarkov-backend"
    with serve(root, [binary], common | backend(root, data), 38081), \
            serve(root, ["/usr/bin/caddy", "run", "--adapter", "caddyfile", "--config", CADDY], proxy, 38080):
        with serve(root, [binary, "serve-profile-admission"], admission, 38082):
            listeners = [line.split()[1] for proto in ("tcp", "tcp6")
                         for line in Path("/proc/net", proto).read_text().splitlines()[1:] if line.split()[3] == "0A"]
            check(sorted(listeners) == [f"0100007F:{p:04X}" for p in (38080, 38081, 38082)], "unexpected listeners")
            get(38080, "/__health", 404)
            probe_previews(38080)
            get(38082, "/internal/profile-admission", 404)
            subprocess.run(["/bin/sh", PROBE, "38080", "101"], cwd=root, env=common, timeout=100, check=True)
            saved = json.loads(get(38080, "/api/player/profile?mode=regular&aid=101&cycle=persistent"))
            check(saved["stats"]["nickname"] == "Synthetic" and saved["capture"]["status"] == "stored",
                  "missing synthetic saved profile")
        # No client should reach Axum on protected routes after admission exits.
        get(38080, "/player/101", 502)
        get(38080, "/api/player/profile?aid=101", 502)
        get(38080, "/healthz")
    print("Native ingress: loopback, stored profile and failed admission checks passed")


if __name__ == "__main__":
    check(len(sys.argv) == 2, "expected REVISION.SHA256")
    instance = re.fullmatch(r"([0-9a-f]{40})\.([0-9a-f]{64})", sys.argv[1])
    check(instance, "expected REVISION.SHA256")
    revision, digest = instance.groups()
    archive = BASE / f"tarkovstats-{revision}-linux-x86_64.tar.gz"
    preflight(archive)
    with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
        unpack(archive, Path(tmp), revision, digest)
        smoke(Path(tmp))
