"""Narrow fixed signer-side transient handshake. Source-only, no entry
point. Do not bind outside a separately authorized local environment.
This source never touches the plant, never sends StartUnit, never restarts,
and never interprets a missing reply as grounds to retry."""
import ctypes as C
import hashlib
import os
import re
import stat
import time

S=10**9
P=C.c_void_p
UNIT=b"tarkovstatswebtrialcontroller.service"
OBJ=b"/org/freedesktop/systemd1/unit/tarkovstatswebtrialcontroller_2eservice"
PAT=re.compile(rb"/org/freedesktop/systemd1/job/([1-9][0-9]{0,9})\Z")
PIN={
 "request":"3768ffa55c6415dedf472c09bf64cc59c7f7e3249a99a5d93b15b00cc1509783",
 "wire":"5b63fd6cc844f684f635d6d47ad1ae7c08b0cb17d555a2b599a160146648bfba",
 "metadata":"41debe8176e51f3d8d5e36c42a93601a73ebeff90f69990b7a7c63c6cd49b8d1",
 "pre":"479ce5a9f9497497e5b957f648da0bf0e0d5c046a35b27c3cd5d8857db6e665f",
 "handshake":"433d068ac01f6306bb426d2cdd44912494bbe816ad715dd6505d39e5fd57bb1f",
 "bus":"e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23",
 "exec":"799102eaf903cb778570fe39a5f30f8965d66e49ca437b14394723182f88f153",
}
class Hold(ValueError):
    pass
def need(test,tag):
    if not test:raise Hold(tag)
def load(raw,k):
    need(k in PIN and type(raw)is bytes and 0<len(raw)<=16384 and hashlib.sha256(raw).hexdigest()==PIN[k],
         "complete_exact_local_supervisor_issuer")
    d={"__name__":"fixed_supervisor_issuer_"+k};exec(compile(raw,k,"exec"),d)
    return d
def proc(pid,leaf):
    need(type(pid)is int and 1<pid<2**31 and leaf in ("stat","cgroup"),"only_fixed_accepted_kernel_actor")
    path="/proc/"+str(pid)
    fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_DIRECTORY|os.O_CLOEXEC)
    try:
        g=os.fstat(fd)
        with os.fdopen(os.open(leaf,os.O_RDONLY|os.O_NOFOLLOW|os.O_CLOEXEC,dir_fd=fd),"rb") as f:
            p=os.fstat(f.fileno())
            need(stat.S_ISREG(p.st_mode) and p.st_uid==0,"kernel_actor_not_root")
            raw=f.read(4097)
        z=os.stat(path,follow_symlinks=False)
        need(0<len(raw)<=4096 and (g.st_dev,g.st_ino)==(z.st_dev,z.st_ino),"kernel_process_actor_replaced")
        return raw
    finally:os.close(fd)
def birth(pid):
    b=proc(pid,"stat")
    need(b.startswith((str(pid)+" (").encode("ascii")),"kernel_process_record_identity")
    q=b.rpartition(b") ")[2].split()
    need(len(q)>19 and q[19].isdigit() and 0<int(q[19])<2**63,"numeric_birth_witness_only")
    return int(q[19])
def one(source,fd,permit,*,boot,nonce,controller,authorize,check,approved,clock=time.monotonic_ns):
    """Approved callback must independently attest this exact release, unit
    and the distinct local-only launch in the bounded previously approved
    window. No old runner or A/B source can produce that authorization."""
    need(type(source)is dict and set(source)==set(PIN) and callable(approved),"only_fixed_typed_source_bundle")
    p={k:load(x,k) for k,x in source.items()}
    rq=p["request"]["request"](controller)
    need(approved(permit,rq) is True and authorize(permit) is True,"separate_exact_supervisor_launch_permission")
    w=p["handshake"]
    bus=p["bus"]["Bus"]()
    ref=False
    try:
        raw0=p["pre"]["snapshot"](bus,controller)
        def preflight():
            need(approved(permit,rq) is True and authorize(permit) is True,"same_independent_scope_at_dispatch")
            return p["pre"]["snapshot"](bus,controller)
        need(p["request"]["gate"](rq,controller_sha=controller,unit_paths=raw0["paths"],observe=preflight) is True,
             "same_pristine_named_transient_inputs")
        tokens=w["reserve"](fd,permit,boot=boot,nonce=nonce,controller=controller,clock=clock,authorize=authorize,check=check)
        deadline=tokens["until"]
        bus.watch(UNIT)
        need(preflight()==raw0 and clock()<deadline and w["attempt"](fd,permit,boot,controller,clock,authorize,check)==tokens,
             "same_reserved_current_scope_before_single_enqueue")
        # No retry or alternate command on negative/opaque acceptance.
        reply=P()
        try:
            with p["wire"]["encode"](bus.api,bus.b,source["request"],controller,rq) as msg:
                request_time=clock()
                need(request_time<deadline and approved(permit,rq) is True and authorize(permit) is True,
                     "too_late_for_single_transient_request")
                usec=min(3_000_000,max(1,(deadline-request_time)//1000))
                code=bus.api.sd_bus_call(bus.b,msg,usec,None,C.byref(reply))
                need(code>=0 and reply,"transient_reply_unknown_observe_no_replay")
                name=bus.read(reply,b"o")
                q=PAT.fullmatch(name) if type(name)is bytes else None
                need(q and 0<int(q[1])<2**32 and bus.api.sd_bus_message_at_end(reply,1)>0,
                     "one_positive_exact_transient_job_path")
                job=int(q[1])
        finally:
            if reply:bus.api.sd_bus_message_unref(reply)
        need(bus.wait(name,job,deadline)==b"done" and clock()<deadline,
             "matching_job_removed_done_required_no_replay")
        seen=clock()
        bus.method(b"RefUnit",UNIT);ref=True
        need(bus.method(b"GetUnit",UNIT,returns=b"o")==OBJ and clock()<deadline,
             "fixed_same_connection_unit_object_after_completed_job")
        def read():
            need(clock()<deadline and bus.method(b"GetUnit",UNIT,returns=b"o")==OBJ,"same_retained_local_supervisor")
            return p["metadata"]["observable"](bus,source["request"],source["exec"],controller,birth=birth,
                actual_cgroup=lambda pid:proc(pid,"cgroup"),dependency_active=lambda u:p["pre"]["active"](bus,u),
                queue_empty=lambda:p["pre"]["no_jobs"](bus),requested_us=request_time//1000,observed_us=seen//1000)
        x=read()
        def obs():
            y=read()
            need(y==x and y["effectiveGraph"] is y["retained"] is True and authorize(permit) is True and approved(permit,rq) is True,
                 "same_typed_supervisor_through_receiver_grant")
            row=dict(unit=UNIT.decode("ascii"),jobPath=name.decode("ascii"),jobId=job,result="done",invocation=x["invocation"],
                     pid=x["pid"],state="active",sub="running",dropIns=(),controller=controller,fixedGraph=True,effectiveRequest=y["effectiveRequest"])
            return dict(properties=row,birth=y["birth"],sameRetainedUnit=True,jobQueuesEmpty=p["pre"]["no_jobs"](bus))
        done=dict(unit=UNIT.decode("ascii"),jobPath=name.decode("ascii"),jobId=job,result="done",
                  invocation=x["invocation"],pid=x["pid"],birth=x["birth"])
        a=w["activate"](fd,permit,boot=boot,controller=controller,req_source=source["request"],done=done,observe=obs,
                        clock=clock,authorize=authorize,check=check)
        need(type(a)is dict and a["jobId"]==job and a["pid"]==done["pid"],"controller_activation_readback_unknown_no_replay")
        return {"scope":"typed_only_supervisor_receipt","jobId":job,"activation":w["digest"](a),"siteOperationConfirmed":False}
    finally:
        try:
            if ref:bus.method(b"UnrefUnit",UNIT)
        finally:bus.close()
