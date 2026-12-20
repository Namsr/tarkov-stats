"""Private host contract. Synthetic Docker+SQLite WAL only."""
import base64,json,re,uuid
STEPS=(("stock_selected","stock_wal_ready"),("candidate_selected","candidate_wal_ready","uncertainty_held","candidate_terminal","explicit_return_authorized","stock_returned","stock_wal_ready"))
FIELDS=set("version manifest boot ordinal disk dbDev dbIno volDev volIno scope roles steps launchChallenge daemonGeneration writerGeneration".split())
def need(x):
    if not x: raise ValueError("invalid WAL receipt")
def pin(x):return type(x)is str and bool(re.fullmatch(r"[a-f0-9]{64}",x)) and x!="0"*64
def pairs(rows):
    d={}
    for k,v in rows:
        need(k not in d);d[k]=v
    return d
def parse_line(line,i,c,manifest,disk):
    need(type(i)is int and i in (1,2) and all(map(pin,(c,manifest,disk))))
    head="STAGE4_ROLE_RECEIPT:"+c+":"
    need(type(line)is str and line.startswith(head) and len(line)<2900)
    raw=base64.b64decode(line[len(head):],validate=True)
    q=json.loads(raw,object_pairs_hook=pairs)
    need(base64.b64encode(raw).decode()==line[len(head):] and len(raw)<=2048 and (json.dumps(q,sort_keys=True,separators=(",",":"))+"\n").encode()==raw)
    need(type(q)is dict and set(q)==FIELDS)
    need(q["version"]=="stage4-disposable-docker-wal/v1" and q["scope"]=="synthetic-docker-wal-only")
    need(q["manifest"]==manifest and q["disk"]==disk and q["launchChallenge"]==c and type(q["ordinal"]) is int and q["ordinal"]==i)
    identity=uuid.UUID(q["boot"]);need(str(identity)==q["boot"] and identity.version==4)
    need(all(type(q[k]) is int and 0<q[k]<(1<<63) for k in ("dbDev","dbIno","volDev","volIno")))
    need(q["dbDev"]==q["volDev"] and q["dbIno"]!=q["volIno"])
    need(set(q["roles"])=={"stock","candidate"} and all(map(pin,q["roles"].values())) and q["roles"]["stock"]!=q["roles"]["candidate"])
    need(pin(q["daemonGeneration"]) and pin(q["writerGeneration"]))
    need(type(q["steps"]) is list and len(q["steps"])==len(STEPS[i-1]))
    accepted=[("stock",False,1,0),("stock",True,1,0)] if i==1 else [("candidate",False,0,1),("candidate",True,0,1),("candidate",False,0,1),("none",False,0,1),("none",False,0,1),("stock",False,1,1),("stock",True,1,1)]
    for n,(s,event,shape) in enumerate(zip(q["steps"],STEPS[i-1],accepted),1):
        need(type(s)is dict and set(s)=={"seq","event","walReadback","exclusiveWriter","oldEffects","candidateEffects"})
        need(type(s["seq"])is int and s["seq"]==n and s["event"]==event and type(s["walReadback"])is bool)
        need(type(s["oldEffects"])is int and type(s["candidateEffects"])is int)
        need(tuple(s[k] for k in ("exclusiveWriter","walReadback","oldEffects","candidateEffects"))==shape)
    return q
def validate_lines(a,b,manifest,disk,first,second):
    need(all(map(pin,(manifest,disk,first,second))) and first!=second)
    l,r=parse_line(a,1,first,manifest,disk),parse_line(b,2,second,manifest,disk)
    need(all(l[k]==r[k] for k in ("roles","dbDev","dbIno","volDev","volIno")))
    need(all(l[k]!=r[k] for k in ("boot","daemonGeneration","writerGeneration")))
    return l,r
