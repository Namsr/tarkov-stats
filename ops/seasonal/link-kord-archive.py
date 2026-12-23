#!/usr/bin/env python3
"""Verify the frozen final-scan archive; install only additive catalog and view.
No player fetch, snapshot rewrite, history copy or scan. Run first without --apply.
"""
import argparse, hashlib, json, sqlite3
from pathlib import Path
CYCLE="kord-breach-s1"
ID="69e232a764dfe95549003f0f"
VIEW="""CREATE VIEW seasonal_snapshot_modifier_history AS
 SELECT s.id AS snapshot_id,s.cycle_id,s.aid,s.profile_updated_at,
 CASE WHEN json_valid(s.stats_json) THEN json_extract(s.stats_json,'$.selectedSeasonalPerkIds') END AS selected_ids,
 o.personal_perk_ids AS observed_personal_ids
 FROM progression_snapshots s LEFT JOIN seasonal_profile_observations o
 ON o.cycle_id=s.cycle_id AND o.aid=s.aid AND o.profile_updated_at=s.profile_updated_at
 WHERE s.mode='seasonal'"""
def main():
 a=argparse.ArgumentParser()
 for k in ("db","catalog","dictionary","schema"):a.add_argument("--"+k,required=True,type=Path)
 a.add_argument("--apply",action="store_true"); x=a.parse_args()
 meta=json.loads(x.catalog.read_bytes())["data"]; d=json.loads(x.dictionary.read_bytes())
 if meta["id"]!=ID:raise ValueError("unexpected final-scan source season")
 raw={item["id"]:(group,item["points"]) for group in ("personal","common") for item in meta["perks"][group]}
 if raw.keys()!=d.keys() or any(raw[k][1]!=v["points"] for k,v in d.items()):raise ValueError("definition IDs or scores do not match frozen source")
 for k,v in d.items(): v["group"]=raw[k][0]
 db=sqlite3.connect(x.db.resolve().as_uri()+"?mode="+("rw" if x.apply else "ro"),uri=True,timeout=.25)
 db.execute("PRAGMA busy_timeout=250")
 cycle=db.execute("SELECT starts_at,ends_at FROM season_cycles WHERE mode='seasonal' AND cycle_id=?",(CYCLE,)).fetchone()
 if not cycle or cycle[0]>meta["end"] or (cycle[1] and cycle[1]<meta["start"]):raise ValueError("archive scope mismatch")
 q="""SELECT count(*) FROM seasonal_profile_observations o JOIN progression_snapshots s ON s.mode='seasonal'
 AND s.cycle_id=o.cycle_id AND s.aid=o.aid AND s.profile_updated_at=o.profile_updated_at
 WHERE o.cycle_id=? AND o.personal_perk_ids IS NOT NULL"""
 n=db.execute(q,(CYCLE,)).fetchone()[0]
 if n<=0:raise ValueError("no version-matched observations")
 doc=json.dumps(d,sort_keys=True,ensure_ascii=False,separators=(",",":"))
 print("exact historical snapshot matches:",n,"catalog definitions:",len(d),"frozen source sha256:",hashlib.sha256(x.catalog.read_bytes()).hexdigest())
 if not x.apply:return
 with db:
  db.execute("BEGIN IMMEDIATE")
  db.execute(x.schema.read_text())
  row=(CYCLE,ID,meta["start"],meta["end"],doc)
  prev=db.execute("SELECT cycle_id,source_id,starts_at,ends_at,definitions FROM seasonal_modifier_catalogs WHERE cycle_id=?",(CYCLE,)).fetchone()
  if prev and prev!=row:raise ValueError("existing catalog differs; untouched")
  if not prev:db.execute("INSERT INTO seasonal_modifier_catalogs VALUES(?,?,?,?,?)",row)
  prev=db.execute("SELECT sql FROM sqlite_master WHERE name='seasonal_snapshot_modifier_history'").fetchone()
  if prev and prev[0]!=VIEW:raise ValueError("existing view differs; untouched")
  if not prev:db.execute(VIEW)
 print("linked in place; original snapshots and original observations retained")
if __name__=="__main__":main()
