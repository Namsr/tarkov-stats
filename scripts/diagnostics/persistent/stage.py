"""Trusted, diagnostic-only c667 build. Never package or publish the resulting app."""
from hashlib import file_digest, sha1
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
from zipfile import ZipFile

NODE = "72e21d4997cdf1d1b4046a02d2d8556a5efae6d1d734d077674bc6b1e83a117e"
LOCK = "57c2728983a753d89970b306552250b5d636ab7595098ca54a86fa10c1acc3d1"
BUNDLE = "554e2a5f5914bd09f28acadd2b0a96e9010cd3e5b15c83de8c175fea958a1e36"
ARENA = "public/_rust/arena/"
NATIVE = {
    "rust/backend/target/release/tarkov-backend":
        ("bin/tarkov-backend", 60_000_000, "c74ba3b44267d759a01bd6da3dceda729263d6c72c3bfaa07b358dbb70cb725d"),
    "rust/cohort-worker/target/release/tarkov-cohort-worker":
        ("bin/tarkov-cohort-worker", 20_000_000, "bb0d0353f27488ba155a961489c25bf8877b42dbd657093d9cc6152173474470"),
}
# The workflow selects the original Namsr/tarkov-stats run 49900846783, attempt 1, by name.
ZIPS = {
    "native": (17048062521, 140019731, "f1fbcbdb04a5526a247d51aeb56f9a2347b184c8afa7dcddabe81aee61ae0039"),
    "ui": (17046672854, 783116, "54cf083be44f6b61981bcefec4adad26e53c38de26bd2f9d90dbebb799f0c2c3"),
}


def sha(path):
    with path.open("rb") as f:
        return file_digest(f, "sha256").hexdigest()


def extract(folder, name, limit, allow, root):
    artifact, size, digest = ZIPS[name]
    path, = folder.iterdir()
    assert not path.is_symlink() and path.is_file() and path.stat().st_size == size
    assert sha(path) == digest, f"ZIP mismatch: {artifact}"
    with ZipFile(path) as archive:
        entry, = archive.infolist()
        assert entry.filename == name + ".tar" and 0 < entry.file_size <= limit
        found = set()
        with archive.open(entry) as stream:
            with tarfile.open(fileobj=stream, mode="r|") as tar:
                for item in tar:
                    if item.name not in allow:
                        continue  # Never materialize debug binaries, links or unlisted paths.
                    dest, ceiling, expected = allow[item.name]
                    assert item.name not in found and item.isfile() and not item.issparse()
                    assert 0 < item.size <= ceiling
                    target = root / dest
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with tar.extractfile(item) as src, target.open("xb") as out:
                        shutil.copyfileobj(src, out)
                    assert target.stat().st_size == item.size and sha(target) == expected
                    found.add(item.name)
            while stream.read(1 << 20):
                pass  # Require a valid ZIP entry CRC as well.
        assert found == allow.keys()


def verify_source(src):
    entries = subprocess.check_output(["git", "ls-tree", "-rz", os.environ["SOURCE"]]).rstrip(b"\0").split(b"\0")
    assert len(entries) == 1292
    for entry in entries:
        meta, name = entry.split(b"\t", 1)
        mode, kind, oid = meta.split()
        path = src / os.fsdecode(name)
        assert kind == b"blob" and mode in (b"100644", b"100755")
        assert path.is_file() and not path.is_symlink()
        assert bool(path.stat().st_mode & 0o111) == (mode == b"100755"), name
        data = path.read_bytes()
        assert sha1(f"blob {len(data)}\0".encode() + data).hexdigest().encode() == oid, name


def adapt(src, scripts):
    # Derive only the transport and provenance. Retain the scenario, cleanup, raw
    # sample recomputation, comparePair and all non-OCI assertions byte for byte.
    source = src / "scripts/benchmark-rust-persistent-http.mjs"
    summary = src / "scripts/summarize-rust-persistent-http-benchmark.mjs"
    assert sha(source) == "a6f0f6ad7a997800d2656d24b4402c8f4daf6522654f7f1444b79686a610a589"
    assert sha(summary) == "65788e31a5d0b368c6780b5d6c7771020b12d6f7eaf25572bc78bc670089a2cf"
    driver = source.read_text()
    validator = summary.read_text().split("export function summarizeDirectory")[0]
    driver = driver[:driver.index("  assert.equal(process.platform,")] + \
        '  const envelope = admit(options);\n' + driver[driver.index("  const before = snapshotContainerResources();"):]
    driver = driver.replace("imageId: process.env.BENCHMARK_IMAGE_ID,", "envelope,")
    validator = validator[:validator.index("  assert.match(inspect.id,")] + \
        '  verifyHosted(report, inspect);\n' + validator[validator.index("  validateIsolation(report.resources);"):]
    for path, body in ((source.name, driver), (summary.name, validator)):
        body = body.replace("production-persistent-population-http", "hosted-systemd-persistent-http")
        body = body.replace("formatVersion: 2", "formatVersion: 3").replace("formatVersion, 2", "formatVersion, 3")
        (scripts / path).write_text('import { admit, verifyHosted } from "./diagnostic.mjs";\n' + body)
    shutil.copyfile(Path(__file__).with_name("diagnostic.mjs"), scripts / "diagnostic.mjs")


def main(work):
    if not __debug__:
        raise RuntimeError("assertions required")
    temp = Path(os.environ["RUNNER_TEMP"])
    src, app = work / "source", work / "app"
    app.mkdir()
    node = Path(shutil.which("node")).resolve(strict=True)
    assert sha(node) == NODE and sha(src / "package-lock.json") == LOCK
    extract(temp / "native", "native", 2_000_000_000, NATIVE, app)
    manifest = ARENA + "manifest.json"
    allow = {manifest: (manifest, 16384, "68af54f2464b4c26cff6820c2c6195ae94726da63e27dd5a4aa7d908c3b1121d")}
    for name, digest in {
        "tarkov_ui.js": "405d2e80062b2921f38b51bfd30ccc00123ca4e2dd22c7a9ff155ed803872b3a",
        "tarkov_ui_bg.wasm": "0ff9cd43bdef876a17cb8a022530e7a8f5430c8ca18e22709b9555fa89fa512a",
        "tarkov_ui.css": "2cc3f74c03076d18400510c186331b418834e0ee3e3ca44e2bace96eb27023b7",
    }.items():
        path = ARENA + BUNDLE + "/" + name
        allow[path] = (path, 8_000_000, digest)
    extract(temp / "ui", "ui", 30_000_000, allow, src)
    assert json.loads((src / manifest).read_text())["hash"] == BUNDLE
    env = {"HOME": os.environ["HOME"], "PATH": os.environ["PATH"], "CI": "true", "NEXT_TELEMETRY_DISABLED": "1"}
    subprocess.run(["npm", "ci", "--no-audit", "--no-fund"], cwd=src, env=env, check=True)
    subprocess.run(["npm", "run", "build"], cwd=src, env=env, check=True)
    verify_source(src)
    assert all(sha(src / path) == digest for path, _, digest in allow.values())
    standalone = src / ".next/standalone"
    for name in ("server.js", "package.json"):
        shutil.copyfile(standalone / name, app / name)
    for name in (".next", "node_modules"):
        shutil.copytree(standalone / name, app / name, symlinks=True)
    for name in (".next/static", "public", "lib", "types"):
        shutil.copytree(src / name, app / name, dirs_exist_ok=True, symlinks=True)
    (app / ".next/cache").mkdir(exist_ok=True)
    scripts = app / "scripts"
    scripts.mkdir()
    for name in ("compute-average-worker", "compute-cohort-worker", "ts-alias-loader", "start-web",
                 "supervise-worker", "web-runtime-health", "sample-home-coverage",
                 "benchmark-rust-http", "benchmark-worker-resources"):
        shutil.copyfile(src / f"scripts/{name}.mjs", scripts / f"{name}.mjs")
    (app / "tests/fixtures").mkdir(parents=True)
    for name in ("next-cache-shim", "next-server-entry", "rust-cohort-data", "rust-population-data"):
        shutil.copyfile(src / f"tests/fixtures/{name}.mjs", app / f"tests/fixtures/{name}.mjs")
    adapt(src, scripts)
    shutil.copyfile(node, app / "bin/node")
    assert sha(app / "bin/node") == NODE
    assert all(sha(app / path) == digest for path, _, digest in NATIVE.values())
    assert all(sha(app / path) == digest for path, _, digest in allow.values())
    for path in app.rglob("*"):
        if path.is_symlink():
            assert re.fullmatch(r"\.next/node_modules/sharp-[0-9a-f]+", path.relative_to(app).as_posix())
            assert os.readlink(path) == "../../node_modules/sharp" and path.resolve(strict=True) == app / "node_modules/sharp"
            continue
        assert path.is_dir() or path.is_file()
        assert not path.name.startswith(".env") and not re.search(r"\.(db|sqlite|sqlite3)($|-)", path.name)
        path.chmod(0o555 if path.is_dir() or path.parent == app / "bin" else 0o444)
    app.chmod(0o755)
    work.chmod(0o711)
    receipt = {"diagnosticOnly": True, "source": os.environ["SOURCE"], "sourceRun": 49900846783,
               "pinnedArchives": ZIPS, "native": NATIVE, "node": NODE, "lock": LOCK,
               "arena": BUNDLE, "nextBuildId": (app / ".next/BUILD_ID").read_text().strip(),
               "standaloneServer": sha(app / "server.js"), "driver": sha(scripts / "benchmark-rust-persistent-http.mjs"),
               "validator": sha(scripts / "summarize-rust-persistent-http-benchmark.mjs")}
    (temp / "evidence/inputs.json").write_text(json.dumps(receipt, indent=2) + "\n")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
