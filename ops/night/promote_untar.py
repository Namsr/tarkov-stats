"""One-way web promotion after the native collector publishes a nonempty S2 ranking."""
import contextlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time
import urllib.request

OLD = "kord-breach-s1"
NEW = "untar-control-s2"
CATALOG = "6ae4930d8814ccf1cd045e5b"
START = 1798232400000
STATE = Path("/var/lib/tarkovstats-untar-switch")
WEB = "tarkovstats-host-web.service"


def candidate(data, now):
    with contextlib.ExitStack() as stack:
        def db(name):
            uri = (data / name).as_uri() + "?mode=ro"
            return stack.enter_context(contextlib.closing(sqlite3.connect(uri, uri=True, timeout=2)))

        profiles = db("progression.db")
        profiles.execute("BEGIN")
        row = profiles.execute("""
            SELECT s.ends_at, m.value FROM season_cycles s
            JOIN seasonal_profile_sync_meta m ON m.cycle_id=s.cycle_id AND m.key='last_summary'
            JOIN seasonal_modifier_catalogs c ON c.cycle_id=s.cycle_id AND c.ends_at=s.ends_at
            WHERE s.mode='seasonal' AND s.cycle_id=? AND s.enabled=1 AND s.starts_at=?
            AND s.upstream_contract='direct_profile' AND s.ends_at>?
            AND c.source_id=? AND c.starts_at>0 AND c.starts_at<=s.starts_at
            AND EXISTS (SELECT 1 FROM season_cycles WHERE mode='seasonal' AND cycle_id=? AND enabled=1)
            AND NOT EXISTS (SELECT 1 FROM season_cycles WHERE mode='seasonal' AND cycle_id<>?
                            AND enabled=1 AND starts_at>=s.starts_at)
        """, (NEW, START, now, CATALOG, OLD, NEW)).fetchone()
        if not row:
            return None
        end, raw = row
        report = json.loads(raw)
        if (report.get("cycleId") != NEW or report.get("stopped") is not False
                or report.get("errors") != 0 or report.get("backlog") != 0
                or report.get("current", 0) < 1 or not START <= report["at"] <= now):
            return None
        ranks = db("leaderboards.db")
        top = ranks.execute("""
            SELECT c.generation, o.aid FROM leaderboard_current c
            JOIN leaderboard_generations g USING(scope,generation,generated_at)
            JOIN leaderboard_order o USING(scope,generation)
            JOIN leaderboard_members m USING(scope,generation,aid)
            WHERE c.scope=? AND c.generated_at BETWEEN ? AND ? AND g.ranked_count>0
              AND o.sort='primary' AND o.ordinal=1 AND m.status='ranked'
        """, ("seasonal:" + NEW, report["at"], now)).fetchone()
        if not top:
            return None
        saved = profiles.execute("""
            SELECT 1 FROM player_profiles p JOIN progression_snapshots s
              USING(mode,cycle_id,aid,profile_updated_at)
            WHERE p.mode='seasonal' AND p.cycle_id=? AND p.aid=? AND p.confirmed_banned=0
              AND p.profile_updated_at BETWEEN ? AND ? LIMIT 1
        """, (NEW, top[1], START, now)).fetchone()
        return [end, top[0]] if saved else None


def api(path):
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with client.open("http://127.0.0.1:3001/api/" + path, timeout=3) as response:
        return json.loads(response.read(256 * 1024))


def visible(cycle, generation=None):
    cycles = api("seasonal/cycles")
    if not cycles or cycles[0]["cycleId"] != cycle:
        return False
    url = "leaderboard?mode=pvp-season&limit=1"
    def published(data, expected):
        return data["meta"]["cycleId"] == expected and bool(data["top"])
    current = api(url)
    if not published(current, cycle):
        return False
    if cycle == OLD:
        return True
    return (current["meta"]["generation"] == generation
            and any(row["cycleId"] == OLD for row in cycles)
            and published(api(url + "&cycle=" + OLD), OLD))


def restart(cycle, generation=None):
    subprocess.run(["systemctl", "restart", WEB], check=True, timeout=90)
    for _ in range(12):
        try:
            if visible(cycle, generation):
                return
        except (OSError, ValueError, KeyError, TypeError):
            pass
        time.sleep(1)
    raise RuntimeError("season verification failed")


def write(name, value):
    tmp = STATE / (name + ".tmp")
    with tmp.open("w") as stream:
        stream.write(str(value))
        tmp.chmod(0o644)
        stream.flush()
        os.fsync(stream.fileno())
    tmp.replace(STATE / name)


def promote():
    active = STATE / "active"
    if (STATE / "confirmed").exists():
        return
    if active.exists():
        # A previous invocation stopped before confirming. Recover first.
        active.rename(STATE / "interrupted")
        restart(OLD)
        return
    # SQLite and all database payloads are handled without root privileges.
    result = subprocess.run([sys.executable, "-I", "-B", __file__, "--candidate"],
                            user="tarkov-web", group="tarkov-web", extra_groups=[],
                            stdout=subprocess.PIPE, check=True, timeout=20)
    ready = json.loads(result.stdout)
    if ready is None:
        print("Waiting for a completed UNTAR ranking")
        return
    end, generation = ready
    if not (type(end) is int and time.time_ns() // 1000000 < end <= 9007199254740991
            and type(generation) is int and generation > 0):
        raise ValueError("invalid promotion receipt")
    if not visible(OLD):
        raise RuntimeError("unexpected public season")
    write("active", end)
    try:
        restart(NEW, generation)
        write("confirmed", generation)
    except Exception:
        active.rename(STATE / "failed")
        restart(OLD)
        raise
    print("Verified UNTAR Control and Kord Breach", generation)


def main():
    if sys.argv[1:] == ["--candidate"]:
        print(json.dumps(candidate(Path("/data"), time.time_ns() // 1000000)))
        return
    import fcntl
    with open("/run/lock/tarkovstats-deploy.lock", "rb") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("Promotion deferred while the host is busy")
            return
        promote()


if __name__ == "__main__":
    main()
