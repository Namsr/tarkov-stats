"""Trusted disposable seed only. No shell, no live use, no power action."""
import base64, hashlib, json, os, re, stat, subprocess, sys
from pathlib import Path
MEDIA=Path("/mnt/stage4-disposable-media")
ROOT=Path("/opt/stage4-disposable-cold-v2")
DUR=Path("/var/lib/stage4-disposable-cold-v2/role-proof")
TRACE={"runner_entry","engine_before","engine_after","roles_before","roles_after",
       "runner_rejected","engine_rejected","roles_rejected"}
def trace(challenge,phase):
    # Diagnostic only. Neither receipt acceptance nor power control reads it.
    if phase not in TRACE or not re.fullmatch(r"[a-f0-9]{64}",challenge):
        return
    try:
        if os.geteuid()!=0 or Path("/sys/class/dmi/id/product_name").read_bytes() != b"Stage4-WAL-Disposable-v1\n":
            return
        fd=os.open("/dev/ttyS0",os.O_NOFOLLOW|os.O_WRONLY|os.O_NOCTTY|os.O_NONBLOCK|os.O_CLOEXEC)
        try:
            s=os.fstat(fd)
            if stat.S_ISCHR(s.st_mode) and (os.major(s.st_rdev),os.minor(s.st_rdev),s.st_uid)==(4,64,0):
                os.write(fd,("STAGE4_GUEST_PROGRESS:"+challenge+":"+phase+"\n").encode("ascii"))
        finally:
            os.close(fd)
    except OSError:
        pass

def need(x):
 if not x:raise ValueError("fixture producer refused")
def read(p,pin,maximum):
 for a in p.parents:
  s=a.lstat();need(stat.S_ISDIR(s.st_mode) and s.st_uid==s.st_gid==0 and not s.st_mode&0o022)
 with os.fdopen(os.open(p,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_RDONLY|os.O_CLOEXEC),"rb") as f:
  s=os.fstat(f.fileno());need(stat.S_ISREG(s.st_mode) and s.st_uid==s.st_gid==0 and s.st_nlink==1 and stat.S_IMODE(s.st_mode)==0o400 and 0<s.st_size<=maximum)
  b=f.read(maximum+1)
  z=p.lstat()
  need((s.st_dev,s.st_ino,s.st_ctime_ns,s.st_size)==(z.st_dev,z.st_ino,z.st_ctime_ns,len(b)) and os.fstat(f.fileno()).st_ctime_ns==s.st_ctime_ns)
 if pin is not None:need(hashlib.sha256(b).hexdigest()==pin)
 return b
def records(raw,ordinal,manifest,challenge,disk,boot):
 q=json.loads(raw);need(type(q)is dict)
 need((json.dumps(q,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()==raw)
 need(q["version"]=="stage4-disposable-docker-wal/v1" and q["scope"]=="synthetic-docker-wal-only" and
      type(q["ordinal"])is int and q["ordinal"]==ordinal and q["manifest"]==manifest and q["disk"]==disk and q["launchChallenge"]==challenge and q["boot"]==boot)
 c=challenge.encode("ascii")
 return b"STAGE4_ROLE_RECEIPT:"+c+b":"+base64.b64encode(raw)+b"\nSTAGE4_APP_READY:"+c+b"\n"
def main(argv):
 need(os.geteuid()==os.getegid()==0 and len(argv)==5 and argv[0] in ("1","2"))
 order,manifest,challenge,disk,auth=argv
 need(all(re.fullmatch(r"[a-f0-9]{64}",x) and x!="0"*64 for x in argv[1:]))
 os.umask(0o077)
 trace(challenge,"runner_entry")
 env={"PATH":"/usr/bin:/bin","LANG":"C","HOME":"/root"}
 def run(path,args,timeout):
  p=subprocess.run(["/usr/bin/python3","-I","-B",str(path),*args],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,env=env,timeout=timeout)
  need(p.returncode==0)
 bootstrap=MEDIA/"bootstrap_v4.py"
 read(bootstrap,"306bdc85c77b647b45cd7eff028cb9f7d03f89337392c91975b4fceac8587159",32768)
 trace(challenge,"engine_before")
 try:run(bootstrap,["--one-fixture-boot",order,manifest,challenge,disk],95)
 except (OSError,ValueError,subprocess.SubprocessError):
  trace(challenge,"engine_rejected");raise
 trace(challenge,"engine_after")
 role=ROOT/"role_v1.py"
 read(role,"5f1d74f7afdc00c1ac9e5d61d33a65afe3be57c3bef34bde5f4985c9c7a4b7ba",16384)
 trace(challenge,"roles_before")
 try:run(role,["--produce",*argv],105)
 except (OSError,ValueError,subprocess.SubprocessError):
  trace(challenge,"roles_rejected");raise
 trace(challenge,"roles_after")
 raw=read(DUR/("boot"+order+".json"),None,2048)
 boot=Path("/proc/sys/kernel/random/boot_id").read_text().strip()
 payload=records(raw,int(order),manifest,challenge,disk,boot)
 fd=os.open("/dev/ttyS0",os.O_NOFOLLOW|os.O_WRONLY|os.O_NOCTTY|os.O_CLOEXEC|os.O_NONBLOCK)
 try:
  s=os.fstat(fd);need(stat.S_ISCHR(s.st_mode) and os.major(s.st_rdev)==4 and os.minor(s.st_rdev)==64 and s.st_uid==0)
  view=memoryview(payload)
  while view:
   n=os.write(fd,view);need(n>0);view=view[n:]
 finally:os.close(fd)
if __name__=="__main__":
 try:main(sys.argv[1:])
 except (ValueError,OSError,TypeError,KeyError,subprocess.SubprocessError):
  if len(sys.argv)==6:trace(sys.argv[3],"runner_rejected")
  print("STAGE4_SERIAL_RUNNER_HOLD")
  raise SystemExit(75) from None
