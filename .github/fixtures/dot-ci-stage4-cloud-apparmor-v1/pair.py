#!/usr/bin/env python3
"""Stage 4: one independently scoped, disconnected, synthetic cold pair.
No production credentials, images, services, ports, network, or data.
"""
import contextlib, hashlib, json, lzma, os, re, secrets, signal, stat, subprocess, sys, time, types
from pathlib import Path

REPO = "Namsr/tarkov-stats"
BASE = "dot-ci-systemd-base-744343a9"
BASE_SHA = "a2b014501fea27ac4389bbd23fbdce26fa52c3bf"
HEAD = "dot-ci-stage4-cloud-apparmor-v1"
HERE = Path(__file__).parent.resolve(strict=True)
NOBLE = "8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757"
MANIFEST = "35a54d070fcfad101ed275c382b6209c798041d0b264ea7ec74afaa85efe6e8e"
OCI = (2058240,"c83e5e8182dcc8564fa383900f4fc9c845d5d8f0c5823e8884276d785cbc1741")
SEED_XZ = (820364,"f2a2b668347b5ae2acfe0e4929054d8ff835fa9c12e50ee4a7ecb8d786e63188")
MIB = 1 << 20
PAIR_BODY_NS = 1_310_000_000_000  # 1320s outer shell deadline; retain cleanup margin.
PINS = {
    "phase_budget.py":"ce89913d9b8c81657b14e470a0ac9bf323f8eab08955e5578d86ef6c36f06d87",
    "audit.py": "6ab3ce9366223f89327a529bdb9029bab2e7f5426fcacbfbb445821fbd2928dc",
    "derive_base.py": "7ce86d73e3508ca3bec2e5cacae73168e471fdb623f6cd87e6057c0185306f0d",
    "region.py": "57093ae28542793bce54627c471e6781217f5f58be2c5190e393dce0373f23d5",
    "policy.py": "f42f56af0adb5e6568a3eb02eb0d45721d7a19bde5958764109ee42a0d760dc5",
    "policy_rewrite.py": "4ab57b995df2356791b7a2e32270abd61e258e613409fdedf0555552e806c8cd",
    "seal_v2.py": "2226c803625ea78a73ece80bc773394a8f1c5a3d28cc668a802498e7da75dc9d",
    "render_seeds.py": "4e817e1de1872c71cc8bd1c74ed8f81edd100f1d90621b234b4e03c46252d51f",
    "seed_prepare.py": "6f5ea8e16e8dd9bbeb91170b9dcaf8148f9914b83fef1d9f89cf57323244904b",
    "constructor_v2.py": "aa13bc3773b7eeb7cf5688171974089d8f50d3ed9e610f0509764e609d5d60af",
    "coordinator_v3.py": "ebd8d6a907be5c3a939d2b6fed44ee7dbff1169cff62793667c027be944bceac",
    "adapter_v4.py": "af1dbfe5ef5dfb2538dbb28b0cc3cb8aa38da9d60e0ccd5c5129f345df5b71cd",
    "media_v4.py": "a5846b48637f5e27508691d927c6746766bd5b5611fb08f957013b8291f85715",
    "validator_wal_v2.py": "6977c1cddce0fa8dd3f9cec4715e7455e4b02e1db90213ce822f30a6829233ad",
    "terminal.py": "6c471cb996804e98fa643b217e51cd61c459abe581885365f2ac927ad3173d5f",
}

class Hold(ValueError):
    pass

def need(ok):
    if not ok:
        raise Hold("STAGE4_COLD_PAIR_HOLD")

def sha(raw):
    return hashlib.sha256(raw).hexdigest()

def canon(val):
    return (json.dumps(val,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()

def stage(value):
    need(value in ("event","origins","derive","seed_media","cold_pair",
                   "derive_policy","derive_config","derive_readback","derive_image_check","derive_ready","seed_inputs_ready",
                   "boot1_begin","boot1_terminal","boot2_begin","boot2_terminal","aggregate_budget_exhausted"))
    print(f"STAGE4_COLD_CHECKPOINT:{value}",flush=True)

def stamp(s):
    return (s.st_dev,s.st_ino,s.st_mode,s.st_uid,s.st_gid,s.st_nlink,s.st_size,s.st_ctime_ns,s.st_mtime_ns)

def held(path,limit):
    with os.fdopen(os.open(path,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC|os.O_RDONLY),"rb") as f:
        s=os.fstat(f.fileno())
        need(stat.S_ISREG(s.st_mode) and s.st_nlink==1 and s.st_uid==os.geteuid()
             and not s.st_mode&0o022 and 0<s.st_size<=limit and stamp(path.lstat())==stamp(s))
        b=f.read(limit+1)
        need(len(b)==s.st_size and stamp(path.lstat())==stamp(os.fstat(f.fileno()))==stamp(s))
        return b

def pin_bytes(name,cap=32768):
    need(name in PINS and re.fullmatch(r"[a-z0-9_]+\.py",name))
    b=held(HERE/name,cap)
    need(sha(b)==PINS[name])
    return b

def load(name):
    b=pin_bytes(name)
    m=types.ModuleType("stage4_pinned_"+name[:-3])
    m.__file__=str(HERE/name)
    sys.modules[m.__name__]=m
    exec(compile(b,m.__file__,"exec"),m.__dict__)
    return m

def directory(p,empty=False):
    s=p.lstat()
    need(p.resolve(strict=True)==p and s.st_uid==os.geteuid()
         and stat.S_ISDIR(s.st_mode) and stat.S_IMODE(s.st_mode)==0o700 and (not empty or not any(p.iterdir())))
    return s.st_dev,s.st_ino,s.st_uid

def event():
    e=os.environ
    for k,want in (
        ("CI","true"),("GITHUB_ACTIONS","true"),("RUNNER_ENVIRONMENT","github-hosted"),
        ("GITHUB_REPOSITORY",REPO),("GITHUB_EVENT_NAME","pull_request"),
        ("GITHUB_RUN_ATTEMPT","1"),("GITHUB_BASE_REF",BASE),("GITHUB_HEAD_REF",HEAD)):
        need(e.get(k)==want)
    need(not e.get("GH_TOKEN") and not e.get("GITHUB_TOKEN"))
    number=re.fullmatch(r"refs/pull/([1-9][0-9]{0,7})/merge",e["GITHUB_REF"])
    need(number)
    p=Path(e["GITHUB_EVENT_PATH"])
    need(p.is_absolute() and p.resolve(strict=True)==p)
    q=json.loads(held(p,524288))
    pr=q["pull_request"]
    need(q["action"]=="opened" and pr["draft"] is True and q["number"]==int(number[1]))
    need(pr["base"]["sha"]==BASE_SHA and pr["base"]["ref"]==BASE and pr["base"]["repo"]["full_name"]==REPO)
    need(pr["head"]["ref"]==HEAD and pr["head"]["repo"]["full_name"]==REPO)

def new_file(path,b):
    with os.fdopen(os.open(path,os.O_NOFOLLOW|os.O_EXCL|os.O_CREAT|os.O_CLOEXEC|os.O_WRONLY,0o400),"wb") as w:
        w.write(b)
        w.flush()
        os.fsync(w.fileno())

def fixture_archive(blob):
    need(len(blob)==SEED_XZ[0] and sha(blob)==SEED_XZ[1])
    d=lzma.LZMADecompressor(format=lzma.FORMAT_XZ,memlimit=96*MIB)
    raw=d.decompress(blob,max_length=OCI[0]+1)
    need(d.eof and not d.unused_data and (len(raw),sha(raw))==OCI)
    return raw

def stock_verified_in_graph(g,m,a,b):
    need(type(b) is not dict and b.path==Path(g.path)/"base.qcow2")
    need(m.qcow(g.fds[0],os.fstat(g.fds[0]).st_size)==3758096384)
    need(a.ident(os.fstat(g.fds[0]))==a.ident(b.path.lstat())==b.fingerprint
         and g.pins[0]==b.sha256 and os.fstat(g.fds[0]).st_size==b.bytes)

def build_overlay(a,m,dst):
    need(not os.path.lexists(dst) and dst.name=="overlay.qcow2")
    limit=time.monotonic()+22
    a.zero("qemu",["create","-f","qcow2","-o","compat=1.1,cluster_size=65536,lazy_refcounts=off",
                    str(dst),"3758096384"],limit,seconds=12)
    fd=os.open(dst,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC|os.O_NONBLOCK)
    with os.fdopen(fd,"rb") as f:
        s=os.fstat(fd)
        need(stamp(s)==stamp(dst.lstat()) and stat.S_ISREG(s.st_mode) and s.st_nlink==1
             and s.st_uid==os.geteuid() and 104<=s.st_size<=4*MIB)
        os.fchmod(fd,0o600)
        os.fsync(fd)
        s=os.fstat(fd)
        need(m.qcow(fd,s.st_size)==3758096384)
        src=f"/proc/self/fd/{fd}"
        check=a.obj(a.zero("qemu",["check","-f","qcow2","--output=json",src],limit,fds=(fd,)))
        need(all(type(check.get(k,0)) is int and check.get(k,0)==0
                 for k in ("check-errors","corruptions","leaks")))
        need(check.get("allocated-clusters",0)==0)
        dig=a.sha(f,limit)
        need(stamp(s)==stamp(os.fstat(fd))==stamp(dst.lstat()))
        return dig

def compose(root):
    # All component source names are fixed and exact. No arbitrary callbacks,
    # receipt JSON, candidate path/URL, or substituted actor can cross this CLI.
    root_id=directory(root)
    need(set(p.name for p in root.iterdir())=={"media"} and directory(root/"media"))
    for name in PINS:pin_bytes(name)
    exact={name:load(name+".py") for name in (
      "audit","derive_base","region","policy_rewrite","seal_v2","render_seeds",
      "constructor_v2","coordinator_v3","adapter_v4","media_v4","validator_wal_v2","phase_budget")}
    audit=exact["audit"]
    guest,inputs,blocks,repeat,seal,audit_scratch=tuple(root/k for k in
       ("guest","inputs","blocks","repeat","seal","audit"))
    for p in (guest,inputs,blocks,repeat,seal,audit_scratch):p.mkdir(mode=0o700)
    need(len(os.fsencode(str(guest/"boot2/qmp.sock")))<108)
    for k in exact["media_v4"].BOOT_DIRS:(guest/k).mkdir(mode=0o700)
    # Stage #897's deterministic measured manifest, not just a Docker version.
    media=root/"media";stage("origins")
    noble=media/"noble-origin.qcow2"
    engine_manifest=exact["seal_v2"].pack(media/"docker.tgz",noble,seal)
    need(engine_manifest==MANIFEST)
    stage("derive")
    hook=exact["derive_base"].bind(audit,exact["region"],exact["policy_rewrite"],
                                   pin_bytes("policy.py"),guest/"base.qcow2",mark=stage)
    census,base=audit.audit(noble,audit_scratch,from_held=hook)
    need(census==exact["policy_rewrite"].STOCK and census["origin_sha256"]==NOBLE
         and type(base) is exact["derive_base"].Base)
    m=exact["media_v4"];ctor=exact["constructor_v2"];renderer=exact["render_seeds"]
    overlay=build_overlay(audit,m,guest/"overlay.qcow2")
    disk=sha(canon(["stage4-derived-held-disk/v1",NOBLE,base.sha256,base.receipt_sha,overlay]))
    first,second=(secrets.token_hex(32) for _ in range(2))
    need(first[:24]!=second[:24])
    a1=sha(canon(["stage4-tested-stock-fixture-v1",MANIFEST,disk,first]).rstrip(b"\n"))
    a2=sha(canon(["stage4-explicit-fixture-return-v1",MANIFEST,disk,second]).rstrip(b"\n"))
    stage("seed_media")
    data=renderer.build(pin_bytes("seed_prepare.py"),MANIFEST,disk,first,second,a1,a2)
    raw_seeds=canon(data)
    new_file(inputs/"seeds.json",raw_seeds)
    engine_root=seal/"stage4-engine-media-v1"
    mb=held(engine_root/"manifest.json",16384);need(sha(mb)==MANIFEST)
    names=ctor.inventory(mb,MANIFEST)
    new_file(inputs/"manifest.json",mb)
    for n,(size,sig) in names.items():
        if n=="manifest.json":continue
        p=inputs/n
        if n=="stage4-disposable-slots.oci.tar":
            new_file(p,fixture_archive(held(HERE/"stage4-disposable-slots.oci.tar.xz",MIB)))
        else:
            src=(engine_root if n in ctor.BIN else HERE)/n
            with os.fdopen(os.open(p,os.O_NOFOLLOW|os.O_EXCL|os.O_CREAT|os.O_CLOEXEC|os.O_WRONLY,0o400),"wb") as out:
                ctor.read_held(src,size,(size,sig),target=out);out.flush();os.fsync(out.fileno())
    stage("seed_inputs_ready")
    def media_stage(build,phase,seed=None):
        build_phases={"input_shape","input_copy","ext4_format","ext4_edit","ext4_header","ext4_fsck",
             "ext4_roster","ext4_root_inode","ext4_leaves","ext4_seal","fixture_readback","fixture_complete"}
        iso_phases={"iso_format","iso_read","iso_descriptors","iso_primary_root","iso_joliet_root","iso_shared_bytes"}
        repeat_phases={"reproducible_compare","reproducible_diff_engine","reproducible_diff_seed1","reproducible_diff_seed2"}
        need(type(build) is int and (build in (1,2) and (phase in build_phases and seed is None
             or phase in iso_phases and type(seed) is int and seed in (1,2))
             or build==0 and phase in repeat_phases and seed is None))
        print(f"STAGE4_MEDIA_BUILD:{build}:{phase}:{seed if seed is not None else 0}",flush=True)
    try:
        assets=ctor.build_reproducible(inputs,blocks,repeat,manifest_sha=MANIFEST,
                                       seed_bundle_sha=sha(raw_seeds),mark=media_stage)
    except ctor.ToolExit as fault:
        print(f"STAGE4_MEDIA_TOOL_RC:{fault.code}",flush=True)
        raise
    need(set(assets)=={"engine.ext4","seed1.iso","seed2.iso"})
    for n,entry in assets.items():
        need(not os.path.lexists(guest/n) and set(entry)=={"sha256","size"})
        os.rename(blocks/n,guest/n)
        ctor.read_held(guest/n,entry["size"],(entry["size"],entry["sha256"]))
    need(directory(root)==root_id)
    return exact,base,assets,disk,(first,second),overlay,guest

def run_pair(root,deadline_ns):
    exact,base,assets,disk,challenges,overlay,guest=compose(root)
    m=exact["media_v4"];cv=exact["coordinator_v3"];validator=exact["validator_wal_v2"]
    a=exact["audit"];adapter=exact["adapter_v4"];phase=exact["phase_budget"]
    need(adapter.TERMINAL_SHA==PINS["terminal.py"]==cv.TERMINAL_PIN and phase.TOTAL_NS==cv.BOOT_NS)
    got=[]
    def launch(plan):
        need(type(plan)is m.Plan and plan.ordinal==len(got)+1 and plan.ordinal in (1,2))
        need(plan.cwd==str(guest/m.BOOT_DIRS[plan.ordinal-1]) and plan.qmp==plan.cwd+"/qmp.sock")
        need(plan.argv[0]=="/usr/bin/qemu-system-x86_64" and
             plan.argv[plan.argv.index("-nic")+1]=="none" and
             plan.argv[plan.argv.index("-monitor")+1]=="none")
        stage("boot1_begin" if plan.ordinal==1 else "boot2_begin")
        # Same group as the hard outer timeout. SIGTERM is handled below so
        # only this owned child is reaped, and a timed-out child never passes.
        p=subprocess.Popen(plan.argv,cwd=plan.cwd,pass_fds=plan.fds,stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,umask=0o077,start_new_session=False,
            env={"LANG":"C","PATH":"/usr/bin:/bin","TZ":"UTC"})
        got.append(p.pid)
        return p
    def observe(*args,**kw):
        ans=adapter.observe(*args,**kw)
        if ans.get("tag")=="STAGE4_HOST_TERMINAL_PASS":
            stage("boot1_terminal" if len(got)==1 else "boot2_terminal")
        elif ans.get("tag")=="STAGE4_HOST_TERMINAL_HOLD":
            diag=ans["diagnostic"]
            flags=("qmp_peer","qmp_caps","serial_seen","receipt_seen","ready","kernel_powerdown","qmp_shutdown")
            labels={"adapter_contract","clock_regression","deadline","shutdown_deadline",
                    "duplicate_or_out_of_order","stream","stream_cap","line_cap","wrong_challenge",
                    "malformed_qmp","qmp_reset","wrong_shutdown","invalid_eof","process_exit",
                    "cleanup_or_timeout","incomplete","exit_before_terminal_evidence",
                     "setup_deadline","app_deadline","total_deadline","fixture_handoff","app_receipt","terminal_proof","terminal_timing","fixture_terminal_before_handoff","guest_fixture_rejected"}
            need(type(diag) is dict and set(diag)==set(flags)|{"guest_hold","hold","stock_phases","fixture_phases","state_samples","first_host_ms"} and
                 all(type(diag[k]) is bool for k in flags) and diag["hold"] in labels and
                 diag["guest_hold"] in (None,"seed","role","bootstrap","producer")
                 and type(diag["stock_phases"]) is list and type(diag["fixture_phases"]) is list
                 and diag["stock_phases"]==sorted(set(diag["stock_phases"]))
                 and diag["fixture_phases"]==sorted(set(diag["fixture_phases"]))
                 and set(diag["stock_phases"])<={k for k,_ in adapter.STOCK_LINES}
                 and set(diag["fixture_phases"])<=set(adapter.GUEST_PROGRESS)
                 and type(diag["state_samples"]) is list and len(diag["state_samples"])<=5
                 and all(adapter.path_report(x)==x for x in diag["state_samples"])
                 and [x["sample"] for x in diag["state_samples"]]==sorted({x["sample"] for x in diag["state_samples"]})
                 and type(diag["first_host_ms"]) is dict
                 and set(diag["first_host_ms"]) <= set(diag["fixture_phases"])|{"probe_"+str(x["sample"]) for x in diag["state_samples"]}
                 and all(type(x)is int and 0<=x<=620000 for x in diag["first_host_ms"].values()))
            print("STAGE4_COLD_TERMINAL_FLAGS:"+canon(dict(diag,boot=len(got))).decode("ascii").strip(),
                  flush=True)
        return ans
    g=m.MediaGraph.__new__(m.MediaGraph)
    pins=(base.sha256,None,assets["engine.ext4"]["sha256"],
          assets["seed1.iso"]["sha256"],assets["seed2.iso"]["sha256"])
    stage("cold_pair")
    g._open(guest,pins,challenges,m.BOUNDS)
    with contextlib.closing(g):
        stock_verified_in_graph(g,m,a,base)
        with os.fdopen(os.dup(g.fds[1]),"rb") as f:
            need(a.sha(f,time.monotonic()+12)==overlay)
        try:
            result=cv._pair(g,m,validator,observe,HERE/"terminal.py",MANIFEST,disk,launch,phase,deadline_ns)
        except cv.Hold as err:
            if str(err)=="STAGE4_PAIR_GLOBAL_BUDGET":
                stage("aggregate_budget_exhausted")
            raise
        need(result=="STAGE4_SYNTHETIC_DOCKER_WAL_PAIR_PASS" and len(got)==2)
        return result

def cli(args):
    deadline_ns=time.monotonic_ns()+PAIR_BODY_NS
    def interrupted(*_):
        raise Hold("STAGE4_COLD_INTERRUPTED")
    try:
        need(len(args)==2 and args[0]=="--one-authorized-disposable-cold-pair")
        signal.signal(signal.SIGTERM,interrupted)
        signal.signal(signal.SIGINT,interrupted)
        os.umask(0o077)
        stage("event");event()
        root=Path(args[1])
        need(root.name=="fixture" and root.parent.parent==Path("/tmp") and
             re.fullmatch(r"stage4-media-[A-Za-z0-9]{10}",root.parent.name))
        directory(root.parent)
        print(run_pair(root,deadline_ns),flush=True)
        return 0
    except (OSError,ValueError,TypeError,KeyError,AttributeError,IndexError,
            ImportError,RuntimeError,subprocess.SubprocessError,lzma.LZMAError):
        print("STAGE4_COLD_PAIR_HOLD",flush=True)
        return 75

if __name__=="__main__":
    sys.exit(cli(sys.argv[1:]))
