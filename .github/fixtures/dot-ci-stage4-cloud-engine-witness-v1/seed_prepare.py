"""Private NIC-less Noble guest only. Verify attached ext4 and exact unit before exec."""
import array, fcntl, hashlib, os, re, stat, subprocess, sys
from pathlib import Path
MEDIA=Path("/mnt/stage4-disposable-media")
DEVICE=Path("/dev/vdb")
LABEL="STAGE4WAL"
DMI="Stage4-WAL-Disposable-v1"
UNIT="stage4-disposable-engine-v1.service"
RUNNER="ff046eee4489d1bc4fa7d69de60d0708a036881e19efc81d6e8e69601283b352"
UNIT_PIN="c21c10551afe88ad4dd5d1ef99e847b8f188fcf19f1858778978cf51b29c94c6"
ENV={"PATH":"/usr/bin:/bin","LANG":"C","HOME":"/root"}
TRACE={"seed_entry","seed_identity","seed_media","seed_unit","seed_rejected"}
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

class Hold(ValueError): pass
def need(test):
    if not test:raise Hold()
def pin(v):return type(v) is str and bool(re.fullmatch(r"[a-f0-9]{64}",v)) and v!="0"*64
def cmd(*argv,timeout=12):
    r=subprocess.run(argv,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,
                     stderr=subprocess.DEVNULL,env=ENV,timeout=timeout)
    need(r.returncode==0)
def line(path,cap):
    with open(path,"rb") as f:b=f.read(cap+1)
    need(0<len(b)<=cap)
    return b
def metadata(s):
    return s.st_dev,s.st_ino,s.st_size,s.st_ctime_ns,s.st_mtime_ns,s.st_uid,s.st_gid,s.st_mode,s.st_nlink
def owned_dirs(path):
    for p in path.parents:
        s=p.lstat()
        need(stat.S_ISDIR(s.st_mode) and s.st_uid==s.st_gid==0 and not s.st_mode&0o022)
def held(path,mode,cap,sha):
    owned_dirs(path)
    with os.fdopen(os.open(path,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_RDONLY|os.O_CLOEXEC),"rb") as f:
        s=os.fstat(f.fileno())
        need(stat.S_ISREG(s.st_mode) and stat.S_IMODE(s.st_mode)==mode and
             s.st_uid==s.st_gid==0 and s.st_nlink==1 and 0<s.st_size<=cap)
        b=f.read(cap+1)
        need(len(b)==s.st_size and metadata(s)==metadata(os.fstat(f.fileno()))==metadata(path.lstat())
             and hashlib.sha256(b).hexdigest()==sha)
        return b

def rows(raw):
    r=[x.split() for x in raw.decode("ascii").splitlines()]
    return [x for x in r if len(x)>9 and x[4]==str(MEDIA)]

def physical_mount_info(m,devno):
    need(len(m)==1)
    r=m[0];j=r.index("-")
    need(r[2]==devno and r[3]=="/" and r[j+1:j+3]==["ext4",str(DEVICE)] and
         {"ro","nodev","nosuid","noexec"}<=set(r[5].split(",")) and
         "ro" in r[j+3].split(","))

def verify_boot(ordinal,challenge):
    need(os.geteuid()==os.getegid()==0)
    need(line("/proc/1/comm",32)==b"systemd\n")
    need(line("/sys/class/dmi/id/product_name",96)==(DMI+"\n").encode())
    release=line("/usr/lib/os-release",4096).splitlines()
    need(b"ID=ubuntu" in release and b"VERSION_CODENAME=noble" in release)
    need([n.partition(b":")[0].strip() for n in line("/proc/net/dev",4096).splitlines()[2:]]==[b"lo"])
    need(len(line("/proc/net/route",4096).splitlines())==1)
    need(line("/var/lib/cloud/data/instance-id",96)==
         (f"iid-stage4-fixture-{ordinal}-{challenge[:24]}\n").encode())

def mount_fixture(ordinal):
    need(not rows(line("/proc/self/mountinfo",131072)))
    owned_dirs(MEDIA)
    if ordinal=="1":MEDIA.mkdir(mode=0o700)
    s=MEDIA.lstat()
    need(stat.S_ISDIR(s.st_mode) and s.st_uid==s.st_gid==0 and stat.S_IMODE(s.st_mode)==0o700 and
         not any(MEDIA.iterdir()))
    fd=os.open(DEVICE,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_RDONLY|os.O_CLOEXEC)
    try:
        s=os.fstat(fd)
        q=DEVICE.lstat()
        need(stat.S_ISBLK(s.st_mode) and s.st_uid==0 and
             (s.st_dev,s.st_ino,s.st_rdev)==(q.st_dev,q.st_ino,q.st_rdev))
        devno=f"{os.major(s.st_rdev)}:{os.minor(s.st_rdev)}"
        need(line("/sys/class/block/vdb/dev",32)==(devno+"\n").encode())
        a=array.array("i",[0]);fcntl.ioctl(fd,0x125e,a,True);need(a[0]==1)
        # Unique matching block path from direct cacheless label detection;
        # capture bound assumes only exact isolated hardware, rechecked below.
        q=subprocess.run(("/usr/sbin/blkid","-c","/dev/null","-t","LABEL="+LABEL,"-o","device"),
            stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,env=ENV,timeout=8)
        need(q.returncode==0 and q.stdout==(str(DEVICE)+"\n").encode())
        cmd("/usr/bin/mount","-t","ext4","-o","ro,noload,nodev,nosuid,noexec",str(DEVICE),str(MEDIA))
        physical_mount_info(rows(line("/proc/self/mountinfo",131072)),devno)
        z=DEVICE.lstat()
        need((s.st_dev,s.st_ino,s.st_rdev)==(z.st_dev,z.st_ino,z.st_rdev))
        ms=MEDIA.lstat()
        need(ms.st_uid==ms.st_gid==0 and stat.S_IMODE(ms.st_mode)==0o700 and ms.st_dev==s.st_rdev)
    finally:os.close(fd)

def unit(ordinal):
    body=held(MEDIA/UNIT,0o400,8192,UNIT_PIN)
    p=Path("/etc/systemd/system")/UNIT
    owned_dirs(p)
    if ordinal=="1":
        fd=os.open(p,os.O_WRONLY|os.O_NOFOLLOW|os.O_EXCL|os.O_CREAT|os.O_CLOEXEC,0o600)
        with os.fdopen(fd,"wb") as w:
            w.write(body);w.flush();os.fchmod(w.fileno(),0o644);os.fsync(w.fileno())
        fd=os.open(p.parent,os.O_DIRECTORY|os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC)
        try:os.fsync(fd)
        finally:os.close(fd)
    need(held(p,0o644,8192,UNIT_PIN)==body)
    if ordinal=="1":cmd("/usr/bin/systemctl","--system","--no-ask-password","daemon-reload")

def main(argv):
    need(len(argv)==5 and argv[0] in ("1","2") and all(map(pin,argv[1:])))
    ord,manifest,challenge,disk,auth=argv
    os.umask(0o077)
    trace(challenge,'seed_entry')
    verify_boot(ord,challenge)
    trace(challenge,'seed_identity')
    mount_fixture(ord)
    trace(challenge,'seed_media')
    unit(ord)
    trace(challenge,'seed_unit')
    held(MEDIA/"manifest.json",0o400,16384,manifest)
    runner=MEDIA/"serial_runner.py"
    held(runner,0o400,8192,RUNNER)
    # Bootstrap independently verifies this file, disk epoch, effective unit
    # shape and Docker; only the runner/role can commit readiness, not this seed.
    os.execve("/usr/bin/python3",["/usr/bin/python3","-I","-B",str(runner),*argv],ENV)
if __name__=="__main__":
    try:main(sys.argv[1:])
    except (OSError,ValueError,TypeError,IndexError,subprocess.SubprocessError):
        if len(sys.argv)==6:trace(sys.argv[3],"seed_rejected")
        print("STAGE4_SEED_PREPARE_HOLD",flush=True)
        raise SystemExit(75) from None
