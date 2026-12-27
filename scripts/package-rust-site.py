"""Build-time only. Package a fresh Linux x86-64 build; never deploy or read host config."""
import base64
import gzip
import io
import json
import os
import re
import secrets
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import zipfile
import zlib
from hashlib import sha256
from http.client import HTTPConnection
from pathlib import Path

PAGES = "account admin community compare home leaderboard player population support".split()
VIPS = "libvips-cpp.so.8.18.7"
ONNX = "libonnxruntime.so.1.30.0"


def check(ok, message):
    if not ok:
        raise ValueError(message)


def read(path):
    path = Path(path).absolute()
    check(path.resolve() == path and path.is_file() and 0 < path.stat().st_size <= 96 << 20,
          f"Invalid release input: {path.name}")
    return path.read_bytes()


def collect(wheel):
    # No recursive archiving: only these files and the current content-addressed bundles.
    files = {}
    for binary in ("tarkov-backend", "tarkov-cohort-worker", "tarkov-leaderboard"):
        crate = "backend" if binary == "tarkov-backend" else "cohort-worker"
        body = read(f"rust/{crate}/target/release/{binary}")
        check(body.startswith(b"\x7fELF\x02\x01") and body[18:20] == b"\x3e\x00", binary)
        files[f"bin/{binary}"] = body

    raw = read(wheel)
    check(sha256(raw).hexdigest() == "fa688e7891a6aa206636fe7372e27ee75fd17713289f6b4fc7b190e0a7de9328",
          "Unexpected ONNX Runtime wheel")
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        files[f"native/{ONNX}"] = archive.read(f"onnxruntime/capi/{ONNX}")
        for name in ("LICENSE", "ThirdPartyNotices.txt"):
            files[f"licenses/onnxruntime/{name}"] = archive.read(f"onnxruntime/{name}")
    sharp = Path("node_modules/@img/sharp-libvips-linux-x64")
    vips = read(sharp / "lib" / VIPS)
    check(sha256(vips).hexdigest() == "4aa73553408c3964071728f4a231a8e86918e39bc49f1fbae75355f7ea933ea9",
          "Unexpected libvips binary")
    files[f"native/{VIPS}"] = vips
    files["licenses/sharp-libvips/README.md"] = read(sharp / "README.md")
    files["licenses/sharp-libvips/Source.txt"] = (
        b"https://github.com/lovell/sharp-libvips/tree/v1.3.4\nhttps://github.com/libvips/libvips/tree/v8.18.7\n")
    for name in ("model.onnx", "dictionary.json", "provenance.json", "LICENSE"):
        path = f"assets/axis-ocr/{name}"
        files[path] = read(path)

    bundles = {f"client/{page}": [f"{page}.js"] for page in PAGES}
    for page in ("home", "compare", "player", "population"):
        bundles[f"client/{page}"].append(f"{page}.css")
    bundles["client/home"].extend(f"hero-{w}.webp" for w in (480, 768, 1280, 1920))
    bundles["arena"] = ["tarkov_ui.js", "tarkov_ui_bg.wasm", "tarkov_ui.css"]
    for directory, names in bundles.items():
        root = f"public/_rust/{directory}"
        path = f"{root}/manifest.json"
        files[path] = read(path)
        manifest = json.loads(files[path])
        key = manifest["hash"]
        check(re.fullmatch("[0-9a-f]{64}", key), path)
        if len(names) == 1:
            check(set(manifest) == {"hash", "version", "bytes"}, path)
        else:
            check(set(manifest) == {"hash", "version", "files"} and set(manifest["files"]) == set(names)
                  and all(set(meta) == {"sha256", "bytes"} for meta in manifest["files"].values()), path)
        for name in names:
            path = f"{root}/{key}/{name}"
            files[path] = read(path)
            if name.endswith(".wasm"):
                check(files[path].startswith(b"\0asm\x01\0\0\0"), path)
    # The release backend itself checks manifest versions, lengths, file and bundle hashes.
    return files


def pack(files, target):
    # Explicit headers: no host path, owner, timestamps, umask or filesystem ordering.
    with gzip.GzipFile(filename="", fileobj=target, mode="wb", mtime=0, compresslevel=6) as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tar:
            for name, body in sorted(files.items()):
                entry = tarfile.TarInfo(name)
                entry.mode = 0o755 if name.startswith("bin/") else 0o644
                entry.size = len(body)
                tar.addfile(entry, io.BytesIO(body))


def probe(port, files):
    def get(path, status=200, **headers):
        conn = HTTPConnection("127.0.0.1", port, timeout=4)
        try:
            conn.request("GET", path, headers={"Accept": "text/html", **headers})
            res = conn.getresponse()
            check(res.status == status, f"{path}: HTTP {res.status}, expected {status}")
            return res.headers, res.read()
        finally:
            conn.close()

    check(json.loads(get("/healthz")[1]) == {"service": "rust-api", "status": "ok"}, "healthz")
    # A missing route also returns 404, but never this mode-specific JSON response.
    for mode in ("regular", "pve", "arena", "pvp-season&cycle=fixture"):
        headers, body = get(f"/api/leaderboard/preview?aid=101&mode={mode}", 404)
        check(headers.get_content_type() == "application/json" and headers["Cache-Control"] == "no-store"
              and json.loads(body) == {"error": "preview_unavailable"}, f"Preview missing: {mode}")
    clients = {"/": "home", "/compare": "compare", "/community": "community", "/leaderboard": "leaderboard",
               "/player/pve/101": "player", "/profile": "account", "/population": "population", "/support": "support"}
    for page in (*clients, "/about", "/population/arena", "/unknown-page"):
        headers, body = get(page, 404 if page == "/unknown-page" else 200)
        check(headers.get_content_type() == "text/html" and b"<html" in body and b"/_next/" not in body, page)
        for directory in ["arena"] + ([f"client/{clients[page]}"] if page in clients else []):
            for name in files:
                if name.startswith(f"public/_rust/{directory}/") and name.endswith((".css", ".js")):
                    check(name.removeprefix("public").encode() in body, f"{page} missing {name}")
    check(get("/average/arena?a=1&a=2", 308)[0]["Location"] == "/population/arena?a=1&a=2", "alias")
    for path in ("/favicon.ico", "/icon.svg", "/tarkovstats-logo.svg", "/header-icons.svg", "/untar-perks-v1.webp"):
        directory = "app" if path in ("/favicon.ico", "/icon.svg") else "public"
        check(get(path)[1] == read(directory + path), path)
    sh, _ = get("/_rust/client/header-search.js",307)
    check(sh["Location"].startswith("/_rust/client/home/") and sh["Location"].endswith("/home.js") and
          sh["Cache-Control"] == "no-store", "header search loader")
    get("/_rust/arena/invalid/tarkov_ui.js", 404)
    get("/_rust/arena/manifest.json", 404)
    get("/_next/static/missing.js", 404)

    mime = {".js": "text/javascript", ".css": "text/css", ".wasm": "application/wasm", ".webp": "image/webp"}
    for name, body in files.items():
        if not name.startswith("public/") or name.endswith(".json"):
            continue
        path = name.removeprefix("public")
        if "/client/admin/" in path:
            for private in ("/admin", path):
                headers, _ = get(private, 404)
                check(headers["Cache-Control"] == "private, no-store" and
                      headers["X-Robots-Tag"] == "noindex, nofollow", private)
            continue
        headers, actual = get(path)
        tag = '"' + sha256(body).hexdigest() + '"'
        check(actual == body and headers.get_content_type() == mime[Path(name).suffix]
              and headers["ETag"] == tag and "immutable" in headers["Cache-Control"], path)
        check(not get(path, 304, **{"If-None-Match": tag})[1], path)


def scoreboard():
    # Minimal PNG with table rules; exercises real model loading/inference, not accuracy.
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

    header = struct.pack(">IIBBBBB", 1584, 540, 8, 2, 0, 0, 0)
    divider = b"\x14" * (792 * 3) + b"\x50" * 6 + b"\x14" * (790 * 3)
    rule = b"\x88" * (1584 * 3)
    pixels = b"".join(b"\0" + (rule if y in (160, 192) else divider) for y in range(540))
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b"")
    return base64.b64encode(png)


def smoke(root, files):
    # Never inherit credentials, proxy settings, Node paths or production SQLite paths.
    data = root / "tmp"
    data.mkdir()
    (data / "nice").symlink_to("/usr/bin/nice")
    env = dict(PATH=str(data), TMPDIR=str(data), NODE_ENV="production", RUST_API_BIND="127.0.0.1:0",
               RUST_COHORT_BIN=str(root / "bin/tarkov-cohort-worker"), RUST_REQUIRE_COHORT_CONTRACT="true",
               AXIS_NATIVE_OCR_ASSETS=str(root / "assets/axis-ocr"), AXIS_NATIVE_VIPS_LIBRARY=str(root / "native" / VIPS),
               AXIS_NATIVE_ONNX_LIBRARY=str(root / "native" / ONNX), ACHIEVEMENTS_CACHE_DIR=str(data),
               RUST_SITE_ENTRY_ENABLED="true", RUST_ABOUT_SSR_ENABLED="true", RUST_ABOUT_CONTACT_ADDRESS="test@example.org",
               RUST_SUPPORT_GITHUB_URL="https://github.com/example", RUST_SUPPORT_DISCORD_URL="https://discord.gg/example",
               AUTH_SECRET=secrets.token_hex(), ADMIN_GOOGLE_SUB="fixture", HELPER_COOKIE_SECRET=secrets.token_hex(),
               SEASONAL_CYCLE_ID="fixture", SEASONAL_STARTS_AT="1", SEASONAL_ENABLED="true",
               SEASONAL_UPSTREAM_CONTRACT="direct_profile", SEASONAL_COLLECTION_SOURCE="operator",
               COMMUNITY_REVIEW_ENABLED="true", AVERAGE_PUBLICATIONS_ENABLED="false", OBSERVABILITY_SAMPLE_RATE="0")
    for prefix in ("", "BANS_", "PROGRESSION_", "ADMIN_ANALYTICS_", "AVERAGE_PUBLICATION_", "REPORTS_",
                   "LEADERBOARD_", "SYSTEM_METRICS_", "ACHIEVEMENT_TEMPO_"):
        env[prefix + "SQLITE_PATH"] = str(data / (prefix + "fixture.db"))
    for page in PAGES:
        env[f"RUST_{page.upper()}_SSR_ENABLED"] = "true"
    # Production relies on the native site + leaderboard selection for its card routes.
    # Do not supply preview overrides: probe() must exercise that same configuration.
    for api in ("REGULAR_PROFILE", "PVE_PROFILE", "ARENA_PROFILE", "SEASONAL_PROFILE", "PERSISTENT_COHORT",
                "FAVORITE_STATS", "ADMIN_BANS", "AXIS_MATCH_STATS", "AXIS_SUBMISSION"):
        env[f"RUST_{api}_API_ENABLED"] = "true"
    for selector in ("ARENA_UI", "ARENA_COHORT_API", "PLAYER_RISK_API", "PROGRESSION_TIMELINE_API", "HOME_COVERAGE_API"):
        env[selector + "_UPSTREAM"] = "web:3001"  # Axum route selectors, not network destinations

    version = subprocess.check_output(["./bin/tarkov-leaderboard", "--score-version"], cwd=root, env=env, timeout=5)
    check(version == b"1\n", "Leaderboard version")
    ocr = subprocess.check_output(["./bin/tarkov-backend", "recognize-axis-upload", env["AXIS_NATIVE_VIPS_LIBRARY"],
                                   env["AXIS_NATIVE_ONNX_LIBRARY"], env["AXIS_NATIVE_OCR_ASSETS"]],
                                  cwd=root, env=env, input=scoreboard(), timeout=30)
    check(len(json.loads(ocr)["result"]["rows"]) == 10, "Native OCR")
    with subprocess.Popen(["./bin/tarkov-backend"], cwd=root, env=env, stdout=subprocess.PIPE,
                          stdin=subprocess.DEVNULL, start_new_session=True) as server:
        try:
            signal.alarm(40)
            for line in server.stdout:
                event = json.loads(line)
                if event.get("event") == "rust_api_ready":
                    host, port = event["address"].rsplit(":", 1)
                    check(host == "127.0.0.1", "Unexpected listener")
                    probe(int(port), files)
                    return
            raise RuntimeError("Rust server exited before readiness")
        finally:
            signal.alarm(0)
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(5)
                except subprocess.TimeoutExpired:
                    os.killpg(server.pid, signal.SIGKILL)
                    raise


def main(wheel, output):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    check(re.fullmatch("[0-9a-f]{40}", revision), "Expected exact commit")
    subprocess.run(["git", "diff", "--quiet", "HEAD", "--"], check=True)
    files = collect(wheel)
    files["REVISION"] = (revision + "\n").encode()
    files["SHA256SUMS"] = "".join(f"{sha256(b).hexdigest()}  {n}\n" for n, b in sorted(files.items())).encode()
    name = f"tarkovstats-{revision}-linux-x86_64.tar.gz"
    with tempfile.TemporaryDirectory() as work:
        archive = Path(work) / name
        with archive.open("xb") as target:
            pack(files, target)
        root = Path(work) / "site"
        with tarfile.open(archive, "r:gz") as tar:
            check(tar.getnames() == sorted(files) and all(f.isfile() for f in tar), "Wrong archive content")
            tar.extractall(root, filter="data")
        subprocess.run(["sha256sum", "--check", "--strict", "--quiet", "SHA256SUMS"], cwd=root, check=True)
        smoke(root, files)
        body = archive.read_bytes()
        output.mkdir()
        (output / name).write_bytes(body)
        (output / (name + ".sha256")).write_text(f"{sha256(body).hexdigest()}  {name}\n")
        print(f"Verified {name}: {len(files)} files, SHA256 {sha256(body).hexdigest()}")


if __name__ == "__main__":
    def timeout(*_):
        raise TimeoutError("Rust smoke deadline exceeded")

    signal.signal(signal.SIGALRM, timeout)
    main(*map(Path, sys.argv[1:]))
