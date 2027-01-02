"""Synthetic persistent-cohort worker ABBA: distinct owners, matched and fallback.
Usage: python scripts/benchmark-persistent-fallback-reuse.py before-worker [after-worker]
No production data or network access.
"""
import argparse
from contextlib import closing
import datetime as dt
import json
import os
from pathlib import Path
import sqlite3
import statistics
import subprocess
import tempfile
import time

COLS = """hours REAL,pmc_raids INTEGER,pvp_stats_known INTEGER,profile_updated_at INTEGER,
kd_ratio REAL,pmc_kd_ratio REAL,kills_per_raid REAL,pmc_survival_rate REAL,
longest_win_streak INTEGER,level INTEGER,pvp_stats_version INTEGER,pmc_killed_pmc INTEGER"""
INDEX = """hours,pmc_raids,pvp_stats_known,profile_updated_at,aid,kd_ratio,pmc_kd_ratio,
kills_per_raid,pmc_survival_rate,longest_win_streak,level,pvp_stats_version,pmc_killed_pmc"""
SCHEMA = f"""
CREATE TABLE players(aid INTEGER PRIMARY KEY,{COLS});
CREATE TABLE mode_players(mode TEXT NOT NULL,aid INTEGER,{COLS},PRIMARY KEY(mode,aid));
CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY);
CREATE INDEX idx_players_cohort ON players({INDEX});
CREATE INDEX idx_mode_players_cohort ON mode_players(mode,{INDEX});
CREATE TABLE unrelated(n INTEGER);INSERT INTO unrelated VALUES(0);
"""

def row(aid,now):
    hours=50+(aid*37)%4950+(aid%10)/10
    raids=20+(aid*13)%1500
    return (aid,hours,raids,int(aid%17!=0),now-(aid%120)*86400000,
            None if aid%31==0 else ((aid*17)%900)/37,
            None if aid%29==0 else ((aid*19)%200)/53,
            ((aid*23)%300)/59,0 if aid%11==0 else (aid*7)%1000/10,
            aid%41,1+aid%79,int(aid%23!=0),aid%raids)

def seed(db):
    now=int(dt.datetime.now(dt.timezone.utc).timestamp()*1000)
    db.executescript("PRAGMA journal_mode=WAL;"+SCHEMA)
    db.executemany("INSERT INTO players VALUES("+",".join("?"*13)+")",(row(a,now) for a in range(1,138001)))
    db.executemany("INSERT INTO mode_players VALUES('pve',"+",".join("?"*13)+")",(row(a,now) for a in range(1,94001)))
    db.executemany("INSERT INTO excluded_players VALUES(?)",((a,) for a in range(101,138001,101)))
    db.commit()

def run(binary,path,writer,queries,churn):
    proc=subprocess.Popen([str(binary)],env={**os.environ,"SQLITE_PATH":str(path)},stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,encoding="utf-8")
    outputs=[];timings=[]
    try:
        for i,job in enumerate(queries):
            if churn and i%churn==0:
                writer.execute("UPDATE unrelated SET n=n+1");writer.commit()
            request={"version":1,"id":i+1,"args":[job]}
            start=time.perf_counter();proc.stdin.write(json.dumps(request)+"\n");proc.stdin.flush()
            result=json.loads(proc.stdout.readline());timings.append((time.perf_counter()-start)*1000)
            if result.get("id")!=i+1 or "result" not in result:raise RuntimeError(result)
            outputs.append(result["result"])
        proc.stdin.close()
        if proc.wait(timeout=10)!=0:raise RuntimeError(proc.returncode)
    finally:
        if proc.poll() is None:proc.kill();proc.wait()
    return timings,outputs

def stat(xs):
    a=sorted(xs);return {"n":len(a),"p50":round(statistics.median(a),2),"p95":round(a[int(.95*len(a))],2)}

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before",type=Path);parser.add_argument("after",type=Path,nargs="?")
    parser.add_argument("--churn",type=int,default=0)
    parser.add_argument("--scenario",choices=["matched","population"],action="append")
    args=parser.parse_args()
    binaries={"before":args.before.resolve(strict=True)}
    if args.after:binaries["after"]=args.after.resolve(strict=True)
    order=["before","after","after","before"] if args.after else ["before"]
    with tempfile.TemporaryDirectory(prefix="persistent-cohort-bench-") as directory:
        path=Path(directory)/"players.db"
        with closing(sqlite3.connect(path)) as writer:
            seed(writer)
            for mode,recent in [("regular","all"),("pve","all"),("pve","90d")]:
                for scenario in args.scenario or ("matched","population"):
                    queries=[]
                    for i in range(24):
                        aid=11+i*103
                        _,hours,raids,*_=row(aid,0)
                        if scenario=="population":hours,raids=1e8,1e8
                        job={"kind":"persistent","mode":mode,"args":[hours,raids,aid,"hours","median" if i%2 else "trimmed_mean",recent,{"kd_ratio":2.5,"pmc_kd_ratio":1,"kills_per_raid":3,"killed_pmc_per_raid":0.5,"pmc_survival_rate":50,"longest_win_streak":4,"level":25}]}
                        queries.append(job)
                    expected=None; samples=collections_default(order)
                    for role in order:
                        elapsed,results=run(binaries[role],path,writer,queries,args.churn)
                        if expected is None:expected=results
                        if results!=expected:raise AssertionError((mode,recent,scenario,role))
                        if any(r["strategy"]!=scenario for r in results):raise AssertionError(("strategy",mode,recent,scenario))
                        samples[role].append(elapsed)
                    for role,runs in samples.items():
                        print(json.dumps({"mode":mode,"period":recent,"scenario":scenario,"role":role,"strategy":scenario,"churn":args.churn,"exact_json":True,"first_four":stat([x for s in runs for x in s[:4]]),"remaining":stat([x for s in runs for x in s[4:]])}))
def collections_default(order):return {k:[] for k in set(order)}
if __name__=="__main__":main()
