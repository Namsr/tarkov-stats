"""Conservative CI-only cache of the backend's compiled local library crates.

Only backend source and standalone Node test files may vary. The
backend executable, fingerprints, build output and dep artifacts are never
restored. Cargo must compile the real current backend on every PR revision.
"""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import subprocess
import sys
import tarfile
import tomllib

BACKEND_SRC = b"rust/backend/src/"
MAX_CACHE_BYTES = 64 * 1024**2


def command(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd)


def node_test(path: bytes) -> bool:
    # Keep fixtures, configuration and nested packages in the key. A Node test
    # referenced by rustc also makes the entire compact cache ineligible.
    return (path.startswith(b"tests/") and path.count(b"/") == 1
            and path.endswith((b".test.mjs", b".test.ts")))


def projected_tree(repo: Path, rev: str = "HEAD") -> str:
    entries = command("git", "ls-tree", "-r", "-z", "--full-tree", rev, cwd=repo)
    digest = hashlib.sha256()
    count = excluded = 0
    for entry in entries.split(b"\0"):
        if not entry:
            continue
        _, path = entry.split(b"\t", 1)
        if node_test(path):
            continue
        if path.startswith(BACKEND_SRC):
            excluded += 1
            continue
        digest.update(entry + b"\0")
        count += 1
    assert count and excluded, "missing expected tracked backend / dependency source"
    return digest.hexdigest()


def backend_artifact(path: str) -> bool:
    return any(part.startswith(("tarkov-backend", "tarkov_backend", "libtarkov_backend"))
               for part in PurePosixPath(path).parts)


def component_artifact(path: str) -> bool:
    return path.startswith(("libtarkov_ui", "tarkov_ui", "tarkov-ui",
                            "libaxis_probability", "axis_probability", "axis-probability"))


def safe_archive_path(path: str) -> bool:
    p = PurePosixPath(path)
    if p.is_absolute() or ".." in p.parts or not p.parts or p.parts[0] != "release" or backend_artifact(path):
        return False
    if p.parts in (("release",), ("release", "deps"), ("release", ".fingerprint")):
        return True
    if len(p.parts) == 2:
        return component_artifact(p.parts[1])
    return p.parts[1] in ("deps", ".fingerprint") and component_artifact(p.parts[2])


def validate_archive(archive: Path):
    # The cache is an optimization, not authority to restore arbitrary files.
    # Validate member names and link targets before extracting to the CI target.
    with subprocess.Popen(["zstd", "-dc", str(archive)], stdout=subprocess.PIPE) as stream:
        assert stream.stdout is not None
        with tarfile.open(fileobj=stream.stdout, mode="r|") as tar:
            for member in tar:
                assert safe_archive_path(member.name), f"unexpected cache member {member.name}"
                assert member.isfile() or member.isdir() or member.issym() or member.islnk()
                if member.issym():
                    # Reject parent traversal even if it would remain inside release.
                    assert safe_archive_path(str(PurePosixPath(member.name).parent / member.linkname))
                    assert not PurePosixPath(member.linkname).is_absolute()
                if member.islnk():
                    assert safe_archive_path(member.linkname)
        # tarfile can finish before zstd has consumed the trailing tar padding.
        stream.stdout.read()
        assert stream.wait() == 0, "bad cached archive"


def cargo_artifacts(path: Path) -> list:
    artifacts = []
    for line in path.read_text(encoding="utf-8").splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("reason") == "compiler-artifact":
            artifacts.append(event)
    return artifacts


def verify_cargo_json(path: Path) -> dict:
    artifacts = cargo_artifacts(path)
    backend = [a for a in artifacts if a["target"]["name"] == "tarkov-backend"
               and "bin" in a["target"]["kind"]]
    assert len(backend) == 1 and backend[0]["fresh"] is False, "the current backend must compile"
    assert backend[0].get("executable"), "current release executable missing"
    report = {"backend_fresh": False}
    for name in ("tarkov_ui", "axis_probability"):
        matches = [a for a in artifacts if a["target"]["name"] == name]
        assert matches, f"dependency {name} not reported by Cargo"
        report[name + "_fresh"] = all(a["fresh"] is True for a in matches)
    return report


def component_members(release: Path, cargo_log: Path) -> list[str]:
    # Cargo reports libtarkov_ui.so and libtarkov_ui.rlib without hash suffixes.
    # Use its actual emitted filenames rather than a guessed lib*-HASH glob.
    artifacts = cargo_artifacts(cargo_log)
    paths = set()
    for name, package in (("tarkov_ui", "tarkov-ui"), ("axis_probability", "axis-probability")):
        matches = [a for a in artifacts if a["target"]["name"] == name]
        assert matches
        files = [Path(file) for a in matches for file in a["filenames"]]
        assert files and all(p.is_file() and p.resolve().is_relative_to(release) for p in files)
        if name == "tarkov_ui":
            assert {"libtarkov_ui.rlib", "libtarkov_ui.so"}.issubset({p.name for p in files})
        paths.update(files)
        depinfo = list((release / "deps").glob(name + "*.d"))
        fingerprints = list((release / ".fingerprint").glob(package + "-*"))
        assert depinfo and fingerprints, f"incomplete local crate artifacts for {name}"
        paths.update(depinfo)
        paths.update(fingerprints)
    members = sorted(str(p.relative_to(release.parent).as_posix()) for p in paths)
    assert all(safe_archive_path(member) for member in members)
    return members


def no_excluded_dependency_inputs(release: Path) -> bool:
    # rustc dep-info includes sources and include_str!/include_bytes! inputs.
    # Reuse is disabled if a dependency unexpectedly consumes the downstream
    # backend source, or if its dep-info is not present at all.
    for name in ("tarkov_ui", "axis_probability"):
        files = list((release / "deps").glob(name + "*.d"))
        if not files:
            return False
        for file in files:
            text = file.read_text(encoding="utf-8").replace("\\", "/")
            if any(marker in text for marker in ("backend/src/", ".test.mjs", ".test.ts")):
                return False
    return True


def eligible(repo: Path) -> bool:
    # Future local build scripts can have arbitrary undeclared filesystem reads;
    # refuse this cache until their input contract is audited.
    for directory in ("rust/backend", "rust/ui", "rust/axis-probability"):
        manifest = tomllib.loads((repo / directory / "Cargo.toml").read_text(encoding="utf-8"))
        if (repo / directory / "build.rs").exists() or manifest["package"].get("build", False) is not False:
            return False
        paths = {v["path"] for section in ("dependencies", "build-dependencies", "dev-dependencies")
                 for v in manifest.get(section, {}).values() if isinstance(v, dict) and "path" in v}
        if paths != ({"../ui", "../axis-probability"} if directory == "rust/backend" else set()):
            return False
        if any(isinstance(v, dict) and "path" in v for target in manifest.get("target", {}).values()
               for section in ("dependencies", "build-dependencies", "dev-dependencies")
               for v in target.get(section, {}).values()):
            return False
    return True


def compiler_hash() -> str:
    digest = hashlib.sha256()
    for cmd in (("rustc", "-Vv"), ("cargo", "-V"), ("cc", "--version"), ("ld", "--version"), ("uname", "-sm")):
        digest.update(command(*cmd) + b"\0")
    digest.update(Path("/etc/os-release").read_bytes() + b"\0")
    names = {"ImageOS", "ImageVersion", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_INCREMENTAL",
             "CARGO_TARGET_DIR", "CC", "CXX", "CFLAGS", "CXXFLAGS", "RUSTC", "RUSTC_WRAPPER",
             "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_TARGET", "CARGO_BUILD_RUSTFLAGS"}
    names.update(k for k in os.environ if k.startswith("CARGO_PROFILE_RELEASE_") or k.startswith("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_"))
    for key in sorted(names):
        digest.update(key.encode() + b"=" + os.environ.get(key, "").encode() + b"\0")
    return digest.hexdigest()


def out(key: str, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as file:
        file.write(f"{key}={value}\n")


def sha256(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def clean_backend_artifacts(release: Path):
    if not release.exists():
        return
    # Only the CI checkout's validated Cargo release directory may be touched.
    for base in (release, release / "deps", release / ".fingerprint", release / "build"):
        if not base.exists():
            continue
        assert not base.is_symlink()
        for path in base.iterdir():
            if backend_artifact(path.name):
                if path.is_dir() and not path.is_symlink():
                    shutil.rmtree(path)
                else:
                    path.unlink()


def clean_component_artifacts(release: Path):
    for base in (release, release / "deps", release / ".fingerprint"):
        if not base.exists():
            continue
        assert not base.is_symlink()
        for path in base.iterdir():
            if component_artifact(path.name):
                if path.is_dir() and not path.is_symlink():
                    shutil.rmtree(path)
                else:
                    path.unlink()


def main(mode: str):
    repo = Path.cwd().resolve()
    assert os.environ.get("GITHUB_ACTIONS") == "true" and sys.platform == "linux"
    assert repo == Path(os.environ["GITHUB_WORKSPACE"]).resolve()
    revision = command("git", "rev-parse", "HEAD").decode().strip()
    assert revision == os.environ["GITHUB_SHA"]
    subprocess.run(["git", "diff", "--quiet"], check=True)
    subprocess.run(["git", "diff", "--cached", "--quiet"], check=True)
    projection = projected_tree(repo)
    key = f"ci-backend-components-v2-{compiler_hash()}-{projection}"
    cache = Path(os.environ["RUNNER_TEMP"]) / "ci-component-cache"
    release = repo / "rust/backend/target/release"
    assert release.resolve() == release and not release.is_symlink()
    target = release.parent
    archive = cache / "dependencies.tar.zst"
    if mode == "key":
        out("key", key)
        out("eligible", "true" if eligible(repo) else "false")
        print(f"Dependency projection {projection}; excluded backend source and top-level Node tests; revision {revision}")
        return
    if mode == "verify":
        report = verify_cargo_json(Path(os.environ["RUNNER_TEMP"]) / "backend-cargo.jsonl")
        report.update(revision=revision, backend_source_tree=command("git", "rev-parse", "HEAD:rust/backend/src").decode().strip(), dependency_projection=projection)
        print(json.dumps(report, sort_keys=True))
        return
    assert os.environ["EXACT_KEY"] == key
    if mode == "prepare":
        if os.environ.get("CACHE_HIT") == "true":
            assert eligible(repo)
            assert (cache / "key").read_text().strip() == key
            assert sha256(archive) == (cache / "sha256").read_text().strip()
            validate_archive(archive)
            # Exact matching ordinary dependency artifacts are restored first.
            # Overlay only the local crate outputs, never a backend executable.
            assert os.environ.get("ORDINARY_CACHE_HIT") == "true"
            clean_component_artifacts(release)
            target.mkdir(parents=True, exist_ok=True)
            subprocess.run(["tar", "-I", "zstd", "-xf", str(archive), "-C", str(target)], check=True)
            # Cargo uses mtimes for path crates. Normalize ONLY tracked files whose
            # exact blob/mode/path identity was proven by the projection key.
            for raw in command("git", "ls-files", "-z").split(b"\0"):
                if raw and not raw.startswith(BACKEND_SRC) and not node_test(raw):
                    path = repo / os.fsdecode(raw)
                    os.utime(path, (946684800, 946684800), follow_symlinks=False)
            print("Exact dependency projection restored; backend source mtimes unchanged.")
        clean_backend_artifacts(release)
        subprocess.run(["git", "diff", "--quiet"], check=True)
        assert not (release / "tarkov-backend").exists()
    elif mode == "seal":
        if not eligible(repo) or not no_excluded_dependency_inputs(release):
            print("Dependency inputs not eligible; no cache saved.")
            out("save", "false")
            return
        verify_cargo_json(Path(os.environ["RUNNER_TEMP"]) / "backend-cargo.jsonl")
        cache.mkdir(parents=True, exist_ok=True)
        assert not any(cache.iterdir()), "unexpected preexisting cache files after cache miss"
        members = component_members(release, Path(os.environ["RUNNER_TEMP"]) / "backend-cargo.jsonl")
        print("Sealing actual local crate members: " + ", ".join(members))
        subprocess.run(["tar", "-I", "zstd -1 -T2", "-cf", str(archive),
                        "-C", str(target), *members], check=True)
        try:
            validate_archive(archive)
        except (AssertionError, tarfile.TarError) as error:
            print(f"Dependency archive not eligible for restoration: {error}")
            archive.unlink()
            out("save", "false")
            return
        size = archive.stat().st_size
        print(f"Compact dependency archive {size} bytes (backend and registry outputs excluded)")
        if size > MAX_CACHE_BYTES:
            print("Archive over bounded free-cache allocation; no cache saved.")
            archive.unlink()
            out("save", "false")
            return
        (cache / "key").write_text(key + "\n")
        (cache / "sha256").write_text(sha256(archive) + "\n")
        out("save", "true")
    else:
        raise ValueError(mode)


if __name__ == "__main__":
    main(sys.argv[1])
