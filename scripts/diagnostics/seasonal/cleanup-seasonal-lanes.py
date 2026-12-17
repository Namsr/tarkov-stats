#!/usr/bin/env python3
"""Audit and reap exactly registered Seasonal synthetic units on a disposable host."""
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time

UNITS = ("typescript1", "next-rust1", "rust1", "rust2", "next-rust2", "typescript2")
KEYS = {b"LoadState", b"WorkingDirectory", b"InvocationID", b"Transient",
        b"Id", b"Slice", b"ControlGroup"}
WORK = re.compile(r"/var/tmp/seasonal\.[a-zA-Z0-9]{8}")
INVOKE = re.compile(rb"(?!0{32})[a-f0-9]{32}")
CG = Path("/sys/fs/cgroup/system.slice")
PROPS = "--property=LoadState,WorkingDirectory,InvocationID,Transient,Id,Slice,ControlGroup"
SHOW = ("/usr/bin/systemctl", "show", "--no-pager", PROPS)
ENV = os.environ.copy()
for key in ("DBUS_SYSTEM_BUS_ADDRESS", "SYSTEMD_BUS_ADDRESS"):
    ENV.pop(key, None)
ENV["LC_ALL"] = "C"


def call(deadline, args, maximum):
    budget = min(maximum, deadline - time.monotonic())
    if budget <= 0:
        raise TimeoutError("whole audit deadline")
    return subprocess.run(args, env=ENV, stdin=subprocess.DEVNULL, capture_output=True,
                          check=True, timeout=budget).stdout


def decode(raw, unit):
    if not re.fullmatch(rb"(?:[ -~]+\n){1,7}", raw):
        raise ValueError("malformed raw systemd properties")
    props = {}
    for line in raw.split(b"\n")[:-1]:
        key, sep, val = line.partition(b"=")
        if not sep or key not in KEYS or key in props:
            raise ValueError("unknown/duplicate systemd property")
        props[key] = val
    state = props.get(b"LoadState")
    directory = props.get(b"WorkingDirectory", b"")
    invocation = props.get(b"InvocationID", b"")
    transient = props.get(b"Transient", b"")
    if state not in (b"loaded", b"not-found") or transient not in (b"yes", b"no", b""):
        raise ValueError("unexpected systemd identity values")
    if invocation and not re.fullmatch(rb"[a-f0-9]{32}", invocation):
        raise ValueError("invalid systemd invocation format")
    unit_bytes = unit.encode("ascii")
    sub_slice = props.get(b"Slice", b"")
    group = props.get(b"ControlGroup", b"")
    if props.get(b"Id") != unit_bytes:
        raise ValueError("unexpected systemd unit identifier")
    if state == b"not-found" and (directory or invocation or transient == b"yes" or sub_slice or group):
        raise ValueError("contradictory not-found receipt")
    if state == b"loaded":
        if len(props) != len(KEYS) or not transient or sub_slice != b"system.slice":
            raise ValueError("missing managed-unit properties or unexpected systemd slice")
        if group not in (b"", b"/system.slice/" + unit_bytes):
            raise ValueError("unexpected systemd cgroup")
    return state, directory, invocation, transient


def record_bytes(journal_fd, file, size):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
    try:
        fd = os.open(file, flags, dir_fd=journal_fd)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as record:
        st = os.fstat(record.fileno())
        if (not stat.S_ISREG(st.st_mode) or st.st_uid != os.getuid() or st.st_nlink != 1 or
                stat.S_IMODE(st.st_mode) != 0o600 or st.st_size != size):
            raise ValueError("unsafe owner record")
        raw = record.read(size + 1)
    if len(raw) != size:
        raise ValueError("unexpected owner record size")
    return raw


def controls(journal_fd, lane):
    intent = record_bytes(journal_fd, lane + ".intent", 7)
    invocation = record_bytes(journal_fd, lane + ".invocation", 33)
    if intent not in (None, b"intent\n"):
        raise ValueError("invalid planned-start record")
    if (intent is None) != (invocation is None):
        raise ValueError("planned start without exact registered owner, or vice versa")
    if invocation is None:
        return None
    if invocation[-1:] != b"\n" or not INVOKE.fullmatch(invocation[:-1]):
        raise ValueError("invalid registered invocation")
    return invocation[:-1]


def snapshot(deadline, unit):
    return decode(call(deadline, (*SHOW, unit), 4), unit)


def gone(unit, entry):
    if entry[0] != b"not-found":
        return False
    try:
        (CG / unit).lstat()
    except FileNotFoundError:
        return True
    raise ValueError("residual cgroup without a unit receipt")


def owned(entry, app, inv):
    return entry == (b"loaded", os.fsencode(app), inv, b"yes")


def owned_command(deadline, unit, action, cap):
    if (action not in ("stop", "reset-failed") or
            unit not in {"ts-seasonal-" + n + ".service" for n in UNITS}):
        raise ValueError("operation outside registered transient scope")
    # Never start a mutating client that cannot receive its full TERM/KILL
    # window. Do not shorten Python's timeout against the GNU timeout child.
    wrapper_budget = cap + 4
    if deadline - time.monotonic() < wrapper_budget + 1:
        raise TimeoutError("insufficient deadline for bounded unit operation")
    subprocess.run(("/usr/bin/timeout", "--signal=TERM", "--kill-after=2s",
                    f"{cap}s", "/usr/bin/sudo", "-n", "/usr/bin/systemctl",
                    action, unit), env=ENV, stdin=subprocess.DEVNULL,
                   capture_output=True, check=True, timeout=wrapper_budget)


def audit(deadline, journal_fd, app):
    failed = False
    for lane in UNITS:
        unit = f"ts-seasonal-{lane}.service"
        try:
            inv = controls(journal_fd, lane)
            entry = snapshot(deadline, unit)
            if gone(unit, entry):
                continue
            if inv is None or not owned(entry, app, inv) or not owned(snapshot(deadline, unit), app, inv):
                raise ValueError("registered transient identity not current; no stop")
            # Any rescue invalidates comparison evidence, even when safely reaped.
            failed = True
            owned_command(deadline, unit, "stop", 17)
            entry = snapshot(deadline, unit)
            if owned(entry, app, inv):
                owned_command(deadline, unit, "reset-failed", 3)
            for _ in range(50):
                entry = snapshot(deadline, unit)
                if gone(unit, entry):
                    break
                if not owned(entry, app, inv):
                    raise ValueError("identity changed during post-stop audit")
                time.sleep(.1)
            else:
                raise TimeoutError("could not verify absent unit/cgroup")
            print(f"{unit} verified reaped; comparison invalidated", flush=True)
        except (ValueError, OSError, subprocess.SubprocessError) as exc:
            print(f"{unit} cleanup not verified: {exc.__class__.__name__}", file=sys.stderr, flush=True)
            failed = True
    return int(failed)


def main(args):
    deadline = time.monotonic() + 47
    if (len(args) != 1 or not WORK.fullmatch(args[0]) or sys.platform != "linux" or
        tuple(ENV.get(k) for k in ("GITHUB_ACTIONS", "RUNNER_ENVIRONMENT", "RUNNER_OS"))
            != ("true", "github-hosted", "Linux") or
        Path("/proc/1/comm").read_bytes() != b"systemd\n" or
        call(deadline, ("/usr/bin/stat", "-fc", "%T", "/sys/fs/cgroup"), 4) != b"cgroup2fs\n"):
        return 64
    if not stat.S_ISDIR(CG.lstat().st_mode):
        return 64
    work = Path(args[0])
    app = work / "app"
    journal = work / ".owned-units"
    for p, mode in ((work, 0o711), (app, 0o555), (journal, 0o700)):
        meta = p.lstat()
        if (p.resolve(strict=True) != p or not stat.S_ISDIR(meta.st_mode) or
                meta.st_uid != os.getuid() or stat.S_IMODE(meta.st_mode) != mode):
            return 64
    fd = os.open(journal, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        meta = os.fstat(fd)
        if meta.st_uid != os.getuid() or stat.S_IMODE(meta.st_mode) != 0o700:
            return 64
        return audit(deadline, fd, app)
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except (OSError, subprocess.SubprocessError, ValueError) as exc:
        sys.exit("guarded audit failed: " + exc.__class__.__name__)
