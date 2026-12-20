"""One startup of the existing old-web fixture unit, with one sanitized journal class."""
import ast
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import runpy
import signal
import sys
import tarfile
import time

BASELINE = "e0877aecf4a3816155cab9cb972ad0b49154b1b6e12ac5b651e09ba23a552773"
OLD_UNIT = "99639a3800f7ff33bda53b9f64138bb77b42ce8c7d02e0e778ae726019ff7618"
WRITER = "17d3fd72af50e7239d0483077554825b645ee5882746c22a0bc2fa34a05605f8"
J = "/usr/bin/journalctl"
P = Path

def sha(b):
    return hashlib.sha256(b).hexdigest()

def verified_writer(ref):
    d = next(f for f in ast.parse(ref).body if isinstance(f, ast.FunctionDef) and f.name == "deployment")
    calls = [x for x in ast.walk(d) if isinstance(x, ast.Call) and isinstance(x.func, ast.Name)
             and x.func.id == "write" and len(x.args) == 2 and isinstance(x.args[0], ast.BinOp)
             and isinstance(x.args[0].right, ast.Constant) and x.args[0].right.value == "writer.py"]
    assert len(calls) == 1
    w = ast.literal_eval(calls[0].args[1]).encode()
    assert sha(w) == WRITER
    return w

def prepare(b, media, writer):
    app, etc, state, web = (b[k] for k in ("APP", "ETC", "STATE", "WEB"))
    user = pwd.getpwnam(b["ROLES"][0])
    write = b["write"]
    for root, mod in ((app, 0o755), (etc, 0o711), (state, 0o755)):
        b["create"](root, mod)
    web.mkdir(mode=0o700)
    os.chown(web, user.pw_uid, user.pw_gid)
    rel = app / b["INSTANCE"]
    rel.mkdir(mode=0o755)
    write(app / "launch.py", (media / "launch.py").read_bytes())
    tag = b["call"](b["PY"], "-I", "-B", app / "launch.py", "attest",
                    b["INSTANCE"], media / "release.tgz", limit=20)
    assert json.loads(tag) == {"instance": b["INSTANCE"], "manifest": b["MAN"]}
    with tarfile.open(media / "release.tgz", "r:gz") as t:
        t.extractall(rel, filter="data")
    write(rel / "RECEIPT", tag)
    source = {"SQLITE_PATH": "players.db", "PROGRESSION_SQLITE_PATH": "progression.db",
              "AVERAGE_PUBLICATION_SQLITE_PATH": "averages.db", "ADMIN_ANALYTICS_SQLITE_PATH": "analytics.db"}
    write(etc / "web.env", "".join(f"{k}={web/v}\n" for k, v in source.items()), 0o600)
    lock = web / "writer.lock"
    write(lock, b"", 0o600)
    os.chown(lock, user.pw_uid, user.pw_gid)
    write(app / "writer.py", writer)
    py = b["PY"]
    template = (media / "tarkovstats-stage-web@.service").read_text()
    anchor = f"ExecStart={py} -I -B {app}/launch.py web %i\n"
    assert template.count(anchor) == 1
    text = template.replace(anchor,
        f"ExecStart=/usr/bin/flock -x -n -E 73 -F {lock} {py} -I -B {app}/writer.py old %i\n"
        "RestartPreventExitStatus=73\n")
    text += f"\n[Service]\nNetworkNamespacePath=/run/netns/{b['NC']}\n"
    assert sha(text.encode()) == OLD_UNIT
    b["unitfile"]("tarkovstats-stage-oldweb@.service", text)
    b["system"]("daemon-reload")
    return rel / "bin/tarkov-backend"

def classify(lines):
    classes = set()
    for raw in lines:
        s = raw.lower()
        if s.startswith("flock:"):
            classes.add("flock")
        elif s.startswith("native stage:"):
            if "must be root-controlled" in s:
                classes.add("release_ancestor_or_file_permission")
            elif any(x in s for x in ("invalid role credential", "incomplete admission credentials", "outside the web role")):
                classes.add("role_credential_validation")
            elif "cannot open verified release or role credential" in s:
                classes.add("release_or_role_file_access")
            elif any(x in s for x in ("receipt", "manifest", "staged release", "native binaries not executable",
                                      "unexpected file", "archive", "release path")):
                classes.add("release_verification")
            elif "daemon refuses root" in s:
                classes.add("launcher_role_identity")
            else:
                classes.add("launcher_other")
        elif any(x in s for x in ("sqlite3.operationalerror", "sqlite3.databaseerror", "sqlite3.integrityerror",
                                  "sqlite3.interfaceerror", "sqlite3.programmingerror")):
            classes.add("fixture_sqlite_ledger")
        elif "error while loading shared libraries" in s or ("glibc_" in s and "not found" in s):
            classes.add("native_loader")
        elif s.startswith("rust api failed:"):
            if "cohort worker" in s:
                reason = re.search(r"\((worker_spawn|worker_protocol|worker_exit|deadline|spawn)\)$", s)
                classes.add("rust_cohort_" + reason.group(1) if reason else "rust_cohort")
            elif any(x in s for x in ("rust ui", "asset manifest", "arena package")):
                classes.add("rust_assets")
            elif any(x in s for x in ("address already in use", "cannot assign requested address")):
                classes.add("rust_bind")
            elif any(x in s for x in ("permission denied", "operation not permitted")):
                classes.add("rust_startup_permission")
            elif "no such file or directory" in s:
                classes.add("rust_startup_missing_file")
            else:
                classes.add("rust_startup_other")
    if len(classes) == 1:
        return classes.pop()
    if classes:
        return "multiple_error_classes"
    if any(s.startswith("Traceback ") for s in lines):
        if any("/opt/tarkovstats-native-daemons/writer.py" in s for s in lines) and any(
                s.startswith(("PermissionError:", "FileNotFoundError:")) for s in lines):
            return "fixture_writer_file_access"
        return "python_fixture_unclassified"
    return "journal_error_unclassified"

def journal_result(data, unit, start_us, invocation=None):
    rows = []
    for line in data.splitlines():
        try:
            item = json.loads(line)
            stamp = int(item["__MONOTONIC_TIMESTAMP"])
        except (ValueError, KeyError, TypeError):
            continue
        if stamp < start_us or item.get("_SYSTEMD_UNIT") != unit:
            continue
        inv = item.get("_SYSTEMD_INVOCATION_ID")
        message = item.get("MESSAGE")
        if isinstance(inv, str) and re.fullmatch(r"[a-f0-9]{32}", inv) and not re.fullmatch(r"0{32}", inv):
            if isinstance(message, str) and len(message) <= 4096:
                rows.append((stamp, inv, message))
    if not rows:
        return "no_exact_unit_journal"
    use = invocation if invocation and any(x[1] == invocation for x in rows) else max(rows)[1]
    return classify([s for _, inv, s in rows if inv == use])

def main(argv):
    assert len(argv) == 2 and argv[0] == "--one-old-stage5-unit"
    media = P(argv[1]).resolve(strict=True)
    ref = (media / "reference.py").read_bytes()
    assert sha(ref) == BASELINE
    b = runpy.run_path(str(media / "reference.py"), run_name="staged_old_unit_reference")
    start_us = None
    target = b["unit"]("oldweb")
    result = "diagnostic_setup_hold"
    cleaned = False

    def stop_signal(*unused):
        raise TimeoutError("bounded_fixture")
    signal.signal(signal.SIGTERM, stop_signal)
    os.umask(0o022)
    try:
        # Exact namespace and denied-peer setup. No socket/service/Caddy is opened.
        b["preflight"](media)
        b["topology"]()
        elf = prepare(b, media, verified_writer(ref))
        start_us = time.monotonic_ns() // 1000
        b["start"](target)
        b["wait_for"](lambda: b["exec_ready"](target, elf, b["NC"]))
        result = "old_web_pid_ready"
    except Exception:
        if start_us is not None:
            result = "exact_unit_journal_unavailable"
            try:
                invocation = b["properties"](target).get("InvocationID")
                raw = b["call"](J, "-b", "--no-pager", "--quiet", "-n", "32", "-o", "json",
                                "--output-fields=MESSAGE,_SYSTEMD_UNIT,_SYSTEMD_INVOCATION_ID",
                                f"_SYSTEMD_UNIT={target}", limit=8)
                if len(raw) <= 131072:
                    result = journal_result(raw, target, start_us, invocation)
            except Exception:
                pass
    finally:
        try:
            cleaned = b["cleanup"]()
        except Exception:
            pass
    if not cleaned:
        result = "diagnostic_cleanup_hold"
    print("STAGE5_OLD_UNIT_CLASS:" + result, flush=True)
    return 0 if cleaned and result == "old_web_pid_ready" else 75

if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
