"""Private, read-only origin inspection. A successful census is NOT boot authority."""
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import stat
import subprocess
import sys
import tempfile
import time
import uuid

ORIGIN = "8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757"
GIB = 1 << 30
MAX_VIRTUAL = 6 * GIB
MAX_FILE = 65536
TOOLS = dict(qemu="/usr/bin/qemu-img", sfdisk="/usr/sbin/sfdisk",
             blkid="/usr/sbin/blkid", debugfs="/usr/sbin/debugfs",
             e2fsck="/usr/sbin/e2fsck")
ENV = {"PATH":"/usr/bin:/usr/sbin:/bin", "LC_ALL":"C", "LANG":"C"}
class Hold(ValueError):
    pass
def need(ok):
    if not ok:
        raise Hold()
def unique(rows):
    out = {}
    for k,v in rows:
        need(k not in out)
        out[k]=v
    return out
def obj(raw):
    return json.loads(raw, object_pairs_hook=unique)
def ident(s):
    return (s.st_dev,s.st_ino,s.st_size,s.st_ctime_ns,s.st_mtime_ns,s.st_mode,s.st_nlink)
def run(tool, args, deadline, *, cap=65536, seconds=12, fds=(), allowed=(0,)):
    end=min(deadline,time.monotonic()+seconds)
    need(time.monotonic()<end)
    with subprocess.Popen([TOOLS[tool],*args], stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=ENV, pass_fds=fds) as p:
        try:
            buf=[bytearray(),bytearray()]
            with selectors.DefaultSelector() as sel:
                for i,stream in enumerate((p.stdout,p.stderr)):
                    sel.register(stream,selectors.EVENT_READ,i)
                while sel.get_map():
                    left=end-time.monotonic()
                    need(left>0)
                    ready=sel.select(left)
                    need(ready)
                    for key,_ in ready:
                        b=os.read(key.fd,4096)
                        if not b:
                            sel.unregister(key.fileobj)
                        else:
                            buf[key.data]+=b
                            need(sum(map(len,buf))<=cap)
            left=end-time.monotonic()
            need(left>0)
            rc=p.wait(timeout=left)
            need(rc in allowed)
            return rc,bytes(buf[0]),bytes(buf[1])
        finally:
            if p.poll() is None:
                p.kill()
                p.wait(timeout=2)
def zero(tool,args,deadline,**kw):
    _,out,err=run(tool,args,deadline,**kw)
    need(not err)
    return out
def sha(f,deadline):
    f.seek(0)
    h=hashlib.sha256()
    for b in iter(lambda:f.read(1<<20),b""):
        need(time.monotonic()<deadline)
        h.update(b)
    return h.hexdigest()
def info(raw):
    v=obj(raw)
    size=v.get("virtual-size")
    need(v.get("format")=="qcow2" and type(size)is int
         and (1<<20)<=size<=MAX_VIRTUAL and size%512==0)
    need(not any(k in v for k in ("backing-filename","full-backing-filename",
         "backing-filename-format","snapshots","data-file")))
    dd=v["format-specific"]
    need(dd["type"]=="qcow2" and dd["data"].get("corrupt") is False
         and not any(k in dd["data"] for k in ("data-file","data-file-raw")))
    return size
def gpt(raw, size, path):
    t=obj(raw)["partitiontable"]
    need(t["label"]=="gpt" and t["unit"]=="sectors" and t["sectorsize"]==512)
    fst,lst=t["firstlba"],t["lastlba"]
    need(type(fst)is type(lst)is int and 34<=fst<=lst<size//512-1)
    ps=t["partitions"]
    need(type(ps)is list and 1<=len(ps)<=16)
    result=[]
    for p in ps:
        a,n=p["start"],p["size"]
        m=re.fullmatch(re.escape(path)+r"p?([1-9][0-9]*)",p["node"])
        u=str(uuid.UUID(p["uuid"]))
        need(m and type(a)is type(n)is int and n>0 and fst<=a<=a+n-1<=lst)
        result.append((a,a+n,u,int(m[1])))
    result.sort()
    need(len({p[2] for p in result})==len({p[3] for p in result})==len(result))
    need(all(a[1]<=b[0] for a,b in zip(result,result[1:])))
    return result
def export(raw):
    return unique([l.split("=",1) for l in raw.decode("ascii").splitlines() if l])
def copy_part(raw,dest,a,n,deadline):
    with open(raw,"rb") as i,open(dest,"xb") as o:
        i.seek(a)
        while n:
            need(time.monotonic()<deadline)
            b=i.read(min(n,1<<20)); need(bool(b))
            if b.count(0)==len(b):o.seek(len(b),1)
            else:o.write(b)
            n-=len(b)
        o.truncate(o.tell())
def directory(data,*,filesystem_root=False):
    out={}
    for l in data.decode("ascii").splitlines():
        if not l:continue
        row=l.split("/")
        need(len(row)==8 and row[0]==row[-1]=="" and row[1].isdigit())
        ino,mode,uid,gid,name,size=row[1:7]
        exact_lost_found=(filesystem_root and name=="lost+found" and
                          mode=="040700" and uid==gid=="0" and size=="")
        need((re.fullmatch(r"[a-zA-Z0-9_.-]{1,128}",name) or exact_lost_found) and name not in out)
        need(re.fullmatch(r"[0-7]{6}",mode) and uid.isdigit() and gid.isdigit())
        need(size=="" or size.isdigit())
        out[name]=(int(mode,8),int(uid),int(gid),int(size or 0))
    need("." in out and ".." in out and len(out)<=256)
    need(stat.S_ISDIR(out["."][0]) and stat.S_ISDIR(out[".."][0]))
    return out
class FS:
    def __init__(self,img,root,deadline):
        self.img,self.root,self.deadline=img,root,deadline
        self.cache={}
    def dbg(self,arg):
        _,out,err=run("debugfs",["-R",arg,str(self.img)],self.deadline)
        need(re.fullmatch(rb"debugfs [0-9][^\r\n]*\n",err))
        return out
    def ls(self,path):
        if path not in self.cache:
            if path!="/":
                p,_,n=path.rpartition("/")
                m,u,g,_=self.ls(p or "/")[n]
                need(stat.S_ISDIR(m) and u==g==0 and not m&0o022)
            self.cache[path]=directory(self.dbg("ls -p "+path),filesystem_root=path=="/")
        return self.cache[path]
    def get(self,path):
        p,_,n=path.rpartition("/")
        m,u,g,s=self.ls(p or "/")[n]
        need(stat.S_ISREG(m) and u==g==0 and not m&0o022 and 0<=s<=MAX_FILE)
        target=self.root/"leaf"
        need(not target.exists())
        try:
            need(not self.dbg("dump "+path+" "+str(target)))
            with target.open("rb") as f:
                data=f.read(MAX_FILE+1)
            need(len(data)==s)
            return data
        finally:
            if target.exists():target.unlink()
def refs(partid, q):
    out={"UUID="+str(uuid.UUID(q["UUID"])), "PARTUUID="+partid}
    if "PARTUUID" in q:
        need(str(uuid.UUID(q["PARTUUID"]))==partid)
    label=q.get("LABEL")
    if label is not None and re.fullmatch(r"[a-zA-Z0-9._-]{1,63}",label):
        out.add("LABEL="+label)
    return out

def mount_choice(fstab, ids, root_index):
    entries={}
    for line in fstab.decode("ascii").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        row=line.split()
        need(len(row)>=4)
        src,target,kind=row[:3]
        if target not in ("/","/boot"):
            # Escaped mount targets are outside this closed parser.
            need(chr(92) not in target)
            continue
        need(target not in entries and kind=="ext4")
        match=[i for i,rs in enumerate(ids) if src in rs]
        need(len(match)==1)
        entries[target]=match[0]
    need(entries.get("/")==root_index)
    boot=entries.get("/boot")
    need(boot!=root_index)
    return boot

def boot_root(grub, ids, root_index):
    # Every explicit Linux stanza needs a single literal root reference to root,
    # not merely at least one valid line amid dynamically chosen roots.
    roots=[]
    for line in grub.decode("ascii").splitlines():
        row=line.split()
        if not row or row[0] not in ("linux","linuxefi"):
            continue
        rr=[v[5:] for v in row[2:] if v.startswith("root=")]
        need(len(rr)==1)
        roots.append(rr[0])
    need(roots and all([i for i,rs in enumerate(ids) if r in rs]==[root_index] for r in roots))

def summarize(docs, cache):
    # Reject YAML aliases/duplicate keys by callers; this import is pinned below.
    parser=Path(__file__).with_name("policy.py").read_bytes()
    need(hashlib.sha256(parser).hexdigest()=="f42f56af0adb5e6568a3eb02eb0d45721d7a19bde5958764109ee42a0d760dc5")
    ns={}
    exec(compile(parser,"<pinned-policy>","exec"),ns)
    ExactLoader=ns["ExactLoader"]
    import yaml
    values={k:[] for k in ("datasource_list","manual_cache_clean","datasource","cloud_final_modules")}
    for path,d in docs:
        if (path=="/etc/cloud/cloud.cfg.d/05_logging.cfg" and len(d)==2071 and
            hashlib.sha256(d).hexdigest()=="b4b8674e13cf47acc4c21b77839cd6b980288376b4a7a550232ccf2a17f61469"):
            continue
        try:
            x=yaml.load(d,Loader=ExactLoader)
        except yaml.YAMLError:
            raise Hold() from None
        need(x is None or type(x)is dict)
        if x:
            for k in values:
                if k in x:values[k].append(x[k])
    ds=values["datasource_list"]; mc=values["manual_cache_clean"]
    return dict(datasource=("SINGLE_NOCLOUD_DECLARED" if ds==[["NoCloud"]]
                 else "ABSENT" if not ds else "MULTIPLE_WRITERS" if len(ds)>1 else "OTHER"),
                cache_policy=("CHECK_DECLARED" if len(mc)==1 and mc[0] is False
                 else "ABSENT" if not mc else "MULTIPLE_WRITERS" if len(mc)>1 else "OTHER"),
                cache=cache, datasource_overrides=bool(values["datasource"]),
                final_module_declarations=len(values["cloud_final_modules"]),
                ordered_cfg_sha256=[hashlib.sha256(x).hexdigest() for _,x in docs])
def cloud_cache_census(fs,mark):
    # This is an on-disk statement only; nothing is inferred about guest boot.
    mark("cloud-cache-parent")
    if "cloud" not in fs.ls("/var/lib"):
        return "ABSENT_CENSUSED_DIRECTORY"
    mark("cloud-cache-root")
    cloud=fs.ls("/var/lib/cloud")
    cached="instance" in cloud
    mark("cloud-cache-children")
    for key in ("seed","instances","data","sem"):
        if key in cloud:
            cached |= bool(set(fs.ls("/var/lib/cloud/"+key))-{".",".."})
    return "PRESENT" if cached else "EMPTY_CENSUSED_PATHS"

PHASES=frozenset(("guard","origin","qcow","gpt","blkid","ext4-count","ext4-refs","ext4-space","ext4-copy","ext4-fsck","ext4-list","ext4-release","root-reference","cloud-dirs","cloud-roster","cloud-leaves","cloud-cache-parent","cloud-cache-root","cloud-cache-children","cloud-summary","unchanged"))
def audit(base,scratch,mark=lambda _:None,*,from_held=None):
    mark("guard")
    deadline=time.monotonic()+220
    os.umask(0o077)
    need(base.name=="noble-origin.qcow2")
    ss=scratch.lstat()
    need(scratch.resolve()==scratch and stat.S_ISDIR(ss.st_mode) and ss.st_uid==os.geteuid()
         and stat.S_IMODE(ss.st_mode)==0o700 and not any(scratch.iterdir()))
    need(re.fullmatch(r"/[A-Za-z0-9_./-]+",str(scratch)))
    need(all(os.path.isfile(p) and os.access(p,os.X_OK) for p in TOOLS.values()))
    mark("origin")
    with os.fdopen(os.open(base,os.O_NOFOLLOW|os.O_RDONLY|os.O_CLOEXEC|os.O_NONBLOCK),"rb") as f:
        s=os.fstat(f.fileno())
        need(stat.S_ISREG(s.st_mode) and s.st_nlink==1 and 420*(1<<20)<=s.st_size<=900*(1<<20))
        initial=ident(s)
        need(initial==ident(base.lstat()) and sha(f,deadline)==ORIGIN)
        fd=f.fileno(); src=f"/proc/self/fd/{fd}"
        mark("qcow")
        size=info(zero("qemu",["info","-f","qcow2","--output=json",src],deadline,fds=(fd,)))
        ck=obj(zero("qemu",["check","-f","qcow2","--output=json",src],deadline,seconds=45,fds=(fd,)))
        need(all(type(ck.get(k,0)) is int and ck.get(k,0)==0 for k in ("check-errors","corruptions","leaks")))
        # Count worst-case full allocation, not promises about sparse compression.
        fsv=os.statvfs(scratch)
        need(fsv.f_bavail*fsv.f_frsize>=size+GIB)
        with tempfile.TemporaryDirectory(prefix="audit-",dir=scratch) as name:
            root=Path(name); raw=root/"logical.raw"
            zero("qemu",["convert","-f","qcow2","-O","raw","-S","4096",src,str(raw)],
                 deadline,seconds=75,fds=(fd,))
            m=raw.lstat();need(stat.S_ISREG(m.st_mode) and m.st_nlink==1 and m.st_size==size)
            mark("gpt")
            zero("sfdisk",["--verify",str(raw)],deadline)
            parts=gpt(zero("sfdisk",["--json",str(raw)],deadline),size,str(raw))
            mark("blkid")
            candidates=[]
            for a,b,partid,_ in parts:
                rc,out,err=run("blkid",["-p","-O",str(a*512),"-S",str((b-a)*512),
                                   "-o","export",str(raw)],deadline,allowed=(0,2))
                need(not err)
                if rc==2:
                    need(not out)
                    continue
                q=export(out)
                if q.get("TYPE")=="ext4":
                    candidates.append((a,b,partid,q))
            mark("ext4-count")
            # No guessing: only the bounded one/two ext4 case is supported.
            need(1<=len(candidates)<=2)
            mark("ext4-refs")
            ids=[refs(partid,q) for a,b,partid,q in candidates]
            mark("ext4-space")
            avail=os.statvfs(root)
            need(avail.f_bavail*avail.f_frsize>=sum((b-a)*512 for a,b,_,_ in candidates)+GIB)
            filesystems=[]
            noble=[]
            for idx,(a,b,partid,q) in enumerate(candidates):
                mark("ext4-copy")
                img=root/("part%d.raw"%idx);copy_part(raw,img,a*512,(b-a)*512,deadline)
                mark("ext4-fsck")
                _,_,err=run("e2fsck",["-f","-n",str(img)],deadline,seconds=35)
                need(re.fullmatch(rb"e2fsck [0-9][^\r\n]*\n",err))
                item=FS(img,root,deadline)
                filesystems.append(item)
                mark("ext4-list")
                if "usr" not in item.ls("/"):
                    continue
                if "lib" not in item.ls("/usr") or "os-release" not in item.ls("/usr/lib"):
                    continue
                mark("ext4-release")
                rel=item.get("/usr/lib/os-release").splitlines()
                if b"ID=ubuntu" in rel and b"VERSION_CODENAME=noble" in rel:
                    noble.append(idx)
            mark("root-reference")
            need(len(noble)==1)
            ri=noble[0]
            fs=filesystems[ri]
            a,b,_,_=candidates[ri]
            fstab=fs.get("/etc/fstab")
            boot_witnesses=[("/usr/lib/os-release",fs.get("/usr/lib/os-release")),("/etc/fstab",fstab)]
            bi=mount_choice(fstab,ids,ri)
            if bi is None:
                need(len(candidates)==1)
                grub=fs.get("/boot/grub/grub.cfg")
                boot_witnesses.append(("/boot/grub/grub.cfg",grub))
            else:
                need(len(candidates)==2)
                grub=filesystems[bi].get("/grub/grub.cfg")
            boot_root(grub,ids,ri)
            mark("cloud-dirs")
            cfg=fs.ls("/etc/cloud")
            need("cloud-init.disabled" not in cfg and "ds-identify.cfg" not in cfg)
            drop=fs.ls("/etc/cloud/cloud.cfg.d")
            mark("cloud-roster")
            keys=sorted(k for k in drop if k.endswith(".cfg"))
            need(len(keys)<=32)
            mark("cloud-leaves")
            paths=["/etc/cloud/cloud.cfg", *("/etc/cloud/cloud.cfg.d/"+k for k in keys)]
            docs=[(path,fs.get(path)) for path in paths]
            cache=cloud_cache_census(fs,mark)
            mark("cloud-summary")
            result=summarize(docs,cache)
            mark("unchanged")
            need(ident(raw.lstat())==ident(m))
            receipt=dict(status="STATIC_CENSUS_ONLY", origin_sha256=ORIGIN,
                         root_offset=a*512,root_length=(b-a)*512,virtual_bytes=size,**result)
            if from_held is not None:
                # Not CLI-accessible. New caller is a separately reviewed private
                # fixture composer, and sees only this same authenticated view.
                need(callable(from_held))
                def verify_origin(end):
                    need(ident(base.lstat())==ident(os.fstat(f.fileno()))==initial and sha(f,end)==ORIGIN)
                return receipt,from_held(temp=root,raw_path=raw,root_path=fs.img,
                    docs=tuple(docs),receipt=receipt,verify_origin=verify_origin,
                    root_witnesses=tuple(boot_witnesses))
        need(ident(base.lstat())==ident(os.fstat(f.fileno()))==initial and sha(f,deadline)==ORIGIN)
        return receipt
def cli(argv):
    phase="guard"
    def mark(value):
        nonlocal phase
        need(value in PHASES)
        phase=value
    try:
        need(len(argv)==3 and argv[0]=="--audit-stock-only")
        print(json.dumps(audit(Path(argv[1]),Path(argv[2]),mark),sort_keys=True))
    except (ValueError,TypeError,OSError,KeyError,AttributeError,ImportError,RuntimeError,subprocess.SubprocessError) as error:
        if isinstance(error,(TimeoutError,subprocess.TimeoutExpired)):
            kind="timeout"
        elif isinstance(error,OSError):
            kind="io"
        elif isinstance(error,ImportError):
            kind="dependency"
        else:
            kind="refused"
        print(json.dumps(dict(status="STOP_BEFORE_VM",phase=phase,reason=kind),sort_keys=True))
        return 75
    return 0
if __name__=="__main__":
    sys.exit(cli(sys.argv[1:]))
