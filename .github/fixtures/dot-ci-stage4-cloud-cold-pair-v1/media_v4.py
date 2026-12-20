"""Private Stage4 synthetic fixture: fixed argv construction, never spawn any VM.

Noble signature and all detached hashes must be authenticated *before* this
module. Trusted runner/terminal adapter must bind the supplied observation to
its actual child and QMP peer. This module is not observer or launch authority.
"""
from dataclasses import dataclass
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct

NOBLE = "8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757"
MIB = 1024**2
LEAVES = ("base.qcow2", "overlay.qcow2", "engine.ext4", "seed1.iso", "seed2.iso")
BOUNDS = ((420*MIB,900*MIB),(104,2*1024*MIB),(512*MIB,512*MIB),(4096,4*MIB),(4096,4*MIB))
GATE = re.compile(r"[0-9a-f]{64}")
QMP = "qmp.sock"
BOOT_DIRS = ("boot1", "boot2")

class Hold(ValueError):
    pass

def need(ok):
    if not ok:
        raise Hold("PRIVATE_MEDIA_GRAPH_HOLD")

def sha_ok(value):
    return type(value) is str and GATE.fullmatch(value) and value != "0"*64

def identity(s):
    return (s.st_dev, s.st_ino, s.st_mode, s.st_uid, s.st_gid, s.st_nlink)

def fingerprint(s):
    return (*identity(s), s.st_size, s.st_ctime_ns, s.st_mtime_ns)

def qcow(fd, n):
    header = os.pread(fd, 104, 0)
    need(len(header) == 104 and header[:4] == b"QFI\xfb")
    ver,back,back_n,cluster,capacity,crypt = struct.unpack_from(">IQIIQI", header, 4)
    snapshots = struct.unpack_from(">I", header, 60)[0]
    need(ver in (2,3) and back == back_n == crypt == snapshots == 0
         and 9 <= cluster <= 21 and 0 < capacity <= 16*1024*MIB and capacity % 512 == 0)
    if ver == 3:
        # Incompatible feature bits can enable external data or change format.
        incompatible,_,autoclear,refcount_order,header_n = struct.unpack_from(">QQQII",header,72)
        need(incompatible == autoclear == 0 and refcount_order <= 6 and 104 <= header_n <= min(1<<cluster,n))
    return capacity

@dataclass(frozen=True)
class Plan:
    ordinal: int
    argv: tuple
    cwd: str
    fds: tuple
    qmp: str
    overlay_identity: tuple

@dataclass(frozen=True)
class TerminalObservation:
    # Construct only from the actual independent terminal adapter in the caller.
    observer_peer_pid: int
    child_returncode: int
    qmp_guest_shutdown: bool
    kernel_power_down: bool
    streams_closed: bool
    timed_out_or_host_cleanup: bool
    challenge: str

class MediaGraph:
    def __init__(self, path, *, engine_sha, seeds_sha, challenges):
        self._open(path, (NOBLE,None,engine_sha,*seeds_sha), challenges, BOUNDS)

    def _open(self,path,pins,challenges,bounds):
        need(type(challenges) is tuple and len(challenges)==2
             and all(sha_ok(x) for x in challenges) and challenges[0]!=challenges[1])
        need(len(pins)==5 and pins[1] is None
             and all(sha_ok(pins[i]) for i in (0,2,3,4)) and pins[3]!=pins[4])
        self.challenge=challenges
        p=Path(path)
        # Reject a path alias rather than silently canonicalizing it.
        need(p.is_absolute() and p.resolve(strict=True)==p)
        self.path=str(p)
        # UNIX pathname including absolute host-side observer path must fit.
        need(len(os.fsencode(self.path+"/"+BOOT_DIRS[1]+"/"+QMP))<108)
        self.d=None
        self.fds=[]
        self.pins=pins
        self.bounds=bounds
        self.closed=False
        self.phase=0
        self._first_child=None
        try:
            self.d=os.open(self.path,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW|os.O_CLOEXEC)
            ds=os.fstat(self.d)
            need(ds.st_uid==os.geteuid() and stat.S_IMODE(ds.st_mode)==0o700)
            self.dir_identity=identity(ds)
            self.run_identity=[]
            for name in BOOT_DIRS:
                rs=os.stat(name,dir_fd=self.d,follow_symlinks=False)
                need(stat.S_ISDIR(rs.st_mode) and rs.st_uid==os.geteuid() and rs.st_gid==os.getegid()
                     and stat.S_IMODE(rs.st_mode)==0o700)
                self.run_identity.append(identity(rs))
            need(self.run_identity[0]!=self.run_identity[1])
            self.files=[]
            for i,leaf in enumerate(LEAVES):
                mode=os.O_RDWR if i==1 else os.O_RDONLY
                fd=os.open(leaf,mode|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC,dir_fd=self.d)
                self.fds.append(fd)
                s=os.fstat(fd)
                need(stat.S_ISREG(s.st_mode) and s.st_uid==os.geteuid() and
                     stat.S_IMODE(s.st_mode)==(0o600 if i==1 else 0o400) and s.st_nlink==1 and
                     bounds[i][0]<=s.st_size<=bounds[i][1])
                self.files.append(s)
            need(len({(s.st_dev,s.st_ino) for s in self.files})==5)
            fcntl.flock(self.fds[1],fcntl.LOCK_EX|fcntl.LOCK_NB)
            self._verify()
        except BaseException:
            self.close()
            raise

    def close(self):
        for fd in reversed(self.fds):
            os.close(fd)
        self.fds.clear()
        if self.d is not None:
            os.close(self.d)
            self.d=None
        self.closed=True

    def _verify(self):
        need(not self.closed and len(self.fds)==5)
        need(identity(os.stat(self.path,follow_symlinks=False))==self.dir_identity==identity(os.fstat(self.d)))
        for i,(leaf,fd,pin) in enumerate(zip(LEAVES,self.fds,self.pins)):
            s=os.fstat(fd)
            visible=os.stat(leaf,dir_fd=self.d,follow_symlinks=False)
            need(identity(s)==identity(visible)==identity(self.files[i]))
            need(self.bounds[i][0]<=s.st_size<=self.bounds[i][1])
            if pin is not None:
                # The manifest seal is independently supplied. Re-hash those
                # same immutable inode generations, never hash the mutable leaf.
                need(fingerprint(s)==fingerprint(self.files[i]))
                digest=hashlib.sha256()
                for off in range(0,s.st_size,MIB):
                    n=min(MIB,s.st_size-off)
                    buf=os.pread(fd,n,off)
                    need(len(buf)==n)
                    digest.update(buf)
                need(digest.hexdigest()==pin and fingerprint(s)==fingerprint(os.fstat(fd))==
                     fingerprint(os.stat(leaf,dir_fd=self.d,follow_symlinks=False)))
        need(qcow(self.fds[0],os.fstat(self.fds[0]).st_size)==qcow(self.fds[1],os.fstat(self.fds[1]).st_size))

    def _plan(self,ordinal):
        self._verify()
        name=BOOT_DIRS[ordinal-1]
        run_path=Path(self.path)/name
        run=os.open(name,os.O_DIRECTORY|os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC,dir_fd=self.d)
        try:
            need(identity(os.fstat(run))==self.run_identity[ordinal-1]==identity(run_path.lstat()))
            # Run roots are dedicated and initially empty; stale socket, even a
            # symlink or unrelated marker, makes this a fresh-process HOLD.
            need(os.listdir(run)==[])
        finally:
            os.close(run)
        qmp=QMP
        a=["/usr/bin/qemu-system-x86_64","-machine","pc,accel=tcg","-cpu","max","-smp","2",
           "-m","2048","-nodefaults","-nic","none","-display","none","-monitor","none",
           "-no-reboot","-smbios","type=1,product=Stage4-WAL-Disposable-v1","-chardev","stdio,id=fixture_uart,signal=off","-serial","chardev:fixture_uart",
           "-qmp",f"unix:{qmp},server=on,wait=off","-boot","strict=on"]
        chosen=ordinal+2
        for setid,i in enumerate((0,1,2,chosen),1):
            a+=["-add-fd",f"fd={self.fds[i]},set={setid}"]
        def node(driver, name, ro, **kwargs):
            block={"driver":driver,"node-name":name,"read-only":ro,"auto-read-only":False,**kwargs}
            a.extend(("-blockdev",json.dumps(block,separators=(",",":"),sort_keys=True)))
        for i,name in enumerate(("base_file","overlay_file","engine_file","seed_file"),1):
            node("file",name,i!=2,filename=f"/dev/fdset/{i}",locking="on")
        node("qcow2","noble_base",True,file="base_file",backing=None)
        node("qcow2","persistent_guest",False,file="overlay_file",backing="noble_base")
        node("raw","engine_media",True,file="engine_file")
        node("raw","seed_media",True,file="seed_file")
        a+=["-device","virtio-blk-pci,bus=pci.0,addr=0x5,drive=persistent_guest,bootindex=1",
            "-device","virtio-blk-pci,bus=pci.0,addr=0x6,drive=engine_media",
            "-device","virtio-scsi-pci,bus=pci.0,addr=0x7,id=fixture_scsi",
            "-device","scsi-cd,bus=fixture_scsi.0,scsi-id=0,drive=seed_media"]
        return Plan(ordinal,tuple(a),str(run_path),tuple(self.fds[i] for i in (0,1,2,chosen)),
                    str(run_path/qmp),identity(self.files[1]))

    def first(self):
        need(self.phase==0)
        plan=self._plan(1)
        self.phase=1
        return plan

    def bind_first_child(self, child):
        need(self.phase==1 and self._first_child is None
             and type(child.pid) is int and child.pid>1 and child.poll() is None)
        self._first_child=child

    def second(self, observation):
        # Caller must own the child + authenticated observer. Nothing from a
        # detached JSON file or a boolean alone can enter this interface.
        child=self._first_child
        need(self.phase==1 and child is not None)
        self.phase=2  # one-shot even on HOLD; no late retries
        need(type(observation) is TerminalObservation and type(observation.child_returncode) is int
             and observation.observer_peer_pid==child.pid and observation.child_returncode==0
             and type(child.poll()) is int and child.poll()==0
             and observation.qmp_guest_shutdown is True and observation.kernel_power_down is True
             and observation.streams_closed is True and observation.timed_out_or_host_cleanup is False
             and observation.challenge==self.challenge[0])
        return self._plan(2)
