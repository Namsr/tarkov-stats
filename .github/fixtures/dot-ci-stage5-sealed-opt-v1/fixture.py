"""Synthetic Stage 5 for one fresh GitHub-hosted Ubuntu VM; never production."""
import hashlib
import hmac
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import signal
import socket
import sqlite3
import ssl
import stat
import subprocess as sp
import sys
import tarfile
import time
from base64 import urlsafe_b64encode
from contextlib import closing
from http.client import HTTPConnection

P = Path
REV = "d76dc77aa3c350be469ebfe983a3e75f9e831327"
ARC = "74a35fb72a127c21ff884afb881ea8aae992dd4e8725fa091f74159374a33023"
MAN = "c8349feba9e45974ffa9d89aeb0310ce5ea431026a047e5a0be46b60cff7ad51"
INSTANCE = REV + "." + ARC
HOST_OPT = P("/opt")
SEALED_OPT = P("/var/lib/ts5-fixture-sealed-opt")
APP_VIEW = HOST_OPT / "tarkovstats-native-daemons"
APP = SEALED_OPT / APP_VIEW.name
PRIVATE_OPT_BIND = f"BindReadOnlyPaths={SEALED_OPT}:{HOST_OPT}:norbind\n"
ETC = P("/etc/tarkovstats-native-daemons")
STATE = P("/var/lib/tarkovstats-native-daemons")
WEB = STATE / "web"
CADDY = STATE / "caddy"
RUN = P("/run/systemd/system")
NR, NI, NC, ND = ("ts5-proof-role", "ts5-proof-ingress", "ts5-proof-caddy", "ts5-proof-denied")
BR, CG, DG = "ts5-proof-br", "ts5-proof-cg", "ts5-proof-dg"
GW, CP, DP = "192.0.2.1", "192.0.2.2", "192.0.2.3"
SYS = "/usr/bin/systemctl"
IP = "/usr/sbin/ip"
IPTABLES = "/usr/sbin/iptables-nft"
IPTABLES_SAVE = "/usr/sbin/iptables-nft-save"
PY = "/usr/bin/python3"
PROXY = "/usr/lib/systemd/systemd-socket-proxyd"
HOME = str(CADDY)
SOCK = "unix/" + str(CADDY / "admin.sock")
HOSTS = ("tarkovstats.ru", "tarkovstats.online")
TLS_HOSTS = (*HOSTS, *("www." + u for u in HOSTS))
ROLES = ("ts-stage-web", "ts-stage-admission", "ts-stage-caddy")
CADDY_UNIT = "ts5-fixture-caddy.service"
CHALLENGE = "/__profile-check?return=%2Fplayer%2F1"
ENV = dict(PATH="/usr/bin:/usr/sbin:/bin", LC_ALL="C", HOME="/nonexistent")
OWN_ROOTS, OWN_USERS, OWN_NETS, OWN_UNITS, STARTED = [], [], [], [], []
STEP = "preflight"
HOST_OPT_WITNESS = None
LAST_HTTP_WITNESS = None
OLD_TRACE_LABELS = {"old_web_pid", "old_admission_pid", "old_web_http", "old_admission_http", "caddy_pid", "caddy_tls"}
KNOWN_UNIT_STATES = {"active", "inactive", "failed", "activating", "deactivating", "reloading", "maintenance", "refreshing"}
KNOWN_RESULTS = {"success", "resources", "protocol", "timeout", "exit-code", "signal", "core-dump", "watchdog",
                 "start-limit-hit", "oom-kill", "exec-condition", "clean-skip", "unknown"}
PHASES = {"preflight", "topology", "attest", "deploy_fixture", "old_real", "denied_peer",
          "new_real", "role_loss", "return", "cleanup"}

class Hold(Exception):
    pass

def need(ok):
    if not ok:
        raise Hold(STEP)

def joined(*args):
    return [str(a) for a in args]

def call(*args, data=None, code=0, env=ENV, limit=14):
    p = sp.run(joined(*args), input=data, capture_output=True, env=env, timeout=limit)
    need(p.returncode == code and len(p.stdout) <= 512 * 1024 and len(p.stderr) <= 512 * 1024)
    return p.stdout

def system(*args):
    return call(SYS, "--no-pager", "--no-ask-password", *args)

def start(unit):
    if unit not in STARTED:
        STARTED.append(unit)
    system("start", unit)

def stop(unit):
    system("stop", unit)
    need(properties(unit)["MainPID"] == "0")

def properties(unit):
    return dict(row.split("=", 1) for row in system(
        "show", "-p", "MainPID", "-p", "ActiveState", "-p", "InvocationID",
        "-p", "ExecMainStatus", "-p", "NRestarts", unit).decode().splitlines())

def entered(ns, *command):
    return call(IP, "netns", "exec", ns, *command)

def ns_links(ns):
    return json.loads(entered(ns, IP, "-j", "link", "show"))

def phase(value):
    global STEP
    need(value in PHASES)
    STEP = value
    print("STAGE5_DIRECT_PHASE:" + STEP, flush=True)

def write(p, data, mode=0o644):
    with p.open("xb") as o:
        os.fchmod(o.fileno(), mode)
        o.write(data if isinstance(data, bytes) else data.encode())

def create(path, mode):
    path.mkdir(mode=mode)
    st = path.lstat()
    OWN_ROOTS.append((path, st.st_dev, st.st_ino))

def unitfile(leaf, text):
    need(re.fullmatch(r"(?:(?:tarkovstats-stage-(?:web|admission|oldweb|oldadmission)@)|ts5-fixture-(?:caddy|web|admission))[.](?:service|socket)", leaf))
    p = RUN / leaf
    write(p, text)
    OWN_UNITS.append(p)
    return p

def unit(label):
    return f"tarkovstats-stage-{label}@{INSTANCE}.service"

def sha(p):
    with p.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

def topology():
    for name in (NR, NI, NC, ND):
        call(IP, "netns", "add", name)
        OWN_NETS.append(name)
        call(IP, "-n", name, "link", "set", "lo", "up")
    call(IP, "-n", NI, "link", "add", BR, "type", "bridge")
    call(IP, "-n", NI, "address", "add", GW + "/29", "dev", BR)
    call(IP, "-n", NI, "link", "set", BR, "up")
    for gw, peer, peer_ip in ((CG, NC, CP), (DG, ND, DP)):
        call(IP, "-n", NI, "link", "add", gw, "type", "veth", "peer", "name", "fixturepeer")
        call(IP, "-n", NI, "link", "set", "fixturepeer", "netns", peer)
        call(IP, "-n", NI, "link", "set", gw, "master", BR)
        call(IP, "-n", NI, "link", "set", gw, "up")
        call(IP, "-n", peer, "address", "add", peer_ip + "/29", "dev", "fixturepeer")
        call(IP, "-n", peer, "link", "set", "fixturepeer", "up")
    for ns, group in ((NR, {"lo"}), (NI, {"lo", BR, CG, DG}),
                      (NC, {"lo", "fixturepeer"}), (ND, {"lo", "fixturepeer"})):
        need({x["ifname"] for x in ns_links(ns)} == group)
        for family in ("-4", "-6"):
            need(not entered(ns, IP, family, "route", "show", "default").strip())
    # Exact same bridge/address/port allow and denial as the earlier nft test;
    # use Ubuntu Docker's stock iptables-nft frontend in this new namespace only.
    base = (IP, "netns", "exec", NI, IPTABLES, "-w", "2")
    matching = ("-d", GW, "-p", "tcp", "-m", "multiport", "--dports", "38081,38082")
    admitted = (*matching, "-i", BR, "-s", CP, "-j", "ACCEPT")
    denied = (*matching, "-m", "comment", "--comment", "stage5_fixture_denied", "-j", "DROP")
    need(call(*base, "-S", "INPUT") == b"-P INPUT ACCEPT\n")
    call(*base, "-A", "INPUT", *admitted)
    call(*base, "-A", "INPUT", *denied)
    call(*base, "-C", "INPUT", *admitted)
    call(*base, "-C", "INPUT", *denied)

def firewall_counter():
    body = entered(NI, IPTABLES_SAVE, "-c", "-t", "filter").decode("ascii")
    rows = [r for r in body.splitlines() if "stage5_fixture_denied" in r]
    need(len(rows) == 1)
    count = re.fullmatch(r"\[([0-9]+):[0-9]+\] -A INPUT .+stage5_fixture_denied.+-j DROP", rows[0])
    need(count is not None)
    return int(count.group(1))

def node_id(s):
    return s.st_dev, s.st_ino

def host_opt_snapshot():
    m = HOST_OPT.lstat()
    need(stat.S_ISDIR(m.st_mode) and m.st_uid == 0)
    return node_id(m), m.st_uid, m.st_gid, stat.S_IMODE(m.st_mode)

def private_opt_visible(pid):
    backing = SEALED_OPT.lstat()
    visible = P(f"/proc/{pid}/root/opt").stat()
    if (node_id(visible) != node_id(backing) or not stat.S_ISDIR(visible.st_mode)
            or (visible.st_uid, visible.st_gid, stat.S_IMODE(visible.st_mode)) != (0, 0, 0o755)):
        return False
    with P(f"/proc/{pid}/mountinfo").open("rb") as f:
        data = f.read(1024 * 1024 + 1)
    if len(data) > 1024 * 1024:
        return False
    options = []
    for line in data.splitlines():
        fields = line.split()
        if len(fields) > 5 and (fields[4] == b"/opt" or fields[4].startswith(b"/opt/")):
            options.append((fields[4], set(fields[5].split(b","))))
    return (len(options) == 1 and options[0][0] == b"/opt"
            and b"ro" in options[0][1] and b"rw" not in options[0][1])

def exec_ready(unit_name, exe, ns):
    u = properties(unit_name)
    pid = int(u["MainPID"])
    if not pid or u["ActiveState"] != "active":
        return None
    try:
        if node_id(P(f"/proc/{pid}/exe").stat()) != node_id(exe.stat()):
            return None
    except FileNotFoundError:
        return None
    if exe.is_relative_to(APP):
        need(private_opt_visible(pid) and host_opt_snapshot() == HOST_OPT_WITNESS)
    need(re.fullmatch(r"[a-f0-9]{32}", u["InvocationID"]) and u["NRestarts"] == "0")
    live, expected = P(f"/proc/{pid}/ns/net").stat(), (P("/run/netns") / ns).stat()
    need((live.st_dev, live.st_ino) == (expected.st_dev, expected.st_ino))
    return (pid, u["InvocationID"])

def wait_for(get, want=lambda x: bool(x)):
    stop_at = time.monotonic() + 11
    while time.monotonic() < stop_at:
        v = get()
        if want(v):
            return v
        time.sleep(0.13)
    raise Hold(STEP)

def trace_unit(unit_name, exe, namespace):
    # Evidence only; no unit action, no paths, no journal, argv, credentials or raw response.
    unknown = {"active": "unknown", "result": "unknown", "code": None, "status": None,
               "restarts": None, "has_pid": None, "matched_executable": None, "matched_namespace": None}
    try:
        v = dict(x.split("=", 1) for x in system(
            "show", "-p", "MainPID", "-p", "ActiveState", "-p", "Result",
            "-p", "ExecMainCode", "-p", "ExecMainStatus", "-p", "NRestarts", unit_name).decode().splitlines())
        def number(key, maximum=2**31 - 1):
            x = v.get(key, "")
            return int(x) if re.fullmatch(r"[0-9]{1,10}", x) and int(x) <= maximum else None
        p = number("MainPID")
        unknown.update(active=v.get("ActiveState") if v.get("ActiveState") in KNOWN_UNIT_STATES else "unknown",
                       result=v.get("Result") if v.get("Result") in KNOWN_RESULTS else "unknown",
                       code=number("ExecMainCode", 8), status=number("ExecMainStatus", 255),
                       restarts=number("NRestarts"), has_pid=(p > 0) if p is not None else None)
        if p:
            try:
                unknown["matched_executable"] = node_id(P(f"/proc/{p}/exe").stat()) == node_id(exe.stat())
            except OSError:
                pass
            try:
                live, expected = P(f"/proc/{p}/ns/net").stat(), (P("/run/netns") / namespace).stat()
                unknown["matched_namespace"] = (live.st_dev, live.st_ino) == (expected.st_dev, expected.st_ino)
            except OSError:
                pass
    except Exception:
        pass
    return unknown

def old_ready(label, probe, unit_name, exe, namespace):
    global LAST_HTTP_WITNESS
    assert label in OLD_TRACE_LABELS
    LAST_HTTP_WITNESS = None
    print("STAGE5_DIRECT_WAIT:" + label + ":begin", flush=True)
    try:
        result = wait_for(probe)
    except Exception:
        report = {"check": label, "unit": trace_unit(unit_name, exe, namespace), "http": LAST_HTTP_WITNESS}
        print("STAGE5_DIRECT_NOT_READY:" + json.dumps(report, separators=(",", ":"), sort_keys=True), flush=True)
        raise
    print("STAGE5_DIRECT_WAIT:" + label + ":ok", flush=True)
    return result

def query(ns, port, path, host="localhost", trace=False):
    global LAST_HTTP_WITNESS
    result = entered(ns, PY, "-I", "-B", APP / "probe-client.py", "--http-trace" if trace else "--http",
                     port, path, host, STATE / "fixture-trust.pem")
    observed = json.loads(result)
    if trace:
        code, rust, outcome = observed
        if type(code) is int and (code == 0 or 100 <= code <= 599) and type(rust) is bool and outcome in {
                "http", "tls", "refused", "timeout", "os_error"}:
            LAST_HTTP_WITNESS = {"status": code, "rust_health": rust, "transport": outcome}
        return observed[:2]
    return observed

def query_local(argv, trace=False):
    port, path, host, cert = argv
    assert port in ("38081", "38082", "38443") and host in ("localhost", *TLS_HOSTS)
    class Client(HTTPConnection):
        def connect(self):
            self.sock = socket.create_connection(("127.0.0.1", int(port)), timeout=1.2)
            if port == "38443":
                self.sock = ssl.create_default_context(cafile=cert).wrap_socket(self.sock, server_hostname=host)
    conn = Client(host, int(port), timeout=1.2)
    try:
        conn.request("GET", path, headers={"Host": host, "Connection": "close", "User-Agent": "Stage5SyntheticFixture"})
        response = conn.getresponse()
        b = response.read(131073)
        if len(b) > 131072:
            raise RuntimeError("size")
        rust = False
        if path == "/healthz" and response.status == 200:
            rust = json.loads(b) == {"status": "ok", "service": "rust-api"}
        print(json.dumps([response.status, rust, "http"] if trace else [response.status, rust]))
    except OSError as error:
        if trace:
            kind = ("tls" if isinstance(error, ssl.SSLError) else "refused" if isinstance(error, ConnectionRefusedError)
                    else "timeout" if isinstance(error, TimeoutError) else "os_error")
            print(json.dumps([0, False, kind]))
        else:
            print("[0,false]")
    finally:
        conn.close()

def check_front(web=200, admission=200):
    for host in HOSTS:
        need(query(NC, 38443, "/healthz", host) == [web, web == 200])
        need(query(NC, 38443, CHALLENGE, host)[0] == admission)
        need(query(NC, 38443, "/internal/profile-admission", host)[0] == 404)

def check_denied():
    start_count = firewall_counter()
    # Ordinary TCP probes from a separate fixed peer; no packet injection.
    s = "import socket,sys\ntry: socket.create_connection((sys.argv[1],int(sys.argv[2])),.8).close()\nexcept OSError: raise SystemExit(75)\n"
    for port in (38081, 38082):
        call(IP, "netns", "exec", ND, "/usr/sbin/runuser", "-u", "nobody", "--",
             PY, "-I", "-B", "-c", s, GW, port, code=75, limit=4)
    need(firewall_counter() >= start_count + 2)

def preflight(media):
    global HOST_OPT_WITNESS
    need(os.geteuid() == 0 and P("/proc/1/comm").read_text().strip() == "systemd")
    need(os.environ.get("STAGE5_SYNTHETIC_GITHUB_JOB") == "ubuntu24-hosted-opened-1")
    need(media.is_dir() and not media.is_symlink() and (media / "release.tgz").is_file())
    need(all(P(b).is_file() and os.access(b, os.X_OK) for b in (SYS, IP, IPTABLES, IPTABLES_SAVE, PY, PROXY)))
    HOST_OPT_WITNESS = host_opt_snapshot()
    for parent in SEALED_OPT.parents:
        m = parent.lstat()
        need(stat.S_ISDIR(m.st_mode) and m.st_uid == 0 and not m.st_mode & 0o7022)
    need(not SEALED_OPT.is_relative_to(STATE) and not STATE.is_relative_to(SEALED_OPT))
    need(all(not p.exists() and not p.is_symlink() for p in (SEALED_OPT, APP_VIEW, ETC, STATE,
         *(P("/run/netns") / n for n in (NI, NC, ND, NR)))))
    names = {u.pw_name for u in pwd.getpwall()}
    need(not names.intersection(ROLES))
    loaded = system("list-units", "--all", "--plain", "--no-legend", "tarkovstats-stage-*", "ts5-fixture-*")
    need(not loaded.strip())
    for name in ROLES:
        call("/usr/sbin/useradd", "--system", "--user-group", "--no-create-home", "--shell", "/usr/sbin/nologin", name)
        OWN_USERS.append(name)

def deployment(media):
    for root, mod in ((SEALED_OPT, 0o755), (APP, 0o755), (ETC, 0o711), (STATE, 0o755)):
        create(root, mod)
    for target, user in ((WEB, ROLES[0]), (CADDY, ROLES[2])):
        target.mkdir(mode=0o700)
        idn = pwd.getpwnam(user)
        os.chown(target, idn.pw_uid, idn.pw_gid)
    rel = APP / INSTANCE
    rel.mkdir(mode=0o755)
    write(APP / "launch.py", (media / "launch.py").read_bytes())
    write(APP / "probe-client.py", P(__file__).read_bytes())
    write(APP / "caddy", (media / "caddy").read_bytes(), 0o555)
    phase("attest")
    tag = call(PY, "-I", "-B", APP / "launch.py", "attest", INSTANCE, media / "release.tgz", limit=20)
    need(json.loads(tag) == {"instance": INSTANCE, "manifest": MAN})
    with tarfile.open(media / "release.tgz", "r:gz") as t:
        t.extractall(rel, filter="data")
    write(rel / "RECEIPT", tag)
    phase("deploy_fixture")
    proxy_key, signing_key = b"\x31" * 32, b"\x42" * 32
    token = urlsafe_b64encode(hmac.digest(proxy_key, b"tarkovstats-profile-admission-proxy-v1", "sha256")).decode().rstrip("=")
    src = {"SQLITE_PATH": "players.db", "PROGRESSION_SQLITE_PATH": "progression.db",
           "AVERAGE_PUBLICATION_SQLITE_PATH": "averages.db", "ADMIN_ANALYTICS_SQLITE_PATH": "analytics.db"}
    write(ETC / "web.env", "".join(f"{k}={WEB/v}\n" for k, v in src.items()), 0o600)
    write(ETC / "admission.env", f"PROFILE_ADMISSION_PROXY_KEY={proxy_key.hex()}\n"
          f"PROFILE_CHALLENGE_SIGNING_KEY={signing_key.hex()}\nPROFILE_CHALLENGE_HOSTS={','.join(TLS_HOSTS)}\n"
          "TURNSTILE_SITE_KEY=stage5-fixture-only\nTURNSTILE_SECRET_KEY=stage5-fixture-only\n", 0o600)
    # A fixture-only writer fence and WAL ledger; the actual Rust entry point is unchanged.
    lock = WEB / "writer.lock"
    write(lock, b"", 0o600)
    u = pwd.getpwnam(ROLES[0])
    os.chown(lock, u.pw_uid, u.pw_gid)
    write(APP / "writer.py", """import contextlib,os,sqlite3,sys
role,instance=sys.argv[1:];assert role in ("old","new")
p="/var/lib/tarkovstats-native-daemons/web/stage5-ledger.db"
with contextlib.closing(sqlite3.connect(p,timeout=2)) as c,c:
 assert c.execute("PRAGMA journal_mode=WAL").fetchone()==("wal",)
 c.execute("CREATE TABLE IF NOT EXISTS transitions (role TEXT NOT NULL)")
 c.execute("INSERT INTO transitions VALUES (?)",(role,))
os.execv(sys.executable,[sys.executable,"-I","-B","/opt/tarkovstats-native-daemons/launch.py","web",instance])
""")
    for old in (True, False):
        for role in ("web", "admission"):
            text = (media / f"tarkovstats-stage-{role}@.service").read_text()
            label = ("old" if old else "") + role
            if role == "web":
                anchor = f"ExecStart={PY} -I -B {APP_VIEW}/launch.py web %i\n"
                need(text.count(anchor) == 1)
                writer = "old" if old else "new"
                text = text.replace(anchor,
                    f"ExecStart=/usr/bin/flock -x -n -E 73 -F {lock} {PY} -I -B {APP_VIEW}/writer.py {writer} %i\n"
                    "RestartPreventExitStatus=73\n")
            unitfile(f"tarkovstats-stage-{label}@.service",
                     text + f"\n[Service]\nNetworkNamespacePath=/run/netns/{NC if old else NR}\n" + PRIVATE_OPT_BIND)
    for role, port in (("web", 38081), ("admission", 38082)):
        unitfile(f"ts5-fixture-{role}.socket", f"""[Socket]
ListenStream={GW}:{port}
Accept=no
NetworkNamespacePath=/run/netns/{NI}
""")
        unitfile(f"ts5-fixture-{role}.service", f"""[Service]
Type=exec
ExecStart={PROXY} 127.0.0.1:{port}
NetworkNamespacePath=/run/netns/{NR}
DynamicUser=yes
NoNewPrivileges=yes
CapabilityBoundingSet=
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
ProtectSystem=strict
ProtectHome=yes
""")
    env = {"HOME": HOME, "XDG_DATA_HOME": HOME, "XDG_CONFIG_HOME": HOME,
           "TARKOVSTATS_HOST_STAGE_PROXY_TAG": token, "TARKOVSTATS_HOST_STAGE_STORAGE_ROOT": HOME}
    full_certs = b""
    user = pwd.getpwnam(ROLES[2])
    for zone, primary in zip(("RU", "ONLINE"), HOSTS):
        cert, key = CADDY / (zone + ".crt"), CADDY / (zone + ".key")
        call("/usr/bin/openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
             "-subj", "/CN=stage5-fixture", "-addext", f"subjectAltName=DNS:{primary},DNS:www.{primary}",
             "-out", cert, "-keyout", key)
        for path in (cert, key):
            os.chown(path, user.pw_uid, user.pw_gid)
        full_certs += cert.read_bytes()
        env[f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_CERT"] = str(cert)
        env[f"TARKOVSTATS_HOST_STAGE_{zone}_TLS_KEY"] = str(key)
    write(STATE / "fixture-trust.pem", full_certs)
    write(ETC / "caddy.env", "".join(f"{k}={v}\n" for k, v in env.items()), 0o600)
    stock = (media / "Caddyfile").read_text()
    need(stock.count("\tadmin off\n") == 1)
    old = stock.replace("\tadmin off\n", "\tadmin " + SOCK + "\n")
    new = old
    for target, count, port in (("RUST", 3, 38081), ("ADMISSION", 2, 38082)):
        pattern = "127.0.0.1:{$TARKOVSTATS_HOST_STAGE_" + target + "_PORT:" + str(port) + "}"
        need(new.count(pattern) == count)
        new = new.replace(pattern, f"{GW}:{port}")
    def adapted(name, text):
        p = ETC / (name + ".Caddyfile")
        write(p, text)
        a = json.loads(call(APP / "caddy", "adapt", "--adapter", "caddyfile", "--config", p,
                            env=dict(ENV, **env)))
        write(ETC / (name + ".json"), json.dumps(a))
        return a
    a, b = adapted("old", old), adapted("new", new)
    changes = {38081: 0, 38082: 0}
    def normalized(obj):
        if isinstance(obj, list):
            return [normalized(v) for v in obj]
        if not isinstance(obj, dict):
            return obj
        c = {k: normalized(v) for k, v in obj.items()}
        for port in changes:
            if c.get("dial") == f"{GW}:{port}":
                c["dial"] = f"127.0.0.1:{port}"
                changes[port] += 1
        return c
    need(normalized(b) == a and all(x > 0 for x in changes.values()))
    unitfile(CADDY_UNIT, f"""[Service]
Type=exec
ExecStart={APP_VIEW}/caddy run --config {ETC}/old.json
User=ts-stage-caddy
Group=ts-stage-caddy
EnvironmentFile={ETC}/caddy.env
NetworkNamespacePath=/run/netns/{NC}
{PRIVATE_OPT_BIND}CapabilityBoundingSet=
NoNewPrivileges=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
ProtectSystem=strict
ReadWritePaths={CADDY}
""")
    system("daemon-reload")

def ledger():
    p = WEB / "stage5-ledger.db"
    with closing(sqlite3.connect(p.as_uri() + "?mode=ro", uri=True, timeout=2)) as c:
        need(c.execute("PRAGMA integrity_check").fetchall() == [("ok",)])
        rows = c.execute("SELECT role FROM transitions ORDER BY rowid").fetchall()
    st = p.stat()
    return (st.st_dev, st.st_ino), [x[0] for x in rows]

def change(name):
    entered(NC, "/usr/sbin/runuser", "-u", ROLES[2], "--", APP / "caddy",
            "reload", "--address", SOCK, "--config", ETC / (name + ".json"))

def exercise():
    old, olda, new, newa = (unit(n) for n in ("oldweb", "oldadmission", "web", "admission"))
    exe = APP / INSTANCE / "bin/tarkov-backend"
    phase("old_real")
    start(old)
    start(olda)
    original = old_ready("old_web_pid", lambda: exec_ready(old, exe, NC), old, exe, NC)
    original_admission = old_ready("old_admission_pid", lambda: exec_ready(olda, exe, NC), olda, exe, NC)
    old_ready("old_web_http", lambda: query(NC, 38081, "/healthz", trace=True) == [200, True], old, exe, NC)
    old_ready("old_admission_http", lambda: query(NC, 38082, "/__health", trace=True)[0] == 200, olda, exe, NC)
    start(CADDY_UNIT)
    caddy_before = old_ready("caddy_pid", lambda: exec_ready(CADDY_UNIT, APP / "caddy", NC), CADDY_UNIT, APP / "caddy", NC)
    old_ready("caddy_tls", lambda: query(NC, 38443, "/healthz", HOSTS[0], trace=True) == [200, True], CADDY_UNIT, APP / "caddy", NC)
    check_front()
    ino, initial = ledger()
    need(initial == ["old"])
    # The old and new names would use the same physical WAL fixture and same lock.
    # An explicit start attempt is proved refused; the manager must never retransmit it.
    STARTED.append(new)
    sp.run(joined(SYS, "--no-pager", "--no-ask-password", "start", "--no-block", new),
           check=True, env=ENV, timeout=6, capture_output=True)
    refused = wait_for(lambda: properties(new), lambda x: x["ActiveState"] == "failed")
    need(refused["MainPID"] == "0" and refused["ExecMainStatus"] == "73" and refused["NRestarts"] == "0")
    need(ledger() == (ino, ["old"]))
    phase("denied_peer")
    for role in ("web", "admission"):
        start(f"ts5-fixture-{role}.socket")
        STARTED.append(f"ts5-fixture-{role}.service")
    check_denied()
    phase("new_real")
    stop(old)
    start(new)
    native = wait_for(lambda: exec_ready(new, exe, NR))
    need(native[1] != original[1])
    start(newa)
    native_admission = wait_for(lambda: exec_ready(newa, exe, NR))
    wait_for(lambda: query(NR, 38081, "/healthz") == [200, True])
    wait_for(lambda: query(NR, 38082, "/__health")[0] == 200)
    change("new")
    wait_for(lambda: query(NC, 38443, "/healthz", HOSTS[0]) == [200, True])
    check_front()
    for role in ("web", "admission"):
        wait_for(lambda: exec_ready(f"ts5-fixture-{role}.service", P(PROXY).resolve(), NR))
    need(exec_ready(CADDY_UNIT, APP / "caddy", NC) == caddy_before)
    need(ledger() == (ino, ["old", "new"]))
    check_denied()
    phase("role_loss")
    stop(newa)
    check_front(admission=502)
    start(newa)
    resumed = wait_for(lambda: exec_ready(newa, exe, NR))
    need(resumed[1] != native_admission[1])
    wait_for(lambda: query(NR, 38082, "/__health")[0] == 200)
    stop(new)
    check_front(web=502)
    phase("return")
    start(old)
    returned = wait_for(lambda: exec_ready(old, exe, NC))
    need(returned[1] not in {original[1], native[1]})
    wait_for(lambda: query(NC, 38081, "/healthz") == [200, True])
    change("old")
    stop(newa)
    for role in ("web", "admission"):
        relay = f"ts5-fixture-{role}"
        system("stop", relay + ".socket")
        need(system("show", "-P", "ActiveState", relay + ".socket").strip() == b"inactive")
        stop(relay + ".service")
        need(properties(relay + ".service")["ActiveState"] == "inactive")
    check_front()
    need(exec_ready(CADDY_UNIT, APP / "caddy", NC) == caddy_before)
    need(exec_ready(olda, exe, NC) == original_admission)
    need(all(properties(x)["MainPID"] == "0" and properties(x)["ActiveState"] == "inactive" for x in (new, newa)))
    need(ledger() == (ino, ["old", "new", "old"]))

def cleanup():
    # Stop sockets before services so no late probe can reactivate an owned service.
    failures = 0
    for u in sorted(set(STARTED), key=lambda v: not v.endswith(".socket")):
        try:
            system("stop", u)
        except Exception:
            failures += 1
    if failures:
        return False
    for p in reversed(OWN_UNITS):
        p.unlink()
    if OWN_UNITS:
        system("daemon-reload")
    for n in reversed(OWN_NETS):
        call(IP, "netns", "delete", n)
    for path, dev, ino in reversed(OWN_ROOTS):
        s = path.lstat()
        need(not path.is_symlink() and (s.st_dev, s.st_ino) == (dev, ino))
        shutil.rmtree(path)
    for n in reversed(OWN_USERS):
        call("/usr/sbin/userdel", n)
    return HOST_OPT_WITNESS is None or host_opt_snapshot() == HOST_OPT_WITNESS

def main():
    if len(sys.argv) == 6 and sys.argv[1] in ("--http", "--http-trace"):
        query_local(sys.argv[2:], sys.argv[1] == "--http-trace")
        return
    need(len(sys.argv) == 3 and sys.argv[1] == "--one-isolated-stage5")
    def interrupted(*unused):
        raise Hold(STEP)
    signal.signal(signal.SIGTERM, interrupted)
    os.umask(0o022)
    media = P(sys.argv[2]).resolve(strict=True)
    okay = False
    try:
        preflight(media)
        phase("topology")
        topology()
        deployment(media)
        exercise()
        okay = True
    except Exception:
        print("STAGE5_DIRECT_HOLD:" + STEP, flush=True)
    finally:
        phase("cleanup")
        try:
            okay = cleanup() and okay
        except Exception:
            okay = False
        if not okay:
            raise SystemExit(75)
    print("STAGE5_DIRECT_PASS_REAL_PID1_BRIDGE_TLS_EXCLUSIVE_WRITER_ISOLATED_ROLE_LOSS_WARM_RETURN", flush=True)

if __name__ == "__main__":
    main()
