"""Receiver-owned local activation proof for one exact supervised web trial.
Offline component: no manager calls, command, SSH, worker launch or plant I/O.
Caller supplies prior independently authorized window, fixed anchored dir_fd
and current real manager/job/actor samples. No authority from active alone."""
import ctypes
import hashlib
import json
import os
import re
import stat

REQUEST="3768ffa55c6415dedf472c09bf64cc59c7f7e3249a99a5d93b15b00cc1509783"
H=re.compile("[a-f0-9]{64}\\Z")
A=re.compile("[a-f0-9]{32}\\Z")
B=re.compile("[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}\\Z")
COUNT=4096
READ=os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC
NAMES=("attempt.json","activation.json","consumed.json")
S=10**9
class Hold(ValueError):
    pass
def need(test,tag):
    if not test:raise Hold(tag)
def hx(x,p=H):
    return type(x)is str and bool(p.fullmatch(x)) and int(x.replace("-",""),16)>0
def canon(x):
    return (json.dumps(x,ensure_ascii=True,sort_keys=True,separators=(",",":"),allow_nan=False)+"\n").encode()
def digest(x):
    return hashlib.sha256(canon(x)).hexdigest()
def model(raw):
    need(type(raw)is bytes and 0<len(raw)<=8192 and hashlib.sha256(raw).hexdigest()==REQUEST,"fixed_transient_request_model")
    n={"__name__":"fixed_supervisor_request_model"};exec(compile(raw,"fixed_supervisor_request_model","exec"),n)
    return n
def anchor(fd,check):
    p=os.fstat(fd)
    need(type(fd)is int and stat.S_ISDIR(p.st_mode) and p.st_uid==p.st_gid==0 and stat.S_IMODE(p.st_mode)==0o700 and
         callable(check) and check(fd,(p.st_dev,p.st_ino)) is True,"same_held_root_supervisor_directory")
    return p.st_dev,p.st_ino
def identity(z):
    return (z.st_dev,z.st_ino,z.st_size,z.st_ctime_ns)
def get(fd,name,check,sync=False):
    need(name in NAMES and type(sync)is bool,"fixed_supervisor_record_name")
    a=anchor(fd,check)
    try:f=os.open(name,READ,dir_fd=fd)
    except FileNotFoundError:
        need(anchor(fd,check)==a,"supervisor_directory_changed")
        return None
    try:
        p=os.fstat(f)
        need(stat.S_ISREG(p.st_mode) and p.st_uid==p.st_gid==0 and p.st_nlink==1 and
             stat.S_IMODE(p.st_mode)==0o400 and 0<p.st_size<=COUNT,"protected_supervisor_record")
        with os.fdopen(f,"rb",closefd=False) as t:b=t.read(COUNT+1)
        need(len(b)==p.st_size,"exact_supervisor_record_length")
        q=json.loads(b);need(type(q)is dict and canon(q)==b,"canonical_supervisor_record")
        if sync:
            # Receiver's own durability barrier closes visibility after rename
            # but before publisher (possibly interrupted SSH) fsyncs parent.
            os.fsync(f);os.fsync(fd)
        need(identity(p)==identity(os.fstat(f))==identity(os.stat(name,dir_fd=fd,follow_symlinks=False)) and
             anchor(fd,check)==a,"same_complete_supervisor_record")
        return q
    finally:os.close(f)
def put(fd,name,q,check):
    need(name in NAMES and type(q)is dict,"fixed_supervisor_record")
    a=anchor(fd,check);value=canon(q)
    need(0<len(value)<=COUNT and get(fd,name,check) is None,"single_no_replace_supervisor_record")
    pending="."+name+".pending"
    f=os.open(pending,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW|os.O_CLOEXEC,0o400,dir_fd=fd)
    try:
        os.fchmod(f,0o400)
        with os.fdopen(f,"wb",closefd=False) as t:
            need(t.write(value)==len(value),"exact_supervisor_frame_write")
            t.flush();os.fsync(t.fileno())
        p=os.fstat(f)
        need(stat.S_ISREG(p.st_mode) and p.st_uid==p.st_gid==0 and p.st_nlink==1 and stat.S_IMODE(p.st_mode)==0o400 and
             p.st_size==len(value) and identity(p)==identity(os.stat(pending,dir_fd=fd,follow_symlinks=False)) and
             anchor(fd,check)==a,"anchored_pending_supervisor_record")
        libc=ctypes.CDLL(None,use_errno=True)
        rename=libc.renameat2
        rename.argtypes=(ctypes.c_int,ctypes.c_char_p,ctypes.c_int,ctypes.c_char_p,ctypes.c_uint);rename.restype=ctypes.c_int
        if rename(fd,pending.encode(),fd,name.encode(),1)!=0:raise OSError(ctypes.get_errno(),"fixed_record_no_replace")
        os.fsync(fd)
        need(get(fd,name,check)==q and anchor(fd,check)==a,"published_supervisor_record_readback")
        return True
    finally:os.close(f)
def window(permit,boot,controller,clock,authorize):
    need(type(permit)is dict and permit.get("scope")=="one-web-memory-test-always-return/v1" and
         permit.get("returnMode")=="always-original" and hx(boot,B) and boot==permit.get("boot") and
         all(hx(x) for x in (controller,permit.get("window"),permit.get("plan"),permit.get("review"))) and
         type(permit.get("notBefore"))is type(permit.get("notAfter"))is int and
         0<permit["notBefore"]<=clock()<permit["notAfter"]<=permit["notBefore"]+900*S and
         authorize(permit) is True,"existing_exact_window_authority")
def reserve(fd,permit,*,boot,nonce,controller,clock,authorize,check):
    """Must succeed before the issuer may send the one separately allowed
    StartTransientUnit. Failure/ambiguity is never authority to try again."""
    window(permit,boot,controller,clock,authorize)
    n=clock()
    need(hx(nonce,A) and n+18*S<permit["notAfter"] and all(get(fd,k,check) is None for k in NAMES),
         "single_unused_supervisor_window")
    q=dict(scope="fixed_controller_attempt_v1",boot=boot,window=permit["window"],plan=permit["plan"],permit=digest(permit),
           controller=controller,nonce=nonce,created=n,until=n+18*S)
    need(put(fd,NAMES[0],q,check) is True and clock()<q["until"] and authorize(permit) is True,"one_durable_reservation_before_pid1")
    return q
def attempt(fd,permit,boot,controller,clock,authorize,check):
    window(permit,boot,controller,clock,authorize)
    q=get(fd,NAMES[0],check,True)
    fields=("scope","boot","window","plan","permit","controller","nonce","created","until")
    need(type(q)is dict and set(q)==set(fields) and tuple(q[k] for k in fields[:6])==
         ("fixed_controller_attempt_v1",boot,permit["window"],permit["plan"],digest(permit),controller) and
         hx(q["nonce"],A) and type(q["created"])is type(q["until"])is int and
         permit["notBefore"]<=q["created"]<=clock()<q["until"]==q["created"]+18*S<permit["notAfter"],
         "same_current_durable_attempt")
    return q
def activate(fd,permit,*,boot,controller,req_source,done,observe,clock,authorize,check):
    """Issuer after one exact JobRemoved(done), not script success or a bare
    async StartTransientUnit reply. Reads every typed field in the sample."""
    q=attempt(fd,permit,boot,controller,clock,authorize,check)
    m=model(req_source)
    fields=("unit","jobPath","jobId","result","invocation","pid","birth")
    need(type(done)is dict and set(done)==set(fields) and done["unit"]==m["UNIT"] and done["result"]=="done" and
         hx(done["invocation"],A) and type(done["pid"])is type(done["birth"])is int and done["pid"]>1 and done["birth"]>0,
         "actual_exact_controller_job_complete")
    def sample():
        s=observe()
        need(type(s)is dict and set(s)=={"properties","birth","sameRetainedUnit","jobQueuesEmpty"} and
             type(s["birth"])is int and s["birth"]==done["birth"] and s["sameRetainedUnit"] is s["jobQueuesEmpty"] is True and
             m["activated"](sample=s["properties"],job_path=done["jobPath"],job_id=done["jobId"],invocation=done["invocation"],
                   manager_pid=done["pid"],controller_sha=controller) is True,"same_fixed_running_controller_and_exact_completed_job")
        return s
    need(get(fd,NAMES[1],check) is None and get(fd,NAMES[2],check) is None and sample()==sample() and
         attempt(fd,permit,boot,controller,clock,authorize,check)==q,"no_activation_drift")
    p=dict(scope="fixed_confirmed_controller_activation_v1",attempt=digest(q),boot=boot,window=q["window"],nonce=q["nonce"],
             controller=controller,job=done["jobPath"],jobId=done["jobId"],invocation=done["invocation"],pid=done["pid"],birth=done["birth"],
             until=q["until"],permit=q["permit"])
    need(put(fd,NAMES[1],p,check) is True and clock()<q["until"],"after_publish_observe_do_not_replay")
    return p
def take(fd,permit,*,boot,controller,req_source,own,observe,clock,authorize,check):
    """Receiver runs before holding the workload leases. None means WAIT for
    exact activation until the original bounded deadline; never a launch."""
    q=attempt(fd,permit,boot,controller,clock,authorize,check)
    need(get(fd,NAMES[2],check) is None,"original_supervisor_ticket_already_consumed")
    m=model(req_source)
    p=get(fd,NAMES[1],check,True)
    if p is None:return None
    need(type(p)is dict and set(p)==set("scope attempt boot window nonce controller job jobId invocation pid birth until permit".split()) and
         (p["scope"],p["attempt"],p["boot"],p["window"],p["nonce"],p["controller"],p["until"],p["permit"])==
         ("fixed_confirmed_controller_activation_v1",digest(q),boot,q["window"],q["nonce"],controller,q["until"],q["permit"]) and
         hx(p["invocation"],A) and type(p["pid"])is type(p["birth"])is int and p["pid"]==os.getpid() and p["pid"]>1 and p["birth"]>0 and
         type(p["jobId"])is int and 0<p["jobId"]<2**32 and p["job"]=="/org/freedesktop/systemd1/job/"+str(p["jobId"]),
         "sole_receiver_and_same_verified_job_ticket")
    def live():
        z=own();y=observe()
        need(type(z)is tuple and z==(p["pid"],p["birth"],p["invocation"]) and type(z[0])is type(z[1])is int and
             type(y)is dict and set(y)==set("unit active sub invocation pid birth cgroup noJob effectiveGraph controller".split()) and
             y==dict(unit=m["UNIT"],active="active",sub="running",invocation=p["invocation"],pid=p["pid"],birth=p["birth"],
                cgroup="/system.slice/"+m["UNIT"],noJob=True,effectiveGraph=True,controller=controller) and
             type(y["pid"])is type(y["birth"])is int and y["noJob"] is y["effectiveGraph"] is True and
             attempt(fd,permit,boot,controller,clock,authorize,check)==q and get(fd,NAMES[1],check,True)==p,
             "same_receiver_manager_graph_and_authorized_current_ticket")
        return z,y
    before=live()
    need(live()==before and get(fd,NAMES[2],check) is None,"only_same_unconsumed_supervisor_actor")
    used=dict(scope="fixed_local_supervisor_consumed_v1",activation=digest(p),pid=p["pid"],birth=p["birth"],permit=p["permit"])
    need(put(fd,NAMES[2],used,check) is True and get(fd,NAMES[2],check,True)==used and live()==before,
         "supervisor_consume_ambiguous_never_repeat")
    return {"scope":"verified_local_supervisor_activation_only","boot":boot,"window":q["window"],"consumed":digest(used),
            "siteTouched":False,"scannerAuthorized":False,"controllerIndependentOfIssuingSession":None}
