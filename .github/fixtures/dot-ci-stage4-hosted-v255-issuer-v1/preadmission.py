"""Read-only pre-admission census for one fixed transient supervisor.
No connected constructor, LoadUnit, spawn, reload or file changes."""
import ctypes as C
import hashlib
import os
import re
import stat

NAME=b"org.freedesktop.systemd1"; ROOT=b"/org/freedesktop/systemd1"; MGR=NAME+b".Manager"
PROPS=b"org.freedesktop.DBus.Properties"
UNIT=b"tarkovstatswebtrialcontroller.service"
EXE="/usr/local/libexec/tarkovstats/web-trial-supervisor"
LEAVES=("tarkovstatswebtrialcontroller.service","tarkovstatswebtrialcontroller.service.d",
        "tarkovstatswebtrialcontroller.service.wants","tarkovstatswebtrialcontroller.service.requires",
        "tarkovstatswebtrialcontroller.service.upholds","service.d")
ACTIVE=(b"sysinit.target",b"basic.target",b"system.slice")
SCOPE=set(ACTIVE)|{b"shutdown.target",UNIT}
PATHS={
 "/etc/systemd/system.control","/run/systemd/system.control","/run/systemd/transient",
 "/run/systemd/generator.early","/etc/systemd/system","/etc/systemd/system.attached",
 "/run/systemd/system","/run/systemd/system.attached","/run/systemd/generator",
 "/usr/local/lib/systemd/system","/usr/lib/systemd/system","/lib/systemd/system","/run/systemd/generator.late",
}
D=os.O_RDONLY|os.O_NOFOLLOW|os.O_DIRECTORY|os.O_CLOEXEC
F=os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK|os.O_CLOEXEC
P=C.c_void_p
HEX=re.compile("[a-f0-9]{64}\\Z")
class Err(C.Structure):
    _fields_=(("name",C.c_char_p),("message",C.c_char_p),("needs_free",C.c_int))
class Hold(ValueError):
    pass
def need(test):
    if not test:raise Hold("fixed_supervisor_preadmission_not_proven")
def trusted(st):
    return st.st_uid==st.st_gid==0 and not stat.S_IMODE(st.st_mode)&0o022
def info(f):
    q=os.fstat(f);return (q.st_dev,q.st_ino,q.st_mode,q.st_uid,q.st_gid)
def secure_dir(s):
    if s=="/lib/systemd/system":
        # Noble merged-/usr legacy alias only. Never resolve arbitrary symlinks.
        link=os.lstat("/lib")
        need(stat.S_ISLNK(link.st_mode) and link.st_uid==link.st_gid==0 and os.readlink("/lib")=="usr/lib")
        s="/usr/lib/systemd/system"
    top=os.open("/",D)
    try:
        need(trusted(os.fstat(top)))
        for k in s[1:].split("/"):
            need(k not in ("",".",".."))
            try:n=os.open(k,D,dir_fd=top)
            except FileNotFoundError:return None
            os.close(top);top=n
            need(trusted(os.fstat(top)))
        fd=top;top=None;return fd
    finally:
        if top is not None:os.close(top)
def paths(bus):
    a=bus.api;data=[]
    with bus.call(ROOT,PROPS,b"Get",MGR,b"UnitPath") as m:
        need(a.sd_bus_message_enter_container(m,b"v",b"as")>0 and a.sd_bus_message_enter_container(m,b"a",b"s")>0)
        while a.sd_bus_message_at_end(m,0)==0:
            s=bus.read(m,b"s")
            need(type(s)is bytes and 0<len(s)<=256 and len(data)<32)
            x=s.decode("ascii")
            need(x in PATHS and x not in data)
            data.append(x)
        need(a.sd_bus_message_at_end(m,0)>0 and a.sd_bus_message_exit_container(m)>=0 and
             a.sd_bus_message_at_end(m,0)>0 and a.sd_bus_message_exit_container(m)>=0 and a.sd_bus_message_at_end(m,1)>0)
    need("/run/systemd/transient" in data and "/etc/systemd/system" in data and "/usr/lib/systemd/system" in data)
    return tuple(data)
def no_jobs(bus):
    a=bus.api
    with bus.call(ROOT,MGR,b"ListJobs") as m:
        need(a.sd_bus_message_enter_container(m,b"a",b"(usssoo)")>0)
        if a.sd_bus_message_at_end(m,0)!=1:return False
        need(a.sd_bus_message_exit_container(m)>=0 and a.sd_bus_message_at_end(m,1)>0)
    return True
def object_path(bus,unit):
    """Only NoSuchUnit licenses an absent metadata name. No lazy LoadUnit."""
    need(unit in SCOPE)
    a=bus.api;buf=P();out=P();e=Err()
    get=a.sd_bus_call
    get.argtypes=(P,P,C.c_uint64,C.POINTER(Err),C.POINTER(P));get.restype=C.c_int
    free=a.sd_bus_error_free
    free.argtypes=(C.POINTER(Err),);free.restype=None
    try:
        s=C.c_char_p(unit)
        need(a.sd_bus_message_new_method_call(bus.b,C.byref(buf),NAME,ROOT,MGR,b"GetUnit")>=0 and buf and
             a.sd_bus_message_append_basic(buf,b"s",C.cast(s,P))>=0 and a.sd_bus_message_set_auto_start(buf,0)>=0 and
             a.sd_bus_message_set_allow_interactive_authorization(buf,0)>=0)
        z=get(bus.b,buf,3_000_000,C.byref(e),C.byref(out))
        if z<0:
            need(e.name==b"org.freedesktop.systemd1.NoSuchUnit" and not out)
            return None
        need(out and not e.name)
        p=bus.read(out,b"o")
        need(type(p)is bytes and re.fullmatch(rb"/org/freedesktop/systemd1/unit/[A-Za-z0-9_]{1,256}",p) and
             a.sd_bus_message_at_end(out,1)>0 and bus.prop(p,b"Unit",b"Id",b"s")==unit)
        return p
    finally:
        free(C.byref(e))
        if out:a.sd_bus_message_unref(out)
        if buf:a.sd_bus_message_unref(buf)
        # Keep the previously reviewed Bus ABI usable for later property reads.
        get.argtypes=(P,P,C.c_uint64,P,C.POINTER(P))
def active(bus,unit):
    need(unit in SCOPE-{UNIT})
    p=object_path(bus,unit)
    if p is None:
        need(unit==b"shutdown.target")
        return False
    rd=lambda k,s:bus.prop(p,b"Unit",k,s)
    need(rd(b"Id",b"s")==unit and rd(b"LoadState",b"s")==b"loaded" and rd(b"NeedDaemonReload",b"b")==0 and rd(b"Job",b"(uo)")== (0,b"/"))
    a=rd(b"ActiveState",b"s");q=rd(b"SubState",b"s")
    need(rd(b"ActiveState",b"s")==a)
    if unit==b"shutdown.target":
        need((a,q)==(b"inactive",b"dead"))
        return False
    return (a,q) in ((b"active",b"active"),(b"active",b"running"))
def exec_pin(controller):
    need(type(controller)is str and HEX.fullmatch(controller) and int(controller,16)>0)
    d=secure_dir("/usr/local/libexec/tarkovstats")
    need(type(d)is int)
    try:
        f=os.open(EXE.rsplit("/",1)[1],F,dir_fd=d)
        try:
            a=os.fstat(f)
            need(trusted(a) and stat.S_ISREG(a.st_mode) and a.st_nlink==1 and stat.S_IMODE(a.st_mode)==0o500 and 0<a.st_size<=131072)
            with os.fdopen(f,"rb",closefd=False) as t:b=t.read(131073)
            z=os.fstat(f);p=os.stat(EXE.rsplit("/",1)[1],dir_fd=d,follow_symlinks=False)
            need(len(b)==a.st_size==z.st_size and (z.st_dev,z.st_ino,z.st_ctime_ns)==(a.st_dev,a.st_ino,a.st_ctime_ns)==
                 (p.st_dev,p.st_ino,p.st_ctime_ns) and hashlib.sha256(b).hexdigest()==controller)
            at=secure_dir("/usr/local/libexec/tarkovstats")
            need(type(at)is int)
            try:need(info(at)==info(d))
            finally:os.close(at)
            return EXE,controller,"0:0",True
        finally:os.close(f)
    finally:os.close(d)
def leaves(paths_read):
    data=[]
    for p in paths_read:
        fd=secure_dir(p)
        if fd is None:
            again=secure_dir(p)
            if again is not None:
                os.close(again);raise Hold("unit_search_directory_changed_while_inspecting")
        else:
            try:
                for n in LEAVES:
                    try:os.stat(n,dir_fd=fd,follow_symlinks=False)
                    except FileNotFoundError:continue
                    raise Hold("occupied_literal_supervisor_name_or_type_dropin")
                again=secure_dir(p)
                need(type(again)is int)
                try:need(info(again)==info(fd))
                finally:os.close(again)
            finally:os.close(fd)
        data.append((p,tuple((n,True) for n in LEAVES)))
    return tuple(data)
def snapshot(bus,controller):
    initial=paths(bus)
    need(object_path(bus,UNIT) is None and no_jobs(bus) is True and
         all(active(bus,x) is True for x in ACTIVE) and active(bus,b"shutdown.target") is False)
    p=exec_pin(controller);a=leaves(initial)
    need(paths(bus)==initial and object_path(bus,UNIT) is None and no_jobs(bus) is True)
    return dict(name=UNIT.decode("ascii"),managerNoSuchUnit=True,jobs=(),paths=initial,absent=a,exe=p,fixedDependencies=True)
