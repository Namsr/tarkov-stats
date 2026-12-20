"""Private Stage4 disposable-VM input seal. No network, execute, sudo or CI."""
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import struct
import sys
import tarfile

VENDOR="6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9"
PACKAGING_COMMIT="90774488b04653cefb94796cfed39eba4b65386a"
FROZEN_DATE_NOBLE="20261215"
NOBLE="8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757"
MEMBERS=frozenset(("docker","dockerd","containerd","containerd-shim-runc-v2","runc",
                  "ctr","docker-init","docker-proxy"))
MIB=1024**2
CAPS=(95_000_000,192*MIB,448*MIB)
class Hold(ValueError):
    pass
def need(test):
    if not test:raise Hold()
def canonical(x):
    return (json.dumps(x,ensure_ascii=True,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def identity(s):
    return (s.st_dev,s.st_ino,s.st_uid,s.st_gid,s.st_mode,s.st_nlink,s.st_size,s.st_ctime_ns,s.st_mtime_ns)
def person_read(path):
    d=os.open(path,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC|os.O_RDONLY)
    f=os.fdopen(d,"rb")
    try:
        s=os.fstat(f.fileno())
        need(stat.S_ISREG(s.st_mode) and s.st_nlink==1 and s.st_uid==os.geteuid()
             and stat.S_IMODE(s.st_mode) in (0o400,0o600) and s.st_size>0)
        return f,s
    except BaseException:
        f.close()
        raise
def unchanged(path,f,s):
    need(identity(os.fstat(f.fileno()))==identity(s)==identity(os.stat(path,follow_symlinks=False)))
def check_blob(path,f,s,expected,lo,hi):
    need(lo<=s.st_size<=hi and re.fullmatch(r"[a-f0-9]{64}",expected))
    h=hashlib.sha256();n=0
    while True:
        b=f.read(MIB)
        if not b:break
        n+=len(b);need(n<=hi);h.update(b)
    need(h.hexdigest()==expected and n==s.st_size)
    unchanged(path,f,s)
    f.seek(0)
    return {"size":n,"sha256":expected}
def elf_prefix(reader):
    hdr=reader.read(64)
    need(len(hdr)==64 and hdr[:7]==b"\x7fELF\x02\x01\x01")
    et,mach=struct.unpack_from("<HH",hdr,16)
    need(et in (2,3) and mach==62)
    off,=struct.unpack_from("<Q",hdr,32)
    ent,num=struct.unpack_from("<HH",hdr,54)
    need(64<=off<=8192 and ent==56 and 1<=num<=32)
    rest=reader.read(off+num*ent-64)
    need(len(rest)==off+num*ent-64)
    data=hdr+rest
    need(all(struct.unpack_from("<I",data,off+i*ent)[0]!=3 for i in range(num)))
    return data
def find_members(path,expected,archive_low,member_low,outdir=None):
    f,s=person_read(path)
    with f:
        blob=check_blob(path,f,s,expected,archive_low,CAPS[0])
        files={};seen=set();total=0
        with tarfile.open(fileobj=f,mode="r|gz") as t:
            for m in t:
                need(m.name not in seen and len(seen)<len(MEMBERS)+1)
                seen.add(m.name)
                if m.isdir():
                    need(m.name=="docker" and m.size==0)
                    continue
                n=m.name.removeprefix("docker/")
                need(m.name==f"docker/{n}" and n in MEMBERS and m.isfile() and not m.issparse()
                     and not m.linkname and m.mode&0o100 and not m.mode&0o6000
                     and member_low<=m.size<=CAPS[1])
                total+=m.size
                need(total<=CAPS[2])
                ch=t.extractfile(m);need(ch is not None)
                fd=None
                with ch:
                    if outdir is not None:
                        # Only fixed leaves, no archiver path resolution, no execute.
                        fd=os.open(n,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC|os.O_NOFOLLOW,0o500,dir_fd=outdir)
                    try:
                        b=elf_prefix(ch)
                        h=hashlib.sha256();count=0
                        while b:
                            count+=len(b);need(count<=m.size);h.update(b)
                            if fd is not None:
                                view=memoryview(b)
                                while view:
                                    size=os.write(fd,view);need(size>0);view=view[size:]
                            b=ch.read(MIB)
                        need(count==m.size)
                        if fd is not None:os.fsync(fd)
                    finally:
                        if fd is not None:os.close(fd)
                files[n]={"size":count,"sha256":h.hexdigest()}
        need(set(files)==MEMBERS and seen=={"docker"}|{"docker/"+k for k in MEMBERS})
        unchanged(path,f,s)
    return {"source":blob,"files":files}
def staged_elf(fd,total):
    head=os.pread(fd,64,0)
    need(len(head)==64 and head[:7]==b"\x7fELF\x02\x01\x01")
    et,mach,version=struct.unpack_from("<HHI",head,16)
    need(et in (2,3) and mach==62 and version==1)
    entry,off=struct.unpack_from("<QQ",head,24)
    eh,entsz,n=struct.unpack_from("<HHH",head,52)
    need(entry>0 and eh==64 and 64<=off<=8192 and entsz==56 and 1<=n<=32)
    table=os.pread(fd,entsz*n,off);need(len(table)==entsz*n)
    executable=False;seen_dynamic=False
    for typ,flags,pos,addr,_phys,sz,mem,align in struct.iter_unpack("<IIQQQQQQ",table):
        need(typ!=3 and pos+sz<=total)
        if typ==1: # PT_LOAD: entry actually in an executable file-backed segment.
            need(sz<=mem and addr+mem<=1<<64 and (align in (0,1) or align&(align-1)==0))
            executable=bool(executable or (flags&1 and addr<=entry<addr+sz))
        if typ==2: # Static PIE may have a dynamic segment but no shared dependency.
            need(not seen_dynamic and 16<=sz<=128*1024 and sz%16==0)
            seen_dynamic=True
            dyn=os.pread(fd,sz,pos)
            need(len(dyn)==sz)
            for tag,_value in struct.iter_unpack("<qQ",dyn):
                if tag==0:break
                need(tag!=1) # DT_NEEDED
            else:raise Hold()
    need(executable)
def output_verify(d,name,expected,mode,elf=False):
    f=os.open(name,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC|os.O_NONBLOCK,dir_fd=d)
    with os.fdopen(f,"rb") as h:
        a=os.fstat(h.fileno())
        need(stat.S_ISREG(a.st_mode) and a.st_uid==os.geteuid() and a.st_nlink==1
             and stat.S_IMODE(a.st_mode)==mode and a.st_size==expected["size"])
        dig=hashlib.sha256();total=0
        while True:
            x=h.read(MIB)
            if not x:break
            total+=len(x);need(total<=a.st_size);dig.update(x)
        if elf:staged_elf(h.fileno(),total)
        need(total==a.st_size and dig.hexdigest()==expected["sha256"]
             and identity(a)==identity(os.fstat(h.fileno()))
             ==identity(os.stat(name,dir_fd=d,follow_symlinks=False)))
def pack(docker_tgz, noble_base, out_parent):
    f,s=person_read(noble_base)
    with f:
        base=check_blob(noble_base,f,s,NOBLE,420*MIB,900*MIB)
    # First pass does not create outputs, and binds exact curl-derived bytes.
    approved=find_members(docker_tgz,VENDOR,60_000_000,65536)
    parent=os.open(out_parent,os.O_NOFOLLOW|os.O_DIRECTORY|os.O_RDONLY|os.O_CLOEXEC)
    try:
        s=os.fstat(parent)
        need(s.st_uid==os.geteuid() and stat.S_IMODE(s.st_mode)==0o700)
        name="stage4-engine-media-v1"
        os.mkdir(name,0o700,dir_fd=parent)
        d=os.open(name,os.O_NOFOLLOW|os.O_DIRECTORY|os.O_RDONLY|os.O_CLOEXEC,dir_fd=parent)
        try:
            actual=find_members(docker_tgz,VENDOR,60_000_000,65536,outdir=d)
            need(actual==approved and set(os.listdir(d))==MEMBERS)
            for k,v in actual["files"].items():output_verify(d,k,v,0o500,True)
            data=canonical({"kind":"stage4-disposable-static-engine-provenance-v1",
                            "dockerOfficialPackagingCommit":PACKAGING_COMMIT,
                            "nobleDate":FROZEN_DATE_NOBLE,"noble":base,"engine":actual})
            fd=os.open("manifest.json",os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC|os.O_NOFOLLOW,0o400,dir_fd=d)
            with os.fdopen(fd,"wb") as w:
                w.write(data);w.flush();os.fsync(w.fileno())
            digest=hashlib.sha256(data).hexdigest()
            output_verify(d,"manifest.json",{"size":len(data),"sha256":digest},0o400)
            os.fsync(d);os.fsync(parent)
            return digest
        finally:os.close(d)
    finally:os.close(parent)

if __name__=="__main__":
    try:
        need(len(sys.argv)==5 and sys.argv[1]=="--one-disposable-fixture-seal")
        sha=pack(*(Path(s) for s in sys.argv[2:]))
    except (ValueError,OSError,tarfile.TarError,OverflowError,struct.error,RecursionError):
        print("STAGE4_DOCKER_MEDIA_HOLD_NO_TEST_BOOT")
        raise SystemExit(75) from None
    print("STAGE4_DOCKER_FIXTURE_BYTES_SEALED_OFFLINE_NO_EXECUTION",sha)
