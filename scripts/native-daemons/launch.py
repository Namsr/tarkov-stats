"""Attest an independently pinned archive, or verify and exec one staging role."""
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tarfile

BASE = Path("/opt/tarkovstats-native-daemons")
IDENTITY = re.compile(r"([0-9a-f]{40})\.([0-9a-f]{64})")
FILE_SUM = re.compile(r"([0-9a-f]{64})  ([a-zA-Z0-9_./-]+)")
ENV_NAME = re.compile(r"[A-Z_][A-Z_0-9]*")
ADMISSION = {
    "PROFILE_ADMISSION_PROXY_KEY", "PROFILE_CHALLENGE_SIGNING_KEY",
    "PROFILE_CHALLENGE_HOSTS", "TURNSTILE_SITE_KEY", "TURNSTILE_SECRET_KEY",
}
BIN = "bin/tarkov-backend"
WORKER = "bin/tarkov-cohort-worker"
MANIFEST = "SHA256SUMS"
RECEIPT = "RECEIPT"


def require(condition, label):
    if not condition:
        raise ValueError(label)


def verify_name(name):
    parts = name.split("/")
    require(all(p not in ("", ".", "..") for p in parts), "invalid release path")


def manifest(contents):
    entries = {}
    for line in contents.decode("ascii").splitlines():
        match = FILE_SUM.fullmatch(line)
        require(match, "invalid manifest line")
        digest, name = match.groups()
        verify_name(name)
        require(name not in entries and name not in (MANIFEST, RECEIPT), "duplicate manifest path")
        entries[name] = digest
    require({"REVISION", BIN, WORKER} <= entries.keys(), "missing required files")
    return entries


def attest(instance, revision, archive, digest):
    with open(archive, "rb") as source:
        require(hashlib.file_digest(source, "sha256").hexdigest() == digest, "archive digest mismatch")
        source.seek(0)
        entries = {}
        control = {}
        with tarfile.open(fileobj=source, mode="r|gz") as release:
            for member in release:
                name = member.name
                verify_name(name)
                require(member.isfile() and name not in entries and name not in control
                        and name != RECEIPT and not member.mode & 0o7022,
                        "unexpected archive member")
                with release.extractfile(member) as content:
                    if name in (MANIFEST, "REVISION"):
                        require(member.size < 256 * 1024, "oversized control file")
                        control[name] = content.read()
                    else:
                        entries[name] = hashlib.file_digest(content, "sha256").hexdigest()
    require(control.get("REVISION") == (revision + "\n").encode() and MANIFEST in control,
            "archive revision or manifest mismatch")
    entries["REVISION"] = hashlib.sha256(control["REVISION"]).hexdigest()
    require(entries == manifest(control[MANIFEST]), "archive inventory mismatch")
    print(json.dumps({"instance": instance, "manifest": hashlib.sha256(control[MANIFEST]).hexdigest()}))


def root_node(path, directory):
    m = path.lstat()
    require(m.st_uid == 0 and not m.st_mode & 0o7022
            and (stat.S_ISDIR(m.st_mode) if directory else stat.S_ISREG(m.st_mode) and m.st_nlink == 1),
            "release must be root-controlled regular files and directories")


def staged_release(instance, revision):
    root = BASE / instance
    for ancestor in (root, *root.parents):
        root_node(ancestor, True)
    for name in (RECEIPT, MANIFEST):
        root_node(root / name, False)
    receipt = json.loads((root / RECEIPT).read_bytes())
    sums = (root / MANIFEST).read_bytes()
    require(receipt == {"instance": instance, "manifest": hashlib.sha256(sums).hexdigest()},
            "release receipt mismatch")
    entries = manifest(sums)
    observed = {}
    for node in root.rglob("*"):
        directory = stat.S_ISDIR(node.lstat().st_mode)
        root_node(node, directory)
        name = node.relative_to(root).as_posix()
        if not directory and name not in (RECEIPT, MANIFEST):
            require(name in entries, "unexpected file in staged release")
            with node.open("rb") as content:
                observed[name] = hashlib.file_digest(content, "sha256").hexdigest()
    require(observed == entries and (root / "REVISION").read_text() == revision + "\n",
            "staged release content mismatch")
    require(all(os.access(root / name, os.X_OK) for name in (BIN, WORKER)), "native binaries not executable")
    return root


def settings(role):
    # LoadCredential confines source secrets to this unit. The Rust executable
    # currently consumes these as environment variables, not credential files.
    path = Path(os.environ["CREDENTIALS_DIRECTORY"]) / "role.env"
    env = {}
    for line in path.read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        key, sep, value = line.partition("=")
        require(sep and ENV_NAME.fullmatch(key) and key not in env and "\0" not in value,
                "invalid role credential")
        env[key] = value
    if role == "admission":
        require(env.keys() == ADMISSION and all(env.values()), "incomplete admission credentials")
    else:
        require(not env.keys() & ADMISSION and not any(k.startswith(("LD_", "PYTHON")) for k in env),
                "credential contains settings outside the web role")
    return env


def run(role, instance, revision):
    require(os.getuid() != 0 and os.geteuid() != 0, "daemon refuses root")
    root = staged_release(instance, revision)
    env = settings(role)
    env.update(PATH="/nonexistent", HOME="/nonexistent", TMPDIR="/tmp", LANG="C.UTF-8")
    binary = root / BIN
    arguments = [str(binary)]
    if role == "web":
        # The pinned backend uses coreutils nice to start its native cohort child.
        env.update(PATH="/usr/bin", NODE_ENV="production", RUST_API_BIND="127.0.0.1:38081",
                   RUST_SITE_ENTRY_ENABLED="true", RUST_REQUIRE_COHORT_CONTRACT="true",
                   RUST_COHORT_BIN=str(root / WORKER))
    else:
        env["PROFILE_ADMISSION_BIND"] = "127.0.0.1:38082"
        arguments.append("serve-profile-admission")
    os.chdir(root)
    os.execve(binary, arguments, env)


def main(args):
    require(len(args) >= 2, "expected action and release ID")
    action, instance = args[:2]
    match = IDENTITY.fullmatch(instance)
    require(match, "expected REVISION.SHA256")
    revision, digest = match.groups()
    if action == "attest" and len(args) == 3:
        attest(instance, revision, args[2], digest)
    elif action in ("web", "admission") and len(args) == 2:
        run(action, instance, revision)
    else:
        raise ValueError("unexpected action or arguments")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except ValueError as error:
        # Configuration values are never logged.
        if isinstance(error, (UnicodeError, json.JSONDecodeError)):
            sys.exit("native stage: invalid receipt, manifest or credential encoding")
        sys.exit(f"native stage: {error}")
    except (OSError, KeyError, tarfile.TarError):
        sys.exit("native stage: cannot open verified release or role credential")
