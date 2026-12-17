"""Fixture-only archive assembly. It cannot deploy or publish a runtime."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile
from zipfile import ZipFile

NATIVE = "3b64cf6b6d19cde9abbda4fb341975c5c7c7d4b9"
NATIVE_TREE = "9dba07222b23fff8a54dc3220a2274be3c9d744f"
ORACLE = "c667e781be8db3a8a3befa1c0c8a2d10ea93d47c"
ORACLE_TREE = "ed18c56cdb6d674ee21b743e34bf51f142c98846"
NODE = "72e21d4997cdf1d1b4046a02d2d8556a5efae6d1d734d077674bc6b1e83a117e"
LOCK = "57c2728983a753d89970b306552250b5d636ab7595098ca54a86fa10c1acc3d1"
BUNDLE = "554e2a5f5914bd09f28acadd2b0a96e9010cd3e5b15c83de8c175fea958a1e36"
UI_ZIP = "54cf083be44f6b61981bcefec4adad26e53c38de26bd2f9d90dbebb799f0c2c3"
NAME = re.compile(r"[a-zA-Z0-9_.@+/-]+")
HEX = re.compile(r"[a-f0-9]{64}")
WORK = re.compile(r"/var/tmp/seasonal\.[0-9A-Za-z]{8}")
ROOT = Path(__file__).absolute().parent
NATIVE_FILES = {"bin/tarkov-backend": 96 << 20, "bin/tarkov-cohort-worker": 24 << 20}
DRIVER_FILES = {
    "benchmark-rust-http-hosted.mjs": "e53d75d403d3328b72d0bd82695db736dcf889d542c74dc47e08585234bebd41",
    "summarize-rust-http-hosted.mjs": "2132275fd8b6f4377df6c5fbc777e37e3f7875ca8d4f9e2367f8e0934ef104b6",
    "seasonal-hosted-admission.mjs": "346c4d75cd4e72f7b2c4766c97797dc6f62d96089bc791070b8f4985860af1fd",
}


def check(ok, message):
    if not ok:
        raise ValueError(message)


def sha(p):
    with p.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def tracked(src, gitroot):
    raw = subprocess.check_output(["git", "-C", gitroot, "ls-tree", "-rz", ORACLE])
    entries = raw.rstrip(b"\0").split(b"\0")
    check(len(entries) == 1292, "Unexpected CI-only Next source population")
    for entry in entries:
        meta, name = entry.split(b"\t", 1)
        mode, kind, oid = meta.split()
        path = src / os.fsdecode(name)
        check(kind == b"blob" and mode in (b"100644", b"100755") and
              path.is_file() and path.resolve() == path and
              bool(path.stat().st_mode & 0o111) == (mode == b"100755"), "Unexpected CI-only Next source path or mode")
        data = path.read_bytes()
        check(hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest().encode() == oid, "Changed sealed CI-only Next tracked input")


def from_native(archive_dir, app):
    name = f"tarkovstats-{NATIVE}-linux-x86_64.tar.gz"
    path = archive_dir / name
    sidecar = path.with_name(name + ".sha256")
    check(path.is_file() and path.resolve() == path and 0 < path.stat().st_size < 128 << 20,
          "No same-job exact native archive")
    check(sidecar.is_file() and sidecar.resolve() == sidecar and sidecar.stat().st_size < 300,
          "No same-job archive digest")
    archive_sha = sha(path)
    check(sidecar.read_text("ascii") == f"{archive_sha}  {name}\n", "Native archive checksum mismatch")
    with tarfile.open(path, "r:gz") as t:
        members = t.getmembers()
        names = [m.name for m in members]
        check(1 <= len(names) <= 180 and names == sorted(set(names)) and
              sum(m.size for m in members) < 400 << 20, "Invalid native archive envelope")
        for m in members:
            check(m.isfile() and not m.issparse() and 0 < m.size <= 96 << 20 and
                  NAME.fullmatch(m.name) and all(x not in {"", ".", ".."} for x in m.name.split("/")),
                  "Unsafe native archive member")
        rev = t.getmember("REVISION")
        digest_meta = t.getmember("SHA256SUMS")
        check(rev.size == 41 and digest_meta.size < 32 << 10 and
              t.extractfile(rev).read() == (NATIVE + "\n").encode(), "Native archive wrong accepted revision")
        expected = {}
        for line in t.extractfile(digest_meta).read().decode("ascii").splitlines():
            h, p = line.split("  ", 1)
            check(HEX.fullmatch(h) and p not in expected, "Invalid native checksum manifest")
            expected[p] = h
        check(set(expected) == set(names) - {"SHA256SUMS"}, "Native checksum coverage mismatch")
        for m in members:
            if m.name == "SHA256SUMS":
                continue
            with t.extractfile(m) as f:
                check(hashlib.file_digest(f, "sha256").hexdigest() == expected[m.name],
                      "Native archive contents mismatch")
        for p, cap in NATIVE_FILES.items():
            m = t.getmember(p)
            check(0 < m.size <= cap, "Invalid selected Rust binary length")
            dest = app / p
            dest.parent.mkdir(exist_ok=True)
            with t.extractfile(m) as f, dest.open("xb") as out:
                shutil.copyfileobj(f, out)
            check(sha(dest) == expected[p] and dest.stat().st_size == m.size, "Native byte copy changed")
    return archive_sha, {p: expected[p] for p in NATIVE_FILES}


def from_legacy_ui(folder, src):
    z, = folder.iterdir()
    check(z.is_file() and z.resolve() == z and z.stat().st_size == 783116 and sha(z) == UI_ZIP,
          "Wrong CI-only Next UI ZIP")
    prefix = "public/_rust/arena/"
    allow = {prefix + "manifest.json": "68af54f2464b4c26cff6820c2c6195ae94726da63e27dd5a4aa7d908c3b1121d"}
    for p, h in {
        "tarkov_ui.js": "405d2e80062b2921f38b51bfd30ccc00123ca4e2dd22c7a9ff155ed803872b3a",
        "tarkov_ui_bg.wasm": "0ff9cd43bdef876a17cb8a022530e7a8f5430c8ca18e22709b9555fa89fa512a",
        "tarkov_ui.css": "2cc3f74c03076d18400510c186331b418834e0ee3e3ca44e2bace96eb27023b7",
    }.items():
        allow[prefix + BUNDLE + "/" + p] = h
    with ZipFile(z) as f:
        ent, = f.infolist()
        check(ent.filename == "ui.tar" and 0 < ent.file_size <= 30_000_000, "Unapproved UI envelope")
        found = set()
        with f.open(ent) as stripe:
            with tarfile.open(fileobj=stripe, mode="r|") as t:
                for m in t:
                    if m.name not in allow:
                        continue
                    check(m.name not in found and m.isfile() and not m.issparse() and 0 < m.size < 8_000_000,
                          "Invalid UI member")
                    target = src / m.name
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with t.extractfile(m) as data, target.open("xb") as to:
                        shutil.copyfileobj(data, to)
                    check(sha(target) == allow[m.name], "Wrong pinned UI member")
                    found.add(m.name)
            while stripe.read(1 << 20):
                pass
        check(found == set(allow), "Incomplete CI-only Next UI files")
    check(json.loads((src / (prefix + "manifest.json")).read_text())["hash"] == BUNDLE, "CI-only Next UI manifest")
    return allow


def seal(app):
    for p in app.rglob("*"):
        if p.is_symlink():
            rel = p.relative_to(app).as_posix()
            check(re.fullmatch(r"\.next/node_modules/sharp-[0-9a-f]+", rel) and
                  os.readlink(p) == "../../node_modules/sharp" and
                  p.resolve(strict=True) == app / "node_modules/sharp", "Unreviewed staged symlink")
            continue
        check((p.is_file() or p.is_dir()) and not p.name.startswith(".env") and
              not re.search(r"\.(db|sqlite|sqlite3)($|-)", p.name), "Unexpected staged artifact")
        p.chmod(0o555 if p.is_dir() or p.parent == app / "bin" else 0o444)
    app.chmod(0o555)


def main(work, oracle_git, archive_dir, ui_dir, receipt):
    check(WORK.fullmatch(str(work)) and work.resolve(strict=True) == work and
          work.stat().st_uid == os.getuid() and stat.S_IMODE(work.stat().st_mode) == 0o700,
          "Require fresh runner-owned isolated staging")
    check(subprocess.check_output(["git", "-C", oracle_git, "rev-parse", "HEAD", "HEAD^{tree}"], text=True).splitlines()
          == [ORACLE, ORACLE_TREE], "CI-only Next git checkout mismatch")
    src, app = work / "source", work / "app"
    tracked(src, oracle_git)
    app.mkdir(mode=0o700)
    node = Path(shutil.which("node")).resolve(strict=True)
    check(sha(node) == NODE and sha(src / "package-lock.json") == LOCK, "CI-only Next lock/Node mismatch")
    archive_sha, native_digests = from_native(archive_dir, app)
    ui = from_legacy_ui(ui_dir, src)
    env = {k: os.environ[k] for k in ("HOME", "PATH")}
    env.update(CI="true", NEXT_TELEMETRY_DISABLED="1")
    subprocess.run(["npm", "ci", "--no-audit", "--no-fund"], cwd=src, env=env, check=True)
    subprocess.run(["npm", "run", "build"], cwd=src, env=env, check=True)
    tracked(src, oracle_git)
    check(all(sha(src / p) == h for p, h in ui.items()), "CI-only Next UI changed during build")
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
                 "supervise-worker", "web-runtime-health", "sample-home-coverage", "benchmark-worker-resources"):
        shutil.copyfile(src / f"scripts/{name}.mjs", scripts / f"{name}.mjs")
    (app / "tests/fixtures").mkdir(parents=True)
    for name in ("next-cache-shim", "next-server-entry", "rust-cohort-data", "rust-arena-seasonal-data"):
        dest = app / f"tests/fixtures/{name}.mjs"
        shutil.copyfile(src / f"tests/fixtures/{name}.mjs", dest)
    for name, want in DRIVER_FILES.items():
        check(sha(ROOT / name) == want, "Transport source mismatch")
        shutil.copyfile(ROOT / name, scripts / name)
    shutil.copyfile(node, app / "bin/node")
    check(sha(app / "bin/node") == NODE and all(sha(app / p) == h for p, h in native_digests.items()),
          "Staged native executables changed")
    seal(app)
    work.chmod(0o711)
    # Same manifest as the runtime controller; no dynamic trust in a prior run.
    appsum = subprocess.check_output(["bash", "-euo", "pipefail", "-c",
        "find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1"],
        cwd=app, text=True).strip()
    check(HEX.fullmatch(appsum), "Sealed app manifest digest")
    with receipt.open("x") as f:
        json.dump({"diagnosticOnly": True, "sameJobNativeBuild": NATIVE, "nativeTree": NATIVE_TREE,
                   "nativeArchiveSha256": archive_sha, "nativeBinaries": native_digests,
                   "oracleAndDriverRevision": ORACLE, "oracleTree": ORACLE_TREE,
                   "oracleUiArtifact": 17046672854, "oracleUiZipSha256": UI_ZIP,
                   "pinnedNodeSha256": NODE, "oracleLockSha256": LOCK,
                   "oracleNextBuildId": (app / ".next/BUILD_ID").read_text().strip(),
                   "oracleNextServerSha256": sha(app / "server.js"),
                   "appDigest": appsum, "driverFiles": DRIVER_FILES}, f, indent=2)
        f.write("\n")


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))

