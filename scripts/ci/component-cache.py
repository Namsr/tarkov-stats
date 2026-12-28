"""Conservative CI-only cache of a backend binary's path/dependency crates.

The full tracked tree except the backend's own src is part of the key. The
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

EXCLUDED = b"rust/backend/src/"
MAX_CACHE_BYTES = 350 * 1024**2


def command(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd)


def projected_tree(repo: Path, rev: str = "HEAD") -> str:
    entries = command("git", "ls-tree", "-r", "-z", "--full-tree", rev, cwd=repo)
    digest = hashlib.sha256()
    count = excluded = 0
    for entry in entries.split(b"\0"):
        if not entry:
            continue
        _, path = entry.split(b"\t", 1)
        if path.startswith(EXCLUDED):
            excluded += 1
            continue
        digest.update(entry + b"\0")
        count += 1
    assert count and excluded, "missing expected tracked backend / dependency source"
    return digest.hexdigest()


def backend_artifact(path: str) -> bool:
    return any(part.startswith(("tarkov-backend", "tarkov_backend", "libtarkov_backend"))
               for part in PurePosixPath(path).parts)


def safe_archive_path(path: str) -> bool:
    p = PurePosixPath(path)
    return (not p.is_absolute() and ".." not in p.parts and bool(p.parts)
            and (p.parts[0] == "release" or p.parts == (".rustc_info.json",))
            and not backend_artifact(path))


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


def verify_cargo_json(path: Path) -> dict:
    artifacts = []
    for line in path.read_text(encoding="utf-8").splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("reason") == "compiler-artifact":
            artifacts.append(event)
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
            if "backend/src/" in text:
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


def main(mode: str):
    repo = Path.cwd().resolve()
    assert os.environ.get("GITHUB_ACTIONS") == "true" and sys.platform == "linux"
    assert repo == Path(os.environ["GITHUB_WORKSPACE"]).resolve()
    revision = command("git", "rev-parse", "HEAD").decode().strip()
    assert revision == os.environ["GITHUB_SHA"]
    subprocess.run(["git", "diff", "--quiet"], check=True)
    subprocess.run(["git", "diff", "--cached", "--quiet"], check=True)
    projection = projected_tree(repo)
    key = f"ci-backend-dependencies-v1-{compiler_hash()}-{projection}"
    cache = Path(os.environ["RUNNER_TEMP"]) / "ci-component-cache"
    release = repo / "rust/backend/target/release"
    assert release.resolve() == release and not release.is_symlink()
    target = release.parent
    archive = cache / "dependencies.tar.zst"
    if mode == "key":
        out("key", key)
        out("eligible", "true" if eligible(repo) else "false")
        print(f"Dependency projection {projection}; excluded only rust/backend/src; revision {revision}")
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
            # Replace rather than layer dependency artifacts from different runs.
            if release.exists():
                shutil.rmtree(release)
            target.mkdir(parents=True, exist_ok=True)
            subprocess.run(["tar", "-I", "zstd", "-xf", str(archive), "-C", str(target)], check=True)
            # Cargo uses mtimes for path crates. Normalize ONLY tracked files whose
            # exact blob/mode/path identity was proven by the projection key.
            for raw in command("git", "ls-files", "-z").split(b"\0"):
                if raw and not raw.startswith(EXCLUDED):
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
        members = ["release"]
        if (target / ".rustc_info.json").exists():
            members.append(".rustc_info.json")
        subprocess.run(["tar", "-I", "zstd -1 -T2", "-cf", str(archive),
                        "--exclude=*tarkov-backend*", "--exclude=*tarkov_backend*",
                        "-C", str(target), *members], check=True)
        try:
            validate_archive(archive)
        except (AssertionError, tarfile.TarError) as error:
            print(f"Dependency archive not eligible for restoration: {error}")
            archive.unlink()
            out("save", "false")
            return
        size = archive.stat().st_size
        print(f"Dependency archive {size} bytes (backend output excluded)")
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
