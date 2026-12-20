"""Private synthetic stage4 media constructor; no mount/install/network/VM.
Exact tool paths and bounded literal argv. Tool availability and two-build
reproducibility need proof on the disposable runner before media acceptance.
"""
import base64, hashlib, json, os, re, selectors, stat, subprocess, time
from pathlib import Path
import uuid
MIB=1024**2
EPOCH=1797292800
UUID="ab3a4ade-2ba2-4cbb-9fef-45a1dc06038a"
SIZE=512*MIB
BIN=("containerd","containerd-shim-runc-v2","ctr","docker","docker-init","docker-proxy","dockerd","runc")
VENDOR="6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9"
PACK_COMMIT="90774488b04653cefb94796cfed39eba4b65386a"
NOBLE="8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757"
FIXED={
 "bootstrap_v4.py":(15288,"306bdc85c77b647b45cd7eff028cb9f7d03f89337392c91975b4fceac8587159"),
 "serial_runner.py":(4465,"9561b0624148e11204425eff94935bdc900534651425af7e1632465c80f53126"),
 "power_gate_wal_v1.py":(5648,"8bb2e4131331c15c97d513019e693c94f01d66facc7f7c5a13aa6cfbf880ce19"),
 "role_v1.py":(15707,"5f1d74f7afdc00c1ac9e5d61d33a65afe3be57c3bef34bde5f4985c9c7a4b7ba"),
 "validator_wal_v1.py":(3026,"0d0bf837306224b36af6c2c1cb45eb2afa869e116974fff34e6151eb598a4354"),
 "preflight_v2.py":(9212,"8defabb6eadbc6f5181434a7e92af8b31f4171f4476d1b0dbdc9fe1d1dbeff70"),
 "held_fixture_bus.py":(7783,"e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23"),
 "held_engine.py":(2437,"c314ce0e5f1995564e9c5598880e9b1e824ba96dd8ea256cf885a5681ac8ea91"),
 "stage4-disposable-engine-v1.service":(799,"fc512c5706fc04ee5829f5f3841f788eb51046a43c314d552f991f065fdef3a8"),
 "daemon.json":(3,"ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356"),
 "stage4-disposable-slots.oci.tar":(2058240,"c83e5e8182dcc8564fa383900f4fc9c845d5d8f0c5823e8884276d785cbc1741")}
ISO=("meta-data","network-config","user-data")
TOOLS=("/usr/sbin/mke2fs","/usr/sbin/debugfs","/usr/sbin/e2fsck","/usr/bin/xorriso")
class Hold(ValueError): pass
class ToolExit(Hold):
    def __init__(self,code):
        if type(code) is not int or not -127<=code<=255 or code==0:raise Hold()
        self.code=code
        super().__init__('stage4 fixture tool exit')
def need(test):
    if not test:raise Hold("STAGE4_MEDIA_CONSTRUCTOR_HOLD")
def pin(v):return type(v)is str and bool(re.fullmatch(r"[a-f0-9]{64}",v)) and v!="0"*64
def intspan(x,a,b):return type(x)is int and a<=x<=b
def sha(x):return hashlib.sha256(x).hexdigest()
def canon(x):return (json.dumps(x,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def pairs(kv):
    o={}
    for k,v in kv:need(k not in o);o[k]=v
    return o
def canonical(raw,cap):
    need(0<len(raw)<=cap);q=json.loads(raw,object_pairs_hook=pairs);need(type(q)is dict and canon(q)==raw);return q
def shape(o,keys):
    need(type(o)is dict and set(o)==set(keys));return o
def descriptor(o,limit):
    shape(o,("size","sha256"));need(intspan(o["size"],1,limit) and pin(o["sha256"]))
    return o["size"],o["sha256"]
def inventory(raw,want):
    need(pin(want) and sha(raw)==want)
    q=shape(canonical(raw,16384),("kind","dockerOfficialPackagingCommit","nobleDate","noble","engine"))
    need((q["kind"],q["dockerOfficialPackagingCommit"],q["nobleDate"])==
         ("stage4-disposable-static-engine-provenance-v1",PACK_COMMIT,"20261215"))
    n=descriptor(q["noble"],900*MIB);need(n[0]>=420*MIB and n[1]==NOBLE)
    e=shape(q["engine"],("source","files"))
    a=descriptor(e["source"],95_000_000);need(a[0]>=60_000_000 and a[1]==VENDOR)
    files={k:descriptor(v,192*MIB) for k,v in shape(e["files"],BIN).items()}
    need(all(x[0]>=65536 for x in files.values()) and sum(x[0] for x in files.values())<=448*MIB)
    out={**FIXED,**files,"manifest.json":(len(raw),want)}
    need(sum(x[0] for x in out.values())<=SIZE-60*MIB)
    return dict(sorted(out.items()))

def decoded_seed_sources(raw,expected,manifest):
    need(pin(expected) and sha(raw)==expected)
    q=shape(canonical(raw,131072),("kind","scope","dataDrive","hostPrerequisites","sources"))
    need(q["kind"]=="stage4-two-nocloud-seed-sources/v1" and q["scope"]=="synthetic-docker-wal-only"
         and q["dataDrive"]["manifest"]==manifest and q["dataDrive"]["label"]=="STAGE4WAL"
         and q["dataDrive"]["type"]=="ext4" and q["dataDrive"]["readOnly"] is True)
    ret={}
    for key,s in shape(q["sources"],("seed1","seed2")).items():
        need(shape(s,("volumeId","leaves"))["volumeId"]=="CIDATA")
        r={}
        for name,value in shape(s["leaves"],ISO).items():
            shape(value,("base64","sha256"))
            b=base64.b64decode(value["base64"],validate=True)
            need(base64.b64encode(b).decode()==value["base64"] and 0<len(b)<=32768 and sha(b)==value["sha256"])
            r[name]=b
        need(sum(map(len,r.values()))<=32768 and r["user-data"].startswith(b"#cloud-config\n"))
        q2=canonical(r["meta-data"],256)
        need(re.fullmatch("iid-stage4-fixture-"+key[-1]+"-[0-9a-f]{24}",q2["instance-id"]))
        need(r["network-config"]==canon({"ethernets":{},"version":2}))
        ret[key]=r
    return ret

def ident(s):return s.st_dev,s.st_ino,s.st_mode,s.st_uid,s.st_gid,s.st_nlink
def generation(s):return *ident(s),s.st_size,s.st_ctime_ns,s.st_mtime_ns
def check_dir(p):
    need(type(p)is Path or isinstance(p,Path))
    need(p.is_absolute() and p.resolve(strict=True)==p)
    q=p.lstat()
    need(stat.S_ISDIR(q.st_mode) and q.st_uid==os.geteuid() and stat.S_IMODE(q.st_mode)==0o700)
    return ident(q)
def read_held(path,maximum,expected=None,target=None):
    f=os.open(path,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_RDONLY|os.O_CLOEXEC)
    with os.fdopen(f,"rb") as h:
        s=os.fstat(f)
        need(stat.S_ISREG(s.st_mode) and s.st_uid==os.geteuid() and s.st_nlink==1 and
             not s.st_mode&0o022 and intspan(s.st_size,1,maximum))
        if expected is not None:need(s.st_size==expected[0])
        dig=hashlib.sha256();n=0;blocks=[] if target is True else None
        while data:=h.read(MIB):
            n+=len(data);need(n<=s.st_size);dig.update(data)
            if blocks is not None:blocks.append(data)
            elif target is not None:target.write(data)
        value=(n,dig.hexdigest())
        need(n==s.st_size and generation(s)==generation(os.fstat(f))==generation(path.lstat()))
        if expected is not None:need(value==expected)
        return b"".join(blocks) if blocks is not None else value

def output(path,data=None,size=None):
    fd=os.open(path,os.O_NOFOLLOW|os.O_EXCL|os.O_CREAT|os.O_WRONLY|os.O_CLOEXEC,0o600)
    with os.fdopen(fd,"wb") as w:
        if data is not None:w.write(data)
        if size is not None:w.truncate(size)
        w.flush();os.fsync(w.fileno())
    os.utime(path,ns=(EPOCH*10**9,)*2,follow_symlinks=False)

def bounded(argv,cwd,timeout,cap=16384):
    need(type(argv)is tuple and argv[0] in TOOLS and all(type(x)is str for x in argv))
    env={"LANG":"C","LC_ALL":"C","PATH":"/usr/bin:/usr/sbin:/bin","TZ":"UTC",
         "E2FSPROGS_FAKE_TIME":str(EPOCH),"SOURCE_DATE_EPOCH":str(EPOCH),"MKE2FS_CONFIG":"/dev/null"}
    deadline=time.monotonic()+timeout
    with subprocess.Popen(argv,cwd=cwd,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT,env=env,umask=0o077) as p:
        try:
            raw=bytearray()
            with selectors.DefaultSelector() as s:
                s.register(p.stdout,selectors.EVENT_READ)
                while True:
                    left=deadline-time.monotonic();need(left>0 and s.select(left))
                    part=os.read(p.stdout.fileno(),min(4096,cap+1-len(raw)))
                    if not part:break
                    raw.extend(part);need(len(raw)<=cap)
            need(time.monotonic()<deadline)
            rc=p.wait(timeout=max(.001,deadline-time.monotonic()))
            if rc!=0:raise ToolExit(rc)
            return bytes(raw)
        finally:
            if p.poll() is None:p.kill();p.wait(timeout=2)

def fs_plan(names):
    need(tuple(sorted(names))==tuple(names) and set(names)==set(FIXED)|set(BIN)|{"manifest.json"})
    fmt=(TOOLS[0],"-F","-t","ext4","-b","4096","-I","256","-N","256","-m","0",
         "-L","STAGE4WAL","-U",UUID,"-O","none,extent,filetype,sparse_super,large_file,huge_file,dir_nlink,extra_isize",
         "-E",f"root_owner=0:0,hash_seed={UUID},lazy_itable_init=0","engine.ext4",str(SIZE//4096))
    rows=["rmdir /lost+found","set_inode_field / mode 040700","set_inode_field / uid 0","set_inode_field / gid 0"]
    for k in names:
        need(re.fullmatch(r"[a-z0-9._-]+",k))
        rows += [f"write src/{k} /{k}",f"set_inode_field /{k} mode 0100400",
                 f"set_inode_field /{k} uid 0",f"set_inode_field /{k} gid 0"]
    return fmt,("\n".join(rows)+"\n").encode()

def fs_header(path):
    with open(path,"rb") as f:f.seek(1024);s=f.read(1024)
    le=lambda i,n:int.from_bytes(s[i:i+n],"little")
    need(len(s)==1024 and le(56,2)==0xef53 and le(58,2)==1 and le(24,4)==2
         and le(4,4)*4096==SIZE and s[104:120]==uuid.UUID(UUID).bytes
         and s[120:136].rstrip(b"\0")==b"STAGE4WAL")
    # No journal, no external journal or encrypted/inaccessible optional formats.
    need(le(92,4)&4==0 and le(96,4)==(0x2|0x40) and le(100,4)==(0x1|0x2|0x8|0x20|0x40))

def fs_rows(raw,files):
    obs={}
    for l in raw.decode("ascii").splitlines():
        if not l.startswith("/"):continue
        row=l.split("/")
        need(len(row)==8 and row[0]==row[-1]=="" and row[1].isdigit())
        ino,mode,uid,gid,name,size=row[1:7]
        need(uid==gid=="0" and name not in obs)
        if name in (".",".."):need(ino=="2" and mode=="040700" and size=="")
        else:need(name in files and mode=="100400" and int(size)==files[name][0] and int(ino)>10)
        obs[name]=ino
    need(set(obs)==set(files)|{".",".."} and len(set(obs.values()))==len(files)+1)

def fs_validate(root,files,run=bounded,*,mark=lambda _phase:None):
    p=root/"engine.ext4";s=p.lstat();need(s.st_size==SIZE and stat.S_ISREG(s.st_mode))
    mark("ext4_header")
    fs_header(p)
    mark("ext4_fsck")
    run((TOOLS[2],"-fn","engine.ext4"),root,22)
    mark("ext4_roster")
    fs_rows(run((TOOLS[1],"-R","ls -p /","engine.ext4"),root,8),files)
    mark("ext4_root_inode")
    need(re.search(rb"(?m)^Links:\s*2\s+Blockcount:\s*[1-9][0-9]*\s*$",
                   run((TOOLS[1],"-R","stat /","engine.ext4"),root,8)))
    mark("ext4_leaves")
    for k,(n,sig) in files.items():
        b=run((TOOLS[1],"-R","stat /"+k,"engine.ext4"),root,8)
        need(re.search(rb"(?m)^Links:\s*1\s+Blockcount:\s*[1-9][0-9]*\s*$",b))
        run((TOOLS[1],"-R",f"dump /{k} readback/{k}","engine.ext4"),root,15)
        read_held(root/"readback"/k,n,(n,sig));(root/"readback"/k).unlink()
    mark("ext4_seal")
    exact=read_held(p,SIZE)
    need(generation(p.lstat())==generation(s))
    return exact

def iso_plan(i):
    need(type(i)is int and i in (1,2))
    return (TOOLS[3],"-as","mkisofs","-quiet","-J","-no-pad","-V","CIDATA","-o",f"seed{i}.iso",f"seed{i}")

def den(b):
    h=len(b)//2;x=int.from_bytes(b[:h],"little")
    need(x==int.from_bytes(b[h:],"big"));return x
def iso_record(b):
    need(len(b)>=34 and b[0]==len(b) and b[1]==0 and den(b[28:32])==1
         and b[26]==b[27]==0 and 33+b[32]<=len(b))
    return den(b[2:10]),den(b[10:18]),b[25],b[33:33+b[32]]

def iso_verify(raw,wanted,*,mark=lambda _phase:None):
    mark("iso_descriptors")
    B=2048
    need(len(raw)%B==0 and 20*B<=len(raw)<=4*MIB)
    desc={}
    for i in range(16,25):
        d=raw[i*B:(i+1)*B];need(d[1:7]==b"CD001\x01" and d[0] in (1,2,255))
        if d[0]==255:break
        need(d[0] not in desc);desc[d[0]]=d
    else:need(False)
    terminator_lba=i
    need(set(desc)=={1,2})
    need(desc[1][40:72].rstrip(b" ")==b"CIDATA" and desc[2][40:72].decode("utf-16be").rstrip(" ")=="CIDATA"
         and desc[2][88:91] in (b"%/@",b"%/C",b"%/E"))
    def get(span,*,primary_root=False):
        off,n,flag,_=span
        # A plain PVD, Joliet and terminator occupy sectors 16-18. xorriso
        # may immediately place the PVD root directory at sector 19.
        first=(19 if primary_root and terminator_lba==18 and raw[16*B]==1 and raw[17*B]==2 else 20)
        need(flag in (0,2) and off>=first and off>terminator_lba
             and intspan(n,1,4*MIB) and off*B+n<=len(raw))
        return raw[off*B:off*B+n]
    sets=[]
    for typ,d in desc.items():
        mark("iso_primary_root" if typ==1 else "iso_joliet_root")
        need(den(d[80:88])*B==len(raw) and den(d[128:132])==B)
        root=iso_record(d[156:156+d[156]])
        need(root[2:]==(2,b"\0"))
        data=get(root,primary_root=typ==1);found={};dots=set();p=0
        while p<len(data):
            if not data[p]:
                q=min(((p//B)+1)*B,len(data));need(not any(data[p:q]));p=q;continue
            n=data[p];need(p+n<=len(data) and p//B==(p+n-1)//B)
            rec=iso_record(data[p:p+n]);p+=n
            if rec[3] in (b"\x00",b"\x01"):
                need(rec[2]==2 and rec[:2]==root[:2] and rec[3] not in dots);dots.add(rec[3]);continue
            need(rec[2]==0 and rec[3] not in found);found[rec[3]]=rec[:2]
        need(len(found)==3 and len(set(found.values()))==3 and dots=={b"\x00",b"\x01"})
        if typ==2:
            data2={k.decode("utf-16be").removesuffix(";1"):get((v[0],v[1],0,k)) for k,v in found.items()}
            need(data2==wanted)
        sets.append(set(found.values()))
    mark("iso_shared_bytes")
    need(sets[0]==sets[1])

def build(inputs,output_dir,*,manifest_sha,seed_bundle_sha,mark=lambda _phase,_seed=None:None):
    """No CLI authority; caller supplies exact reviewed private immutable inputs."""
    mark("input_shape")
    check_dir(inputs);out=check_dir(output_dir);need(not any(output_dir.iterdir()))
    manifest=read_held(inputs/"manifest.json",16384,target=True)
    files=inventory(manifest,manifest_sha)
    seeds=decoded_seed_sources(read_held(inputs/"seeds.json",131072,target=True),seed_bundle_sha,manifest_sha)
    mark("input_copy")
    layout=("src","readback","seed1","seed2")
    for name in layout:(output_dir/name).mkdir(mode=0o700)
    # Own mkdir calls legitimately change a directory's hardlink count.
    # Pin its same inode/owner/mode after that exact namespace change, not
    # the impossible empty-directory link count.
    populated=check_dir(output_dir)
    need(populated[:-1]==out[:-1] and populated[-1] in (out[-1],out[-1]+len(layout))
         and set(p.name for p in output_dir.iterdir())==set(layout))
    children={n:check_dir(output_dir/n) for n in layout}
    for k,(n,d) in files.items():
        dest=output_dir/"src"/k
        with os.fdopen(os.open(dest,os.O_NOFOLLOW|os.O_EXCL|os.O_CREAT|os.O_CLOEXEC|os.O_WRONLY,0o400),"wb") as w:
            read_held(inputs/k,n,(n,d),target=w);w.flush();os.fsync(w.fileno())
        os.utime(dest,ns=(EPOCH*10**9,)*2,follow_symlinks=False)
    fmt,ops=fs_plan(tuple(files));output(output_dir/"edit.txt",ops)
    engine=output_dir/"engine.ext4";output(engine,size=SIZE);start=ident(engine.lstat())
    mark("ext4_format")
    bounded(fmt,output_dir,40)
    mark("ext4_edit")
    bounded((TOOLS[1],"-w","-f","edit.txt","engine.ext4"),output_dir,75,65536)
    need(ident(engine.lstat())==start)
    proven={"engine.ext4":fs_validate(output_dir,files,mark=mark)}
    for i,(name,leaves) in enumerate(sorted(seeds.items()),1):
        for k,b in sorted(leaves.items()):output(output_dir/name/k,b)
        os.utime(output_dir/name,ns=(EPOCH*10**9,)*2,follow_symlinks=False)
        mark("iso_format",i)
        bounded(iso_plan(i),output_dir,20)
        mark("iso_read",i)
        raw=read_held(output_dir/(name+".iso"),4*MIB,target=True)
        iso_verify(raw,leaves,mark=lambda phase:mark(phase,i))
        proven[name+".iso"]=(len(raw),sha(raw))
    mark("fixture_readback")
    ret={}
    for name,cap in (("engine.ext4",SIZE),("seed1.iso",4*MIB),("seed2.iso",4*MIB)):
        p=output_dir/name
        fd=os.open(p,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC)
        try:
            a=os.fstat(fd);need(ident(a)==ident(p.lstat()) and stat.S_ISREG(a.st_mode))
            os.fchmod(fd,0o400);os.fsync(fd)
            n,sig=read_held(p,cap,proven[name])
            need(generation(os.fstat(fd))==generation(p.lstat()))
        finally:os.close(fd)
        ret[name]={"size":n,"sha256":sig}
    need(populated==check_dir(output_dir)
         and all(children[n]==check_dir(output_dir/n) for n in layout)
         and set(p.name for p in output_dir.iterdir())==set(layout)|{"edit.txt","engine.ext4","seed1.iso","seed2.iso"})
    mark("fixture_complete")
    fd=os.open(output_dir,os.O_RDONLY|os.O_NOFOLLOW|os.O_DIRECTORY|os.O_CLOEXEC)
    try:os.fsync(fd)
    finally:os.close(fd)
    return ret

def build_reproducible(inputs,out_one,out_two,*,manifest_sha,seed_bundle_sha,mark=lambda _build,_phase,_seed=None:None):
    """Call only from an independently qualified disposable packaging runner."""
    need(check_dir(out_one)!=check_dir(out_two))
    args=dict(manifest_sha=manifest_sha,seed_bundle_sha=seed_bundle_sha)
    a=build(inputs,out_one,**args,mark=lambda phase,seed=None:mark(1,phase,seed))
    b=build(inputs,out_two,**args,mark=lambda phase,seed=None:mark(2,phase,seed))
    mark(0,"reproducible_compare")
    for name,label in (("engine.ext4","engine"),("seed1.iso","seed1"),("seed2.iso","seed2")):
        if a[name]!=b[name]:mark(0,"reproducible_diff_"+label)
    need(a==b)
    return a
