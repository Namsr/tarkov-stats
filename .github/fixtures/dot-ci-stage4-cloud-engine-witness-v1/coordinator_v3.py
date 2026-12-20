"""Private host coordinator source. No CLI; do not invoke with unqualified media.
Mock tests pass a private Python child and exact serial transcript, not QEMU."""
import base64, contextlib, hashlib, os, stat, subprocess, sys, time, types
from pathlib import Path

PINS={
    "adapter_v4":"9f53a5408906f8310dc085760fff5d892e785ad6ac24fcef6674d97690b2a850",
    "media_v4":"a5846b48637f5e27508691d927c6746766bd5b5611fb08f957013b8291f85715",
    "validator_wal_v2":"6977c1cddce0fa8dd3f9cec4715e7455e4b02e1db90213ce822f30a6829233ad",
}
TERMINAL_PIN="6c471cb996804e98fa643b217e51cd61c459abe581885365f2ac927ad3173d5f"
BOOT_NS=315_000_000_000
READY_NS=240_000_000_000
SHUTDOWN_NS=65_000_000_000

class Hold(ValueError): pass
def need(test):
    if not test: raise Hold("STAGE4_PAIR_HOLD")

def load(path,name,sha):
    fd=os.open(path,os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC|os.O_RDONLY)
    with os.fdopen(fd,"rb") as f:
        s=os.fstat(f.fileno())
        need(stat.S_ISREG(s.st_mode) and s.st_nlink==1 and s.st_uid==os.geteuid()
             and not s.st_mode&0o022 and 0<s.st_size<=16384)
        body=f.read(16385)
        need(len(body)==s.st_size and hashlib.sha256(body).hexdigest()==sha)
    n=types.ModuleType(name)
    sys.modules[name]=n
    try: exec(compile(body,"<exact-private-component>","exec"),n.__dict__)
    except BaseException:
        sys.modules.pop(name,None);raise
    return n

def witness(proof,ch,p,media):
    need(type(proof)is dict and proof.get("tag")=="STAGE4_HOST_TERMINAL_PASS"
         and proof.get("result")=="PASS" and proof.get("hold") is None)
    a=proof["relative_monotonic_ns"]
    need(type(a)is dict and set(a)=={"ready","kernel_powerdown","qmp_shutdown","process_exit"}
         and all(type(x)is int and 0<=x<BOOT_NS for x in a.values())
         and a["ready"]<=min(a["qmp_shutdown"],a["kernel_powerdown"])
         and max(a["qmp_shutdown"],a["kernel_powerdown"])<=a["process_exit"]
         and a["ready"]<READY_NS and a["process_exit"]-a["ready"]<SHUTDOWN_NS
         and proof["challenge"]==ch and proof["observer_peer_pid"]==p.pid
         and type(proof["child_returncode"]) is int and proof["child_returncode"]==p.poll()==0
         and proof["streams_closed"] is True)
    b=proof["private_receipt_bytes"]
    need(type(b) is bytes and 0<len(b)<=2048)
    terminal=media.TerminalObservation(proof["observer_peer_pid"],proof["child_returncode"],
        "qmp_shutdown" in a,"kernel_powerdown" in a,proof["streams_closed"],proof["hold"] is not None,ch)
    return "STAGE4_ROLE_RECEIPT:"+ch+":"+base64.b64encode(b).decode("ascii"),terminal

def _launch(plan):
    return subprocess.Popen(plan.argv,cwd=plan.cwd,pass_fds=plan.fds,stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,umask=0o077,start_new_session=True,
        env={"LANG":"C","PATH":"/usr/bin:/bin","TZ":"UTC"})

def _pair(graph,media,validator,observe,terminal_path,manifest,disk,launch):
    limit=time.monotonic_ns()+2*BOOT_NS
    ch1,ch2=graph.challenge
    need(ch1!=ch2 and all(validator.pin(x) for x in (manifest,disk,ch1,ch2)))

    def one(plan,budget,ch):
        t=time.monotonic_ns()
        available=min(budget,limit-t)
        need(available>SHUTDOWN_NS)
        cleanup=False
        p=launch(plan)
        try:
            if plan.ordinal==1: graph.bind_first_child(p)
            a=observe(p,plan.qmp,terminal_path,ch,min(READY_NS,available-SHUTDOWN_NS),
                      SHUTDOWN_NS,available,t,lambda:cleanup,require_receipt=True)
            result=witness(a,ch,p,media)
            need(time.monotonic_ns()<min(limit,t+available))
            return result
        finally:
            # There is no QMP mutation or recovery-triggered PASS. Local Popen
            # cleanup concerns only this disposable process, before any second.
            if p.poll() is None:
                cleanup=True
                p.kill()
                p.wait(timeout=2)
            if p.stdout is not None:p.stdout.close()

    line1,term1=one(graph.first(),BOOT_NS,ch1)
    validator.parse_line(line1,1,ch1,manifest,disk)
    need(time.monotonic_ns()<limit)
    line2,_=one(graph.second(term1),BOOT_NS,ch2)
    validator.validate_lines(line1,line2,manifest,disk,ch1,ch2)
    need(time.monotonic_ns()<limit)
    return "STAGE4_SYNTHETIC_DOCKER_WAL_PAIR_PASS"

def run_frozen_pair(private_dir,terminal_path,*,engine_sha,seeds_sha,challenges,manifest,disk):
    """Only for a separately authorized disposable runner after verified media."""
    try:
        # Adapter independently pins this exact terminal source on both boots.
        need(PINS and Path(terminal_path).is_absolute())
        root=Path(__file__).parent
        m={s:load(root/(s+".py"),s,sha) for s,sha in PINS.items()}
        need(m["adapter_v4"].TERMINAL_SHA==TERMINAL_PIN)
        with contextlib.closing(m["media_v4"].MediaGraph(private_dir,engine_sha=engine_sha,
            seeds_sha=seeds_sha,challenges=challenges)) as graph:
            return _pair(graph,m["media_v4"],m["validator_wal_v2"],m["adapter_v4"].observe,
                         terminal_path,manifest,disk,_launch)
    except (OSError,ValueError,TypeError,IndexError,KeyError,AttributeError,OverflowError,
            RecursionError,subprocess.SubprocessError):
        return "STAGE4_SYNTHETIC_DOCKER_WAL_PAIR_HOLD"
