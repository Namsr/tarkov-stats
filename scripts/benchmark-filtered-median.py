"""Compare exact worker JSON and latency for synthetic filtered median requests.

Usage: python scripts/benchmark-filtered-median.py BEFORE_WORKER AFTER_WORKER
No network or production data. OS page cache is not flushed.
"""
import json
import os
from pathlib import Path
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time

FIELDS = "hours REAL,total_raids INTEGER,pmc_raids INTEGER,scav_raids INTEGER,survival_rate REAL,kd_ratio REAL,pmc_kd_ratio REAL,kills_per_raid REAL,total_kills INTEGER,deaths INTEGER,killed_pmc INTEGER,run_through INTEGER,longest_win_streak INTEGER,achv_count INTEGER,level INTEGER,prestige INTEGER,pmc_survival_rate REAL"


def metrics(aid):
    hours = 30 + (aid * 37) % 6000 + (aid % 10) / 10
    raids = 1 + aid * 13 % 1700
    scav = aid % 300
    total = raids + scav
    survived = aid * 7 % total
    deaths = total - survived
    kills = aid * 17 % (total * 5 + 1)
    pmc = aid * 19 % (kills + 1)
    return (hours, total, raids, scav, 100 * survived / total, kills / max(1, deaths),
            None if aid % 19 == 0 else pmc / max(1, deaths - scav), kills / total,
            kills, deaths, pmc, aid % 11, aid % 13, aid % 190, aid % 79 + 1, aid % 5,
            None if aid % 17 == 0 else 100 * (aid % raids) / raids)


def seed(players, progression, now):
    updated = lambda a: now - (a % 120 + 0.5) * 86_400_000
    with sqlite3.connect(players) as db:
        db.executescript(f"CREATE TABLE players(aid INTEGER PRIMARY KEY,profile_updated_at INTEGER,pvp_stats_known INTEGER,{FIELDS}); CREATE TABLE mode_players(mode TEXT,aid INTEGER,profile_updated_at INTEGER,pvp_stats_known INTEGER,{FIELDS},PRIMARY KEY(mode,aid)); CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE INDEX px_hours ON players(hours);CREATE INDEX px_raids ON players(pmc_raids);CREATE INDEX mx_hours ON mode_players(mode,hours);CREATE INDEX mx_raids ON mode_players(mode,pmc_raids);")
        for mode, count in [("regular", 138_000), ("pve", 94_000)]:
            table = "players" if mode == "regular" else "mode_players"
            db.executemany(f"INSERT INTO {table} VALUES(" + ("'pve'," if mode == "pve" else "") + ",".join("?" * 20) + ")", ((a, int(updated(a)), int(a % 13 != 0), *metrics(a)) for a in range(1, count + 1)))
        db.executemany("INSERT INTO excluded_players VALUES(?)", ((a,) for a in range(97, 138_001, 97)))
    with sqlite3.connect(progression) as db:
        db.executescript("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,lifetime_pvp_hours REAL,confirmed_banned INTEGER,pmc_raids INTEGER,scav_raids INTEGER,PRIMARY KEY(mode,cycle_id,aid));CREATE TABLE progression_snapshots(mode TEXT,cycle_id TEXT,aid INTEGER,profile_updated_at INTEGER,total_raids INTEGER,pmc_raids INTEGER,scav_raids INTEGER,survived INTEGER,deaths INTEGER,total_kills INTEGER,killed_pmc INTEGER,run_through INTEGER,longest_win_streak INTEGER,level INTEGER,prestige INTEGER,achv_count INTEGER,achievements TEXT,pmc_survived INTEGER,pmc_deaths INTEGER,pmc_kills INTEGER);CREATE INDEX idx_progression_snapshots_identity_time ON progression_snapshots(mode,cycle_id,aid,profile_updated_at);")
        def profile(a):
            h, _, raids, scav, *_ = metrics(a)
            return (a,int(updated(a)),h,int(a%97==0),raids,scav)
        def snapshot(a):
            _,total,raids,scav,survival,_,_,_,kills,deaths,pmc,run,streak,achv,level,prestige,_ = metrics(a)
            return (a,int(updated(a)),total,raids,scav,round(survival*total/100),deaths,kills,pmc,run,streak,level,prestige,achv, "[]", a%raids,deaths,pmc)
        db.executemany("INSERT INTO player_profiles VALUES('seasonal','bench',?,?,?,?,?,?)", (profile(a) for a in range(1, 60_001)))
        db.executemany("INSERT INTO progression_snapshots VALUES('seasonal','bench',"+",".join("?"*18)+")", (snapshot(a) for a in range(1,60_001)))


def run(binary, players, progression, jobs):
    process = subprocess.Popen([str(binary)], env={**os.environ, "SQLITE_PATH": str(players), "PROGRESSION_SQLITE_PATH": str(progression)}, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8")
    result, times = [], []
    try:
        for i, job in enumerate(jobs):
            start = time.perf_counter()
            process.stdin.write(json.dumps({"version":1,"id":i+1,"args":[job]}) + "\n")
            process.stdin.flush()
            value = json.loads(process.stdout.readline())
            times.append((time.perf_counter()-start)*1000)
            if value.get("id") != i+1 or "result" not in value:
                raise RuntimeError(value)
            result.append(value["result"])
        process.stdin.close()
        if process.wait(timeout=10) != 0:
            raise RuntimeError(process.returncode)
    finally:
        if process.poll() is None:
            process.kill(); process.wait()
    return result,times


def main():
    before, after = [Path(p).resolve(strict=True) for p in sys.argv[1:]]
    now = int(time.time()*1000)
    with tempfile.TemporaryDirectory(prefix="filtered-median-") as temp:
        players, progression = Path(temp)/"players.db", Path(temp)/"progression.db"
        seed(players, progression, now)
        jobs=[]
        for mode in ("regular","pve","seasonal"):
            for statistic in ("median","trimmed_mean"):
                for min_hours,max_hours,period in [(320,5500,"all"),(700,4300,"90d")]:
                    args = (["hours","kd_ratio",40,statistic,period,min_hours,max_hours,True]
                        if mode != "seasonal" else [{"cycleId":"bench","period":period,"statistic":statistic,"dimension":"hours","metric":"kd_ratio","min":min_hours,"max":max_hours,"now":now}])
                    jobs.append({"kind":"seasonal_average" if mode=="seasonal" else "persistent_average","mode":mode,"args":args})
        baseline=None
        grouped={"before":[[] for _ in jobs],"after":[[] for _ in jobs]}
        for role, binary in [("before",before),("after",after),("after",after),("before",before)]:
            results, times = run(binary, players, progression, jobs)
            if baseline is None: baseline=results
            if results!=baseline:
                raise RuntimeError(f"Different JSON at jobs {[(i,j['mode']) for i,j in enumerate(jobs) if results[i]!=baseline[i]]}")
            for bucket,elapsed in zip(grouped[role],times): bucket.append(elapsed)
        for i,job in enumerate(jobs):
            print(json.dumps({"mode":job['mode'],"args":job['args'],"exact_json":True,"before_ms":[round(n,2) for n in grouped['before'][i]],"after_ms":[round(n,2) for n in grouped['after'][i]],"before_median":round(statistics.median(grouped['before'][i]),2),"after_median":round(statistics.median(grouped['after'][i]),2)}))


if __name__ == "__main__":
    main()
