"""PRIVATE DISPOSABLE Noble derivation. No CLI, mounts, VM, or production input."""
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import time
from types import SimpleNamespace

AUDIT_COUNTS = "STATIC_CENSUS_ONLY"
COMPONENTS = {
    "region": "57093ae28542793bce54627c471e6781217f5f58be2c5190e393dce0373f23d5",
}
MIB = 1 << 20
FIXED_LATE = "/etc/cloud/cloud.cfg.d/99-stage4-nocloud.cfg"
RE_SAFE = re.compile(r"/[A-Za-z0-9_./-]+")
OPEN = os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
ROOT = (1074790400, 2683289088, 3758096384)

def need(x):
    if not x:
        raise ValueError("STAGE4_DERIVED_BASE_HOLD")

def sha(raw):
    return hashlib.sha256(raw).hexdigest()

def canon(val):
    return (json.dumps(val, sort_keys=True, separators=(",", ":"), allow_nan=False)+"\n").encode()

def name(path):
    need(type(path) is not str and path.is_absolute() and RE_SAFE.fullmatch(str(path)))
    return str(path)

def protected(path):
    p = path.lstat()
    need(path.resolve(strict=True) == path and stat.S_ISDIR(p.st_mode)
         and p.st_uid == os.geteuid() and stat.S_IMODE(p.st_mode) == 0o700)
    return (p.st_dev,p.st_ino,p.st_mode,p.st_uid,p.st_gid)

def set_file(path,b):
    need(0 < len(b) <= 65536)
    fd = os.open(path, os.O_CREAT|os.O_EXCL|os.O_WRONLY|OPEN, 0o400)
    with os.fdopen(fd,"wb") as w:
        w.write(b)
        w.flush()
        os.fsync(w.fileno())

def owned_raw(a, path, f, n):
    s = os.fstat(f)
    need(stat.S_ISREG(s.st_mode) and s.st_size == n and s.st_uid == os.geteuid()
         and s.st_nlink == 1 and stat.S_IMODE(s.st_mode) == 0o600
         and a.ident(path.lstat()) == a.ident(s))
    return s

def exact_leaf(fs,path,body):
    p,_,n = path.rpartition("/")
    need(re.fullmatch(r"[a-zA-Z0-9_.-]{1,128}",n))
    need(fs.ls(p)[n] == (0o100644,0,0,len(body)))
    need(fs.get(path) == body)
    raw = fs.dbg("stat "+path)
    need(len(re.findall(rb"(?m)^Links:[ \t]*1[ \t]+Blockcount:[ \t]*[0-9]+[ \t]*$",raw)) == 1)
    need(fs.dbg("ea_list "+path) == b"")

def config_docs(fs):
    cfg = fs.ls("/etc/cloud")
    need("cloud-init.disabled" not in cfg and "ds-identify.cfg" not in cfg)
    drop = fs.ls("/etc/cloud/cloud.cfg.d")
    keys = sorted(k for k in drop if k.endswith(".cfg"))
    need(len(keys) <= 32)
    return tuple((n,fs.get(n)) for n in ("/etc/cloud/cloud.cfg",
                  *("/etc/cloud/cloud.cfg.d/"+k for k in keys)))

def fs_check(a, path, deadline):
    _,_,err = a.run("e2fsck", ["-f","-n",name(path)], deadline, seconds=35)
    need(re.fullmatch(rb"e2fsck [0-9][^\r\n]*\n", err))

def proposal_parts(before, after):
    need(type(before) is type(after) is tuple and len(before) == 3 and len(after) == 4)
    need(tuple(x[0] for x in before) == tuple(x[0] for x in after[:3]))
    late,late_raw = after[-1]
    need(late == FIXED_LATE and late not in dict(before))
    changes = [(p,b,b2) for (p,b),(_,b2) in zip(before,after[:3],strict=True) if b != b2]
    need(len(changes) == 1)
    who,old,new = changes[0]
    need(re.fullmatch(r"/etc/cloud/(?:cloud\.cfg|cloud\.cfg\.d/[A-Za-z0-9_.-]{1,123}\.cfg)",who))
    need(0<len(old)<=65536 and 0<len(new)<=65536 and 0<len(late_raw)<=256)
    return who,old,new,late,late_raw

def edit(a, ctx, proposal):
    ctx.mark("derive_config")
    who,old,new,late,late_body = proposal_parts(ctx.docs,proposal)
    fs = a.FS(ctx.root_path,ctx.temp,ctx.deadline)
    p1,p2 = "/etc/cloud","/etc/cloud/cloud.cfg.d"
    rosters = {p:dict(fs.ls(p)) for p in (p1,p2)}
    need(config_docs(fs)==ctx.docs and late.rsplit("/",1)[1] not in rosters[p2])
    exact_leaf(fs,who,old)
    b1,b2,cmdfile = (ctx.temp/n for n in ("datasource-edit","late-policy","edit-fs.ops"))
    set_file(b1,new)
    set_file(b2,late_body)
    commands = [f"rm {who}", f"write {name(b1)} {who}", f"write {name(b2)} {late}"]
    for p in (who,late):
        commands += [f"set_inode_field {p} mode 0100644",
                     f"set_inode_field {p} uid 0",f"set_inode_field {p} gid 0"]
    set_file(cmdfile,("\n".join(commands)+"\n").encode("ascii"))
    # Exit 0 alone is never permission: debugfs can report command errors
    # without failure exit. Refuse any stderr beyond the vendor banner, then
    # require all metadata and exact bytes from a fresh read-only parser.
    _,_,err=a.run("debugfs",["-w","-f",name(cmdfile),name(ctx.root_path)],
                   ctx.deadline,seconds=25)
    need(re.fullmatch(rb"debugfs [0-9][^\r\n]*\n",err))
    os.fsync(ctx.root_fd)
    owned_raw(a,ctx.root_path,ctx.root_fd,ctx.root_length)
    fs_check(a,ctx.root_path,ctx.deadline)
    after = a.FS(ctx.root_path,ctx.temp,ctx.deadline)
    for p,b in ((who,new),(late,late_body)):
        exact_leaf(after,p,b)
        d,k=p.rsplit("/",1);rosters[d][k]=(0o100644,0,0,len(b))
    need(config_docs(after)==proposal)
    need(all(after.ls(k)==v for k,v in rosters.items()))
    need(a.cloud_cache_census(after,lambda _:None)=="ABSENT_CENSUSED_DIRECTORY")
    need(all(after.get(p)==b for p,b in ctx.root_witnesses))
    expected = a.summarize(proposal,"ABSENT_CENSUSED_DIRECTORY")
    need(expected == dict(datasource="SINGLE_NOCLOUD_DECLARED",cache_policy="CHECK_DECLARED",
             cache="ABSENT_CENSUSED_DIRECTORY",datasource_overrides=False,
             final_module_declarations=1,ordered_cfg_sha256=[sha(b) for _,b in proposal]))
    ctx.after_cfg = tuple((p,sha(b)) for p,b in proposal)

@dataclass(frozen=True)
class Base:
    path: Path
    fingerprint: tuple
    sha256: str
    receipt_sha: str
    bytes: int

def seal(a, ctx, raw, proof):
    ctx.mark("derive_readback")
    s = owned_raw(a,ctx.raw_path,raw,ctx.virtual_bytes)
    dst = ctx.target
    need(os.path.lexists(dst) is False and protected(dst.parent)==ctx.parent)
    vfs=os.statvfs(dst.parent)
    need(vfs.f_bavail*vfs.f_frsize>=ctx.virtual_bytes+MIB*1024)
    src = f"/proc/self/fd/{raw}"
    flags = "compat=1.1,compression_type=zlib,cluster_size=65536,lazy_refcounts=off"
    a.zero("qemu",["convert","-f","raw","-O","qcow2","-c","-S","4096","-o",flags,src,name(dst)],
           ctx.deadline,seconds=95,fds=(raw,))
    fd = os.open(dst,os.O_RDONLY|OPEN)
    with os.fdopen(fd,"rb") as f:
        d0 = os.fstat(fd)
        need(stat.S_ISREG(d0.st_mode) and d0.st_uid==os.geteuid() and d0.st_nlink==1
             and 420*MIB<=d0.st_size<=900*MIB and a.ident(d0)==a.ident(dst.lstat()))
        os.fchmod(fd,0o400)
        os.fsync(fd)
        d = os.fstat(fd)
        need(a.ident(d)==a.ident(dst.lstat()))
        ctx.mark("derive_image_check")
        candidate = f"/proc/self/fd/{fd}"
        need(a.info(a.zero("qemu",["info","-f","qcow2","--output=json",candidate],
                          ctx.deadline,fds=(fd,)))==ctx.virtual_bytes)
        check=a.obj(a.zero("qemu",["check","-f","qcow2","--output=json",candidate],
                           ctx.deadline,seconds=45,fds=(fd,)))
        need(all(type(check.get(k,0)) is int and check.get(k,0)==0
                 for k in ("check-errors","corruptions","leaks")))
        a.zero("qemu",["compare","-q","-f","raw","-F","qcow2",src,candidate],
               ctx.deadline,seconds=50,fds=(raw,fd))
        digest=a.sha(f,ctx.deadline)
        ctx.verify_origin(ctx.deadline)
        need(a.ident(d)==a.ident(os.fstat(fd))==a.ident(dst.lstat())
             and a.ident(s)==a.ident(os.fstat(raw)) and protected(dst.parent)==ctx.parent)
        # Provenance only; this digest is not a guest result or approval.
        sealed=sha(canon(dict(stock=ctx.receipt, derived=digest, rootRegions=proof,
                             configAfter=ctx.after_cfg, kind="separately-derived-disposable-qcow2/v1")))
        rootfd=os.open(dst.parent,os.O_DIRECTORY|os.O_RDONLY|OPEN)
        try:
            os.fsync(rootfd)
        finally:
            os.close(rootfd)
        return Base(dst,a.ident(d),digest,sealed,d.st_size)

def bind(a, region, bridge, policy_bytes, target, mark=lambda _:None):
    """Fixed caller supplies exactly pinned tools and in-process policy module.
    This callback is called only from the same held authenticated audit."""
    def from_held(*, temp, raw_path, root_path, docs, receipt, verify_origin, root_witnesses):
        need(target.name=="base.qcow2" and target.parent!=temp and type(docs) is tuple)
        parent=protected(target.parent)
        need(temp==raw_path.parent==root_path.parent and raw_path.name=="logical.raw"
             and root_path.name in ("part0.raw","part1.raw") and callable(mark))
        protected(temp)
        mark("derive_policy")
        need(receipt["status"]==AUDIT_COUNTS and
             (receipt["root_offset"],receipt["root_length"],receipt["virtual_bytes"])==ROOT)
        deadline=time.monotonic()+210
        verify_origin(deadline)
        with os.fdopen(os.open(raw_path,os.O_RDWR|OPEN),"r+b") as raw, \
             os.fdopen(os.open(root_path,os.O_RDWR|OPEN),"r+b") as root:
            owned_raw(a,raw_path,raw.fileno(),ROOT[2])
            owned_raw(a,root_path,root.fileno(),ROOT[1])
            ctx=SimpleNamespace(temp=temp,raw_path=raw_path,root_path=root_path,
               raw_fd=raw.fileno(),root_fd=root.fileno(),deadline=deadline,
               root_offset=ROOT[0],root_length=ROOT[1],virtual_bytes=ROOT[2],
               docs=docs,receipt=receipt,target=target,parent=parent,
               root_witnesses=root_witnesses,verify_origin=verify_origin,after_cfg=None,mark=mark)
            ctx.edit_and_verify=lambda proposal: edit(a,ctx,proposal)
            ctx.seal_verify=lambda r,p: seal(a,ctx,r,p)
            out=region.derive(ctx,lambda leaves,r:bridge.propose(r,leaves,policy_bytes))
            need(type(out) is Base)
            owned_raw(a,raw_path,raw.fileno(),ROOT[2])
            owned_raw(a,root_path,root.fileno(),ROOT[1])
            mark("derive_ready")
            return out
    return from_held
