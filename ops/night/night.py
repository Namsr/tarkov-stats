#!/usr/bin/python3
"""Serialized host jobs using only the pinned host executables."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request

DATA = Path("/data")
APP = Path("/opt/tarkovstats-night")
STATE = Path("/var/lib/tarkovstats-host-night")
SCRATCH = Path("/var/cache/tarkovstats-host-night")
PLAYERS = DATA / "players.db"
PROGRESS = DATA / "progression.db"
RANKS = DATA / "leaderboards.db"
AVERAGES = DATA / "average-publications.db"
MODES = ("regular", "pve", "arena")
UNTAR = "untar-control-s2"
UNTAR_CATALOG = "6ae4930d8814ccf1cd045e5b"
START = 1798232400000  # 26 December 2026, 00:00 Moscow
SAMPLE = "TARKOVSTATS_NATIVE_SEASONAL_RANK_MIN_SAMPLE"
POLICY = {
    "TARKOVSTATS_NATIVE_" + k for k in (
        "ARENA_ARP_CONFIRMED", "ARENA_ARP_SEASON", "ARENA_LAST_HERO_SAMPLE",
        "ARENA_RANK_CUTOFF_MS", "ARENA_RANK_MIN_SAMPLE", "PVE_RANK_MIN_SAMPLE",
        "RANK_ACTIVITY_CUTOFF_MS", "REGULAR_RANK_MIN_SAMPLE",
    )
}
RUN = os.environ.get("INVOCATION_ID", "")


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def now():
    return time.time_ns() // 1_000_000


def event(phase, **data):
    print(json.dumps(dict(phase=phase, at=now(), run=RUN, **data)), flush=True)


def query(path, sql):
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=10)) as db:
        return db.execute(sql).fetchall()


def pointers():
    return {name: {scope: (gen, at) for scope, gen, at in query(path,
            f"SELECT {key},generation,generated_at FROM {table}")}
            for name, path, table, key in (
                ("rank", RANKS, "leaderboard_current", "scope"),
                ("average", AVERAGES, "average_publication_current", "scope"),
                ("progress", PROGRESS, "progression_population_current", "mode||':'||cycle_id"),
                ("baseline", PLAYERS, "achievement_baseline_publications", "mode"))}


def seasonal(writable=None):
    keep = {key: {k: v for k, v in rows.items() if k.startswith("seasonal:") and k != f"seasonal:{writable}"}
            for key, rows in pointers().items()}
    keep["cycles"] = query(PROGRESS, "SELECT * FROM season_cycles WHERE mode='seasonal' ORDER BY cycle_id")
    for table in ("seasonal_player_index_meta", "seasonal_profile_sync_meta"):
        keep[table] = [row for row in query(PROGRESS, f"SELECT cycle_id,key,value FROM {table} WHERE key IN ('synced_at','last_poll_at') ORDER BY 1,2")
                       if row[0] != writable]
    return hashlib.sha256(json.dumps(keep, sort_keys=True).encode()).hexdigest()


def sources():
    files = [PLAYERS, PROGRESS, RANKS, AVERAGES]
    ids = set()
    for path in files:
        stat = path.lstat()
        require(path.is_file() and not path.is_symlink() and stat.st_nlink == 1 and stat.st_size > 0,
                "unsafe database path")
        ids.add((stat.st_dev, stat.st_ino))
    require(len(ids) == len(files), "aliased databases")
    return ids


def env_for_jobs(untar=False):
    env = dict(PATH="/usr/bin:/bin", HOME="/nonexistent", LANG="C.UTF-8",
               TMPDIR=str(SCRATCH), SQLITE_TMPDIR=str(SCRATCH), SQLITE_PATH=str(PLAYERS),
               PROGRESSION_SQLITE_PATH=str(PROGRESS), TARKOVSTATS_NIGHT_SCOPE="offseason",
               SEASONAL_ENABLED="false", TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY="disabled")
    policy = POLICY | {SAMPLE} if untar else POLICY
    for line in (Path(os.environ["CREDENTIALS_DIRECTORY"]) / "rank.env").read_text().splitlines():
        k, sep, v = line.partition("=")
        if sep and k in policy:
            require(k not in env and v, "invalid rank input")
            env[k] = v
    require(policy <= env.keys(), "missing rank policy")
    if untar:
        require(env[SAMPLE].isascii() and env[SAMPLE].isdigit() and int(env[SAMPLE]) > 0, "invalid sample")
        del env["TARKOVSTATS_NIGHT_SCOPE"], env["TARKOVSTATS_NATIVE_SEASONAL_RANK_POLICY"]
        base = "https://players.tarkov.dev/pvp-season/"
        env.update(SEASONAL_ENABLED="true", SEASONAL_CYCLE_ID=UNTAR, SEASONAL_STARTS_AT=str(START),
                   TARKOVSTATS_UNTAR_RANGES="true",
                   SEASONAL_UPSTREAM_CONTRACT="direct_profile", SEASONAL_COLLECTION_SOURCE="json_feed",
                   SEASONAL_PROFILE_URL_TEMPLATE=base + "{aid}.json", SEASONAL_PROFILE_INDEX_URL=base + "index.json",
                   SEASONAL_PROFILE_UPDATED_URL=base + "updated.json", SEASONAL_UPSTREAM_FIXTURE_CONFIRMED="true")
    return env


def guard(ids, frozen, writable=None):
    units = ("docker.service", "docker.socket", "containerd.service")
    states = subprocess.check_output(["/usr/bin/systemctl", "show", "-p", "ActiveState",
                                      "--value", *units], text=True, timeout=5).split()
    require(states == ["inactive"] * 3 and "/docker.sock" not in Path("/proc/net/unix").read_text(),
            "container runtime is not quiescent")
    require(sources() == ids and seasonal(writable) == frozen, "database identity or Seasonal scope changed")
    require(shutil.disk_usage(DATA).free > 1536 * 1024**2, "insufficient disk headroom")
    with urllib.request.urlopen("http://127.0.0.1:3001/healthz", timeout=5) as response:
        require(response.status == 200, "web unavailable")


def progress(name):
    if name == "profiles":
        for mode in MODES:
            m = metadata(mode + "_profile_sync_meta")
            event(name, mode=mode, **{k: int(v) for k, v in m.items() if v.isdigit()})
    elif name in ("ranks", "publications"):
        event(name, generations=pointers())


def execute(name, args, env, ids, frozen, writable=None):
    guard(ids, frozen, writable)
    started = now()
    event(name, state="start")
    with subprocess.Popen([APP / "tarkov-backend", *args], env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, pass_fds=(3, 4, 5)) as p:
        while True:
            try:
                stdout, stderr = p.communicate(timeout=180)
                break
            except subprocess.TimeoutExpired:
                try:
                    progress(name)
                except sqlite3.Error:
                    event(name, state="sampling_unavailable")
    # Do not publish arbitrary upstream content, profile identifiers or credentials.
    try:
        result = json.loads(stdout.splitlines()[-1])
    except (IndexError, ValueError):
        result = {}
    if p.returncode or not isinstance(result, dict) or not result:
        error = stderr.lower()
        tags = [s for s in ("timeout", "locked", "busy", "permission", "missing", "invalid",
                           "failed", "deadline", "full", "cannot open", "network", "tls") if s.encode() in error]
        diagnostics = {}
        if name == "profiles" and isinstance(result, dict):
            collectors = result.get("collectors")
            if isinstance(collectors, dict) and collectors.get("reason") in (
                    "deadline", "signal", "stalled_single_profile"):
                diagnostics["collector_reason"] = collectors["reason"]
                modes = collectors.get("modes")
                if isinstance(modes, dict):
                    diagnostics["stalled_modes"] = [mode for mode in MODES
                        if isinstance(modes.get(mode), dict) and type(modes[mode].get("stalledSingleRounds")) is int
                        and modes[mode]["stalledSingleRounds"] >= 3]
        event(name, state="failure", exit=p.returncode, tags=tags, **diagnostics)
        raise RuntimeError("native phase failed: " + name)
    guard(ids, frozen, writable)
    return started, result


def metadata(table):
    return dict(query(PLAYERS, f"SELECT key,value FROM {table} WHERE key IN "
                      "('last_status','last_poll_at','synced_at','last_backlog','last_errors','last_feed_http_status','last_summary')"))


def index(mode, args):
    started, report = execute("index-" + mode, ["sync-nickname-index", mode], *args)
    base = ("" if mode == "regular" else mode + "_") + "player_index"
    m = metadata(base + "_meta")
    unchanged = report.get("unchanged")
    poll, published = report.get("lastPollAt"), report.get("publishedAt")
    require(report.get("mode") == mode and "cycleId" in report and report["cycleId"] is None
            and report.get("dryRun") is False and type(unchanged) is bool
            and type(poll) is int and poll == int(m["last_poll_at"]) and poll >= started
            and m["last_status"] == ("unchanged" if unchanged else "updated")
            and "publishedAt" in report and (published is None if unchanged else (
                type(published) is int and published == int(m["synced_at"]) and published >= started
                and type(report.get("inserted")) is int and report["inserted"] > 0)),
            "index result not committed")
    require(query(PLAYERS, f"SELECT 1 FROM {base} LIMIT 1"), "empty index")
    event("index-" + mode, state=m["last_status"], inserted=report.get("inserted"),
          last_poll=poll, published_at=published, synced=int(m["synced_at"]))


def profiles(args):
    env, ids, frozen = args
    env = dict(env, PROFILE_QUEUE_DEADLINE_MS=str(now() + 5 * 3600_000))
    started, report = execute("profiles", ["run-native-profile-night", PLAYERS, PROGRESS,
                             DATA / "native-parser-refresh.json", DATA / "native-parser-refresh.lock"],
                             env, ids, frozen)
    collectors = report["collectors"]
    modes = collectors["modes"]
    require(report["ok"] is True and collectors.get("collectorsComplete") is True
            and collectors.get("reason") == "collectors_complete" and set(modes) == set(MODES),
            "incomplete collectors or wrong profile scopes")
    receipts = {}
    for mode in MODES:
        row = modes[mode]
        m = metadata(mode + "_profile_sync_meta")
        saved = json.loads(m["last_summary"])
        receipt = {}
        for field, key in (("summaryAt", "at"), ("lastAttempted", "attempted"), ("lastCompleted", "completed")):
            value = row.get(field)
            require(type(value) is int and value >= 0 and type(saved.get(key)) is int
                    and value == saved[key], "profile summary mismatch")
            receipt[field] = value
        status = row.get("feedHttpStatus")
        require(type(status) is int and status in (200, 304) and type(saved.get("feedHttpStatus")) is int
                and status == saved["feedHttpStatus"] == int(m["last_feed_http_status"]),
                "profile feed HTTP status mismatch")
        poll = saved.get("polledAt")
        require(type(poll) is int and poll == int(m["last_poll_at"]) and poll >= started
                and receipt["summaryAt"] >= started, "profile poll or summary predates this run or does not match")
        for field in ("backlog", "errors"):
            require(type(row.get(field)) is int and type(saved.get(field)) is int
                    and row[field] == saved[field] == int(m["last_" + field]) == 0,
                    "profile queue not clean")
        require(row.get("complete") is True and type(row.get("code")) is int and row["code"] == 0
                and row.get("interrupted") is False and "cycleId" in row and row["cycleId"] is None
                and saved.get("cycleId") is None, "profile receipt mismatch")
        receipt.update(feedHttpStatus=status, lastPollAt=poll)
        receipts[mode] = receipt
    warm = report["legacyParserRefresh"]
    require(isinstance(warm, dict) and not warm["stopped"], "parser refresh incomplete")
    event("profiles", state="complete", rounds=report["collectors"]["rounds"],
          refreshed=warm["processed"], modes=receipts)


def rank_pointers():
    return {scope: (gen, stamp) for scope, gen, stamp in query(RANKS,
            "SELECT c.scope,c.generation,c.generated_at FROM leaderboard_current c "
            "JOIN leaderboard_generations g USING(scope,generation,generated_at)")}


def verify_publication(receipt, saved, previous, started):
    require(isinstance(receipt, dict), "missing publication receipt")
    gen, stamp = receipt.get("generation"), receipt.get("generatedAt")
    require(type(gen) is int and gen > 0 and type(stamp) is int and stamp >= started
            and (gen, stamp) == saved and all(type(n) is int for n in saved) and saved != previous, "publication pointer mismatch")


def ranks(args):
    before = rank_pointers()
    started, report = execute("ranks", ["run-native-ranks", PLAYERS, PROGRESS, RANKS], *args)
    after = rank_pointers()
    expected = {"arena:" + kind + suffix for kind in (
        "blastGang:" + args[0]["TARKOVSTATS_NATIVE_ARENA_ARP_SEASON"],
        "checkpoint", "lastHero", "shootOutDuo", "teamFight") for suffix in ("", ":after-pve")}
    rows = report["scopes"]
    require(report.get("ok") is True and [r["scope"] for r in rows] == list(MODES)
            and all(r.get("status") == "published" for r in rows), "wrong rank modes")
    arena = rows[2]["report"]["scopes"]
    require(len(arena) == len(expected) and {r["scope"] for r in arena} == expected, "wrong Arena scopes")
    receipts = {r["scope"]: r["report"] for r in rows[:2]}
    receipts.update({r["scope"]: r for r in arena})
    for key, receipt in receipts.items():
        verify_publication(receipt, after.get(key), before.get(key), started)
    event("ranks", state="complete", generations={k: v["generation"] for k, v in receipts.items()},
          published={k: {"generation": after[k][0], "generatedAt": after[k][1]} for k in receipts})


def publications(args):
    before = pointers()
    started, report = execute("publications", ["run-native-publications", "--without-tempo",
                               PLAYERS, PROGRESS, AVERAGES, APP / "tarkov-cohort-worker"], *args)
    after = pointers()
    require(report.get("ok") is True and [p["phase"] for p in report["phases"]] ==
            ["averages", "achievementBaselines", "progression"]
            and all(p.get("status") == "completed" for p in report["phases"]), "incomplete publications")
    for key, phase, names in zip(("average", "baseline", "progress"), report["phases"],
                                 (MODES, MODES[:2], MODES[:2])):
        rows = phase["report"]["modes" if key == "baseline" else "scopes"]
        by_mode = {r["scope" if key == "average" else "mode"]: r for r in rows}
        require(set(by_mode) == set(names) and len(rows) == len(names), "wrong publication scopes")
        published = {}
        for mode, row in by_mode.items():
            name = mode + ":persistent" if key == "progress" else mode
            require(key != "progress" or row.get("cycleId") == "persistent", "wrong progression cycle")
            saved = after[key].get(name)
            previous = before[key].get(name)
            status = row["status"]
            if status == "published":
                receipt = row.get("publication")
                verify_publication(receipt, saved, previous, started)
                require(key != "baseline" or receipt.get("mode") == mode, "wrong baseline mode")
                published[name] = {"generation": saved[0], "generatedAt": saved[1]}
            else:
                require(saved is not None and saved == previous and all(type(n) is int and n > 0 for n in saved),
                        "missing or changed previous publication")
                if status == "owners_rebuilt" and key == "baseline" and mode == "regular":
                    owner = row["publication"]
                    stamp, total = owner.get("generatedAt"), owner.get("total")
                    require(owner.get("mode") == mode and type(stamp) is int and stamp >= started
                            and type(total) is int and total >= 0
                            and query(PLAYERS, "SELECT generated_at,total FROM regular_risk_reference_state WHERE id=1")
                            == [(stamp, total)], "owner receipt mismatch")
                else:
                    require(status == "skipped" and "publication" not in row, "invalid publication status")
        event(key, statuses={mode: row["status"] for mode, row in by_mode.items()}, published=published)


def register_untar(probe, *, commit):
    start, end, catalog = probe["start"], probe["end"], probe["catalog"]
    require(probe["cycle"] == UNTAR and type(start) is int and type(end) is int
            and catalog == UNTAR_CATALOG and 0 < start <= START <= now() < end, "unexpected season")
    with contextlib.closing(sqlite3.connect(PROGRESS.as_uri() + "?mode=rw", uri=True)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        require(not db.execute("SELECT 1 FROM season_cycles WHERE mode='seasonal' AND cycle_id<>? AND starts_at>=?",
                               (UNTAR, START)).fetchone(), "conflicting season")
        require(not db.execute("""SELECT 1 FROM seasonal_modifier_catalogs
            WHERE (cycle_id<>? AND source_id=?) OR (cycle_id=? AND (source_id,starts_at,ends_at)<>(?,?,?))""",
                               (UNTAR, catalog, UNTAR, catalog, start, end)).fetchone(), "catalog conflict")
        row = db.execute("""SELECT starts_at,ends_at,enabled,upstream_contract FROM season_cycles
                            WHERE mode='seasonal' AND cycle_id=?""", (UNTAR,)).fetchone()
        expected = (START, end, 1, "direct_profile")
        require(row is None or row == expected, "existing cycle differs")
        if commit and row is None:
            db.execute("""INSERT INTO season_cycles(mode,cycle_id,starts_at,ends_at,enabled,upstream_contract)
                          VALUES('seasonal',?,?,?,?,?)""", (UNTAR, *expected))


def collect_untar(env, ids, frozen):
    _, probe = execute("probe", ["probe-seasonal-start"], env, ids, frozen)
    if probe.get("ready") is not True:
        event("waiting", cycle=UNTAR, reason=probe.get("reason"))
        return
    register_untar(probe, commit=False)
    args = env, ids, seasonal(UNTAR), UNTAR
    started, index_result = execute("index-seasonal", ["sync-nickname-index", "seasonal"], *args)
    require(index_result.get("cycleId") == UNTAR and index_result.get("mode") == "seasonal"
            and index_result.get("dryRun") is False and index_result["lastPollAt"] >= started
            and query(PROGRESS, f"SELECT 1 FROM seasonal_player_index WHERE cycle_id='{UNTAR}' LIMIT 1"),
            "seasonal index unavailable")
    register_untar(probe, commit=True)
    env = dict(env, SEASONAL_CATALOG_ID=probe["catalog"], SEASONAL_ENDS_AT=str(probe["end"]))
    args = env, ids, seasonal(UNTAR), UNTAR
    started, report = execute("profiles-seasonal", ["sync-seasonal-profiles", PROGRESS, PLAYERS], *args)
    require(report.get("cycleId") == UNTAR and report["at"] >= started, "invalid seasonal report")
    if report["stopped"] or report["backlog"] or report["errors"] or not report["current"]:
        event("pending", cycle=UNTAR, backlog=report["backlog"], current=report["current"])
        return
    require(query(PROGRESS, f"SELECT source_id,starts_at,ends_at FROM seasonal_modifier_catalogs WHERE cycle_id='{UNTAR}'")
            == [(probe["catalog"], probe["start"], probe["end"])], "missing matching modifiers")
    execute("seasonal-journal", ["install-leaderboard-seasonal-journal", PROGRESS], *args)
    started, rank = execute("seasonal-ranking", ["refresh-leaderboard-seasonal", UNTAR, PROGRESS, PLAYERS,
                             RANKS, env["TARKOVSTATS_NATIVE_RANK_ACTIVITY_CUTOFF_MS"], env[SAMPLE]], *args)
    require(rank["generatedAt"] >= started and pointers()["rank"]["seasonal:" + UNTAR]
            == (rank["generation"], rank["generatedAt"]), "seasonal publication not committed")
    event("complete", scope=UNTAR, current=report["current"], generation=rank["generation"])


def main():
    import fcntl
    require(len(RUN) == 32 and os.getuid() == 1001, "requires systemd service")
    require(os.environ.get("LISTEN_FDS") == "3" and os.environ.get("LISTEN_PID") == str(os.getpid()),
            "missing systemd locks")
    fds = dict(zip(os.environ["LISTEN_FDNAMES"].split(":"), range(3, 6)))
    for key, lock in (("deploy", "/run/lock/tarkovstats-deploy.lock"),
                      ("background", "/run/tarkovstats-background-job.lock"),
                      ("sync", "/run/tarkovstats-data-sync.lock")):
        fd = fds[key]
        require(os.path.samestat(os.fstat(fd), os.stat(lock)), "lock changed")
        try:
            fcntl.flock(fd, fcntl.LOCK_NB | (fcntl.LOCK_SH if key == "deploy" else fcntl.LOCK_EX))
        except BlockingIOError:
            if sys.argv[1:] != ["--untar"]:
                raise
            event("deferred", lock=key)
            return
    untar = sys.argv[1:] == ["--untar"]
    env = env_for_jobs(untar)
    ids, frozen = sources(), seasonal()
    guard(ids, frozen)
    event("preflight", revision=(APP / "REVISION").read_text().strip(), seasonal=frozen)
    if sys.argv[1:] == ["--check"]:
        return
    if untar:
        return collect_untar(env, ids, frozen)
    require(sys.argv[1:] == ["--offseason"], "explicit scope required")
    with tempfile.TemporaryDirectory(prefix="feeds-", dir=SCRATCH) as staging:
        args = dict(env, TARKOVSTATS_NIGHT_RANGES=staging), ids, frozen
        for mode in MODES:
            index(mode, args)
        _, receipt = execute("feeds", ["stage-night-feeds"], *args)
        require(receipt.get("ok") is True, "incomplete feed staging")
        profiles(args)
    args = env, ids, frozen
    ranks(args)
    publications(args)
    guard(ids, frozen)
    event("complete", seasonal=frozen, scope="offseason")


if __name__ == "__main__":
    main()
