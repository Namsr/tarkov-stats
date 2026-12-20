"""Render exact closed private NoCloud leaf content; never mount, build media or boot."""
import base64, hashlib, json, os, re, stat, sys
from pathlib import Path
BOOTSTRAP="8254169e78fa34f8dd664086008b59baa2ac5b4836734457cc45e2aebc59860f"
RUNNER="ff046eee4489d1bc4fa7d69de60d0708a036881e19efc81d6e8e69601283b352"
POWER="8bb2e4131331c15c97d513019e693c94f01d66facc7f7c5a13aa6cfbf880ce19"
ROLE="732069341471c5b00fa0fdbce2d77071af9b7625f1cb368a0887fcde60602e17"
PREP="884148a1e762e991e5d6af299454a3973648b6d98bc02e35be989963ddc26c01"
PREP_ENTRY="/run/stage4-seed-prepare-v1.py"
POWER_ENTRY="/opt/stage4-disposable-cold-v2/power_gate_wal_v1.py"
PY=["/usr/bin/python3","-I","-B"]
BOOT_WITNESS="import os,re,stat,sys\nfrom pathlib import Path\nif len(sys.argv)==2 and os.geteuid()==0 and re.fullmatch(r\"[a-f0-9]{64}\",sys.argv[1]):\n try:\n  if Path(\"/sys/class/dmi/id/product_name\").read_bytes()==b\"Stage4-WAL-Disposable-v1\\n\":\n   fd=os.open(\"/dev/ttyS0\",os.O_NOFOLLOW|os.O_WRONLY|os.O_NOCTTY|os.O_NONBLOCK|os.O_CLOEXEC)\n   try:\n    s=os.fstat(fd)\n    if stat.S_ISCHR(s.st_mode) and (os.major(s.st_rdev),os.minor(s.st_rdev),s.st_uid)==(4,64,0):\n     os.write(fd,(\"STAGE4_GUEST_PROGRESS:\"+sys.argv[1]+\":seed_bootcmd\\n\").encode(\"ascii\"))\n   finally:os.close(fd)\n except OSError:pass\n"
BOOT_PATH_OBSERVER="SOURCE=\"\\\"\\\"\\\"Private, read-only guest diagnostic. No manager changes or workload invocation.\\\"\\\"\\\"\\nimport hashlib,json,os,re,selectors,stat,subprocess,sys,time\\nfrom pathlib import Path\\nKEYS={\\n \\\"cloud-init-main.service\\\":\\\"main\\\",\\\"cloud-init-local.service\\\":\\\"local\\\",\\n \\\"cloud-init-network.service\\\":\\\"network\\\",\\\"cloud-config.service\\\":\\\"config\\\",\\n \\\"cloud-final.service\\\":\\\"final\\\",\\\"network-online.target\\\":\\\"net_online\\\",\\n \\\"systemd-networkd-wait-online.service\\\":\\\"net_wait\\\",\\\"time-sync.target\\\":\\\"time_target\\\",\\n \\\"systemd-time-wait-sync.service\\\":\\\"time_wait\\\",\\\"cloud-init.target\\\":\\\"cloud_target\\\",\\n}\\nSTATES={\\\"active\\\",\\\"inactive\\\",\\\"activating\\\",\\\"deactivating\\\",\\\"failed\\\",\\\"reloading\\\",\\\"maintenance\\\"}\\nJOBS={\\\"start\\\",\\\"stop\\\",\\\"reload\\\",\\\"restart\\\",\\\"try-restart\\\",\\\"reload-or-start\\\",\\\"reload-or-restart\\\",\\\"verify-active\\\"}\\nJOB_STATES={\\\"waiting\\\",\\\"running\\\"}\\nOPEN=os.O_NOFOLLOW|os.O_CLOEXEC|os.O_NONBLOCK|os.O_RDONLY\\nPREP_SHA=\\\"884148a1e762e991e5d6af299454a3973648b6d98bc02e35be989963ddc26c01\\\"\\nSTEPS=(0,8,24,55,110)\\nENV={\\\"PATH\\\":\\\"/usr/bin:/bin\\\",\\\"LANG\\\":\\\"C\\\",\\\"LC_ALL\\\":\\\"C\\\",\\\"SYSTEMD_PAGER\\\":\\\"cat\\\"}\\ndef need(ok):\\n if not ok:raise ValueError(\\\"fixture observation boundary\\\")\\ndef shape(k,r,n):\\n need(type(k)is dict and set(k)=={\\\"type\\\",\\\"data\\\"} and k[\\\"type\\\"]==r)\\n a,=k[\\\"data\\\"];need(type(a)is list and len(a)<=n)\\n return a\\ndef unique(items):\\n d={}\\n for k,v in items:\\n  need(k not in d);d[k]=v\\n return d\\ndef query(method,*extra):\\n end=time.monotonic()+2\\n argv=(\\\"/usr/bin/busctl\\\",\\\"--system\\\",\\\"--no-pager\\\",\\\"--auto-start=no\\\",\\\"--allow-interactive-authorization=no\\\",\\n       \\\"--timeout=1\\\",\\\"--json=short\\\",\\\"call\\\",\\\"org.freedesktop.systemd1\\\",\\\"/org/freedesktop/systemd1\\\",\\n       \\\"org.freedesktop.systemd1.Manager\\\",method,*extra)\\n with subprocess.Popen(argv,stdin=subprocess.DEVNULL,stderr=subprocess.DEVNULL,stdout=subprocess.PIPE,env=ENV) as p:\\n  try:\\n   with selectors.DefaultSelector() as sel:\\n    sel.register(p.stdout,selectors.EVENT_READ)\\n    b=bytearray()\\n    while True:\\n     left=end-time.monotonic();need(left>0 and sel.select(left))\\n     w=os.read(p.stdout.fileno(),min(4096,32769-len(b)))\\n     if not w:break\\n     b.extend(w);need(len(b)<=32768)\\n   need(p.wait(timeout=max(.001,end-time.monotonic()))==0)\\n   return json.loads(b,object_pairs_hook=unique)\\n  finally:\\n   if p.poll() is None:p.kill();p.wait(timeout=1)\\ndef state(jobs,units):\\n j=[]\\n for row in shape(jobs,\\\"a(usssoo)\\\",128):\\n  need(type(row)is list and len(row)==6 and type(row[0])is int and all(type(x)is str for x in row[1:]))\\n  if row[1] in KEYS:j.append([KEYS[row[1]],row[2] if row[2] in JOBS else \\\"other\\\",row[3] if row[3] in JOB_STATES else \\\"other\\\"])\\n u=[]\\n for row in shape(units,\\\"a(ssssssouso)\\\",64):\\n  need(type(row)is list and len(row)==10 and type(row[0])is type(row[3])is str)\\n  if row[0] in KEYS:u.append([KEYS[row[0]],row[3] if row[3] in STATES else \\\"other\\\"])\\n j=sorted(j);u=sorted(u)\\n need(len({x[0] for x in j})==len(j) and len({x[0] for x in u})==len(u))\\n return j,u\\ndef file_hint(path,want,cap,hash_=None):\\n try:\\n  for p in path.parents:\\n   s=p.lstat()\\n   if not stat.S_ISDIR(s.st_mode) or s.st_uid!=0 or s.st_mode&0o022:return \\\"other\\\"\\n  fd=os.open(path,OPEN)\\n  with os.fdopen(fd,\\\"rb\\\") as f:\\n   s=os.fstat(f.fileno())\\n   if not stat.S_ISREG(s.st_mode) or s.st_uid!=0 or s.st_gid!=0 or s.st_nlink!=1 or stat.S_IMODE(s.st_mode)!=want or not 0<s.st_size<=cap:return \\\"other\\\"\\n   p=path.lstat()\\n   if (s.st_dev,s.st_ino,s.st_ctime_ns)!=(p.st_dev,p.st_ino,p.st_ctime_ns):return \\\"other\\\"\\n   if hash_ is not None:\\n    data=f.read(cap+1)\\n    if len(data)!=s.st_size or hashlib.sha256(data).hexdigest()!=hash_:return \\\"other\\\"\\n   end=os.fstat(f.fileno()); visible=path.lstat()\\n   if (end.st_dev,end.st_ino,end.st_ctime_ns,end.st_size)!=(s.st_dev,s.st_ino,s.st_ctime_ns,s.st_size):return \\\"other\\\"\\n   if (visible.st_dev,visible.st_ino,visible.st_ctime_ns,visible.st_size)!=(s.st_dev,s.st_ino,s.st_ctime_ns,s.st_size):return \\\"other\\\"\\n   return \\\"exact\\\"\\n except FileNotFoundError:return \\\"missing\\\"\\n except OSError:return \\\"unknown\\\"\\ndef emit(challenge,snap):\\n raw=json.dumps(snap,ensure_ascii=True,sort_keys=True,separators=(\\\",\\\",\\\":\\\"),allow_nan=False).encode(\\\"ascii\\\")\\n need(len(raw)<2048)\\n fd=os.open(\\\"/dev/ttyS0\\\",os.O_WRONLY|os.O_NOFOLLOW|os.O_NOCTTY|os.O_CLOEXEC|os.O_NONBLOCK)\\n try:\\n  t=os.fstat(fd)\\n  need(stat.S_ISCHR(t.st_mode) and (os.major(t.st_rdev),os.minor(t.st_rdev),t.st_uid)==(4,64,0))\\n  msg=b\\\"\\\\nSTAGE4_GUEST_PATH:\\\"+challenge.encode()+b\\\":\\\"+raw+b\\\"\\\\n\\\"\\n  need(os.write(fd,msg)==len(msg))\\n finally:os.close(fd)\\ndef main(args):\\n need(len(args)==2 and os.geteuid()==os.getegid()==0)\\n n,ch=args\\n need(n in (\\\"1\\\",\\\"2\\\") and re.fullmatch(r\\\"[a-f0-9]{64}\\\",ch))\\n need(Path(\\\"/proc/1/comm\\\").read_bytes()==b\\\"systemd\\\\n\\\"\\n      and Path(\\\"/sys/class/dmi/id/product_name\\\").read_bytes()==b\\\"Stage4-WAL-Disposable-v1\\\\n\\\")\\n need([s.partition(b\\\":\\\")[0].strip() for s in Path(\\\"/proc/net/dev\\\").read_bytes().splitlines()[2:]]==[b\\\"lo\\\"])\\n now=time.monotonic();instance=f\\\"iid-stage4-fixture-{n}-{ch[:24]}\\\"\\n base=Path(\\\"/var/lib/cloud/instances\\\")/instance/\\\"scripts/runcmd\\\"\\n for i,x in enumerate(STEPS,1):\\n  time.sleep(max(0,now+x-time.monotonic()))\\n  j=[];u=[];ok=False\\n  try:\\n   j,u=state(query(\\\"ListJobs\\\"),query(\\\"ListUnitsByPatterns\\\",\\\"asas\\\",\\\"0\\\",str(len(KEYS)),*KEYS))\\n   ok=True\\n  except (OSError,ValueError,TypeError,KeyError,AttributeError,subprocess.SubprocessError):pass\\n  p=file_hint(Path(\\\"/run/stage4-seed-prepare-v1.py\\\"),0o400,8192,PREP_SHA)\\n  r=file_hint(base,0o700,8192)\\n  elapsed=int((time.monotonic()-now)*1000)\\n  if not 0<=elapsed<=120000:return\\n  try:emit(ch,dict(sample=i,elapsed_ms=elapsed,units=u,jobs=j,bus_ok=ok,prep=p,runcmd=r))\\n  except (OSError,ValueError):pass\\nif __name__==\\\"__main__\\\":\\n try:main(sys.argv[1:])\\n except (OSError,ValueError,TypeError,KeyError):pass\\n\"\nimport os,re,subprocess,sys\nfrom pathlib import Path\nif len(sys.argv)==3 and sys.argv[1] in (\"1\",\"2\") and re.fullmatch(r\"[a-f0-9]{64}\",sys.argv[2]) and os.geteuid()==os.getegid()==0:\n try:\n  if Path(\"/proc/1/comm\").read_bytes()==b\"systemd\\n\" and Path(\"/sys/class/dmi/id/product_name\").read_bytes()==b\"Stage4-WAL-Disposable-v1\\n\":\n   argv=(\"/usr/bin/python3\",\"-I\",\"-B\",\"-c\",SOURCE,sys.argv[1],sys.argv[2])\n   subprocess.Popen(argv,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,\n       start_new_session=True,close_fds=True,env={\"LANG\":\"C\",\"PATH\":\"/usr/bin:/bin\"})\n except OSError:pass\n"
BASE_POLICY={"datasource_list":["NoCloud"],"manual_cache_clean":False,
             "network":{"config":"disabled"},"disable_network_activation":True}
def need(test):
    if not test:raise ValueError("private NoCloud source HOLD")
def pin(v):return type(v)is str and bool(re.fullmatch(r"[a-f0-9]{64}",v)) and v!="0"*64
def canon(v):return (json.dumps(v,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def digest(body):return hashlib.sha256(body).hexdigest()
def b64(body):return base64.b64encode(body).decode("ascii")
def load_prep(path):
    fd=os.open(path,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_RDONLY|os.O_CLOEXEC)
    with os.fdopen(fd,"rb") as f:
        s=os.fstat(f.fileno());need(s.st_uid==os.geteuid() and stat.S_ISREG(s.st_mode)
            and s.st_nlink==1 and not s.st_mode&0o022 and 0<s.st_size<=8192)
        b=f.read(8193);need(len(b)==s.st_size and digest(b)==PREP)
    return b
def build(prep,manifest,disk,first,second,boot1_auth,boot2_auth):
    """Opaque return authorization must be supplied, not generated by this renderer."""
    need(digest(prep)==PREP and all(map(pin,(manifest,disk,first,second,boot1_auth,boot2_auth))))
    need(first[:24]!=second[:24] and boot1_auth!=boot2_auth)
    expected=digest(canon(["stage4-explicit-fixture-return-v1",manifest,disk,second]).removesuffix(b"\n"))
    need(boot2_auth==expected)
    bundle={}
    for i,challenge,authorization in (("1",first,boot1_auth),("2",second,boot2_auth)):
        args=[i,manifest,challenge,disk]
        files={"meta-data":canon({"instance-id":"iid-stage4-fixture-"+i+"-"+challenge[:24],
            "local-hostname":"stage4-wal-disposable"}),
            "network-config":canon({"version":2,"ethernets":{}})}
        config=dict(disable_root=True,ssh_pwauth=False,users=[],package_update=False,package_upgrade=False,
            bootcmd=[PY+["-c",BOOT_WITNESS,challenge],PY+["-c",BOOT_PATH_OBSERVER,i,challenge]],
            package_reboot_if_required=False,write_files=[{"path":PREP_ENTRY,"owner":"root:root",
               "permissions":"0400","encoding":"b64","content":b64(prep)}],
            runcmd=[PY+["-c",BOOT_WITNESS.replace(":seed_bootcmd",":seed_runcmd"),challenge],
                    PY+[PREP_ENTRY,*args,authorization]],
            power_state={"mode":"poweroff","delay":"now","timeout":30,
                         "condition":PY+[POWER_ENTRY,"--permit",*args]})
        files["user-data"]=b"#cloud-config\n"+canon(config)
        need(sum(map(len,files.values()))<=32768)
        bundle["seed"+i]={"volumeId":"CIDATA","leaves":{k:{"sha256":digest(v),"base64":b64(v)}
                                                                for k,v in files.items()}}
    return {"scope":"synthetic-docker-wal-only","kind":"stage4-two-nocloud-seed-sources/v1",
        "dataDrive":{"type":"ext4","readOnly":True,"label":"STAGE4WAL","expectedGuestDevice":"/dev/vdb",
                     "rootMode":"0700","leafUID":0,"leafGID":0,"manifest":manifest,
                     "exactAssets":{"bootstrap_v4.py":BOOTSTRAP,"serial_runner.py":RUNNER,
                        "power_gate_wal_v1.py":POWER,"role_v1.py":ROLE}},
        "hostPrerequisites":{"dmiProduct":"Stage4-WAL-Disposable-v1","noNIC":True,
            "earlyCloudPolicyExample":BASE_POLICY,"earlyCloudPolicyMustBeIndependentlyProven":True},
        "sources":bundle}
if __name__=="__main__":
    try:
        need(len(sys.argv)==8 and sys.argv[1]=="--render-private-seed-sources")
        out=build(load_prep(Path(__file__).with_name("seed_prepare.py")),*sys.argv[2:])
        sys.stdout.buffer.write(canon(out))
    except (OSError,ValueError,TypeError,OverflowError):
        print("STAGE4_NOCLOUD_SEED_SOURCE_HOLD",flush=True)
        raise SystemExit(75) from None
