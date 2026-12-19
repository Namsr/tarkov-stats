"""Verify the effective fixed v255 supervisor, not copied requested props.
Read-only typed unit metadata. No unit Load/Start, subprocess or output."""
import hashlib

REQUEST="3768ffa55c6415dedf472c09bf64cc59c7f7e3249a99a5d93b15b00cc1509783"
EXEC="799102eaf903cb778570fe39a5f30f8965d66e49ca437b14394723182f88f153"
UNIT=b"tarkovstatswebtrialcontroller.service"
OBJ=b"/org/freedesktop/systemd1/unit/tarkovstatswebtrialcontroller_2eservice"
NAME=b"org.freedesktop.systemd1"
PROPS=b"org.freedesktop.DBus.Properties"
UNIT_KEYS={b"Description",b"DefaultDependencies"}
FIELDS="ExecConditionEx ExecStartPreEx ExecStartEx ExecStartPostEx ExecReloadEx ExecStopEx ExecStopPostEx".split()
CHECKS={
 b"After":{b"sysinit.target",b"basic.target",b"system.slice"},
 b"Requires":{b"sysinit.target",b"system.slice"},
 b"Before":{b"shutdown.target"},b"Conflicts":{b"shutdown.target"},
 b"Wants":set(),b"Requisite":set(),b"BindsTo":set(),b"PartOf":set(),b"Upholds":set(),
 b"OnFailure":set(),b"OnSuccess":set(),b"Triggers":set(),b"TriggeredBy":set(),b"ConflictedBy":set(),
 b"PropagatesStopTo":set(),b"StopPropagatedFrom":set(),b"DropInPaths":set(),
}
class Hold(ValueError):
    pass
def need(test):
    if not test:raise Hold("typed_effective_transient_supervisor_not_verified")
def load(raw,pin):
    need(type(raw)is bytes and 0<len(raw)<=16384 and hashlib.sha256(raw).hexdigest()==pin)
    n={"__name__":"fixed_supervisor_metadata"};exec(compile(raw,"fixed_supervisor_metadata","exec"),n)
    return n
def array(bus,p,g,k,length):
    a=bus.api;data=[]
    with bus.call(p,PROPS,b"Get",NAME+b"."+g,k) as m:
        need(a.sd_bus_message_enter_container(m,b"v",b"as")>0 and a.sd_bus_message_enter_container(m,b"a",b"s")>0)
        while a.sd_bus_message_at_end(m,0)==0:
            need(len(data)<length)
            q=bus.read(m,b"s")
            need(type(q)is bytes and 0<len(q)<=4096 and q not in data)
            data.append(q)
        need(a.sd_bus_message_at_end(m,0)>0 and a.sd_bus_message_exit_container(m)>=0 and
             a.sd_bus_message_at_end(m,0)>0 and a.sd_bus_message_exit_container(m)>=0 and a.sd_bus_message_at_end(m,1)>0)
    return tuple(data)
def observable(bus,model,exec_reader,controller,*,birth,actual_cgroup,dependency_active,queue_empty,requested_us,observed_us):
    """Call only with a live same-connection RefUnit, scoped to this fixed
    object. Actual active dependencies and jobs are verified via supplied
    no-autostart retained-property/manager readers, never inferred."""
    m=load(model,REQUEST);e=load(exec_reader,EXEC)
    req=m["request"](controller)
    need(type(requested_us)is type(observed_us)is int and 0<requested_us<=observed_us<=requested_us+18_000_000)
    u=lambda k,s:bus.prop(OBJ,b"Unit",k,s)
    v=lambda k,s:bus.prop(OBJ,b"Service",k,s)
    def typed(k,s,rd):
        q=rd(k,s)
        if s==b"s":need(type(q)is bytes and len(q)<=4096);return q.decode("ascii")
        if s==b"b":need(type(q)is int and q in (0,1));return q==1
        need(s in (b"t",b"u") and type(q)is int and 0<=q<2**64);return q
    def verify():
        need(u(b"Id",b"s")==UNIT and u(b"LoadState",b"s")==b"loaded" and u(b"Transient",b"b")==1 and
             u(b"NeedDaemonReload",b"b")==0 and u(b"ActiveState",b"s")==b"active" and
             u(b"SubState",b"s")==b"running" and u(b"Job",b"(uo)")== (0,b"/") and
             u(b"FragmentPath",b"s")==b"/run/systemd/transient/"+UNIT and v(b"NRestarts",b"u")==0 and
             v(b"ControlPID",b"u")==0 and v(b"ControlGroup",b"s")==b"/system.slice/"+UNIT and queue_empty() is True)
        got={}
        for k,w in CHECKS.items():
            q=array(bus,OBJ,b"Unit",k,16)
            need(set(q)==w)
        need(all(dependency_active(x) is True for x in (b"sysinit.target",b"basic.target",b"system.slice")) and
             dependency_active(b"shutdown.target") is False)
        for k,s,w in req[2]:
            if k=="ExecStart":continue
            kb=k.encode("ascii")
            q=typed(kb,s.encode("ascii"),u if kb in UNIT_KEYS else v)
            need(type(q)is type(w) and q==w)
            got[k]=q
        start=typed(b"ExecMainStartTimestampMonotonic",b"t",v)
        pid=typed(b"MainPID",b"u",v)
        inv=u(b"InvocationID",b"ay")
        need(pid>1 and requested_us<=start<=observed_us and type(inv)is bytes and len(inv)==16 and any(inv))
        seen=fixed_execs(e,bus,pid,start,requested_us)
        need(seen==((m["EXE"],(m["EXE"],),False),))
        got["ExecStart"]=seen
        a=birth(pid)
        need(type(a)is int and a>0 and actual_cgroup(pid)==b"0::/system.slice/"+UNIT+b"\n" and
             queue_empty() is True and birth(pid)==a and u(b"InvocationID",b"ay")==inv and v(b"MainPID",b"u")==pid)
        return dict(invocation=inv.hex(),pid=pid,birth=a,startUS=start,
                    effectiveRequest=(UNIT.decode("ascii"),"fail",tuple((k,s,got[k]) for k,s,_ in req[2]),()),
                    effectiveGraph=True,retained=True)
    after=verify()
    need(verify()==after)
    return after
def fixed_execs(e,bus,pid,started,requested_us):
    out=None
    for field in FIELDS:
        with bus.call(OBJ,PROPS,b"Get",NAME+b".Service",field.encode("ascii")) as z:
            p=e["decode"](bus,z,int(field=="ExecStartEx"))
            need(type(p)is dict and set(p)=={"type","data"} and p["type"]=="a(sasasttttuii)")
            d=p["data"]
            if field!="ExecStartEx":need(d==[]);continue
            need(type(d)is list and len(d)==1 and type(d[0])is list and len(d[0])==10)
            r=d[0]
            need(type(r[0])is str and type(r[1])is list and len(r[1])==1 and type(r[1][0])is str and r[2]==[] and
                 all(type(x)is int for x in r[3:]) and requested_us<=r[4]<=started and r[7]==pid and r[5]==r[6]==r[8]==r[9]==0)
            out=((r[0],tuple(r[1]),False),)
    need(out is not None)
    return out
