"""Marshal the one exact fixed v255 supervisor request without sending it.
No bus open, subscribe, write, dispatch, service/CLI, file or owner operation."""
import ctypes as C
import hashlib
from contextlib import contextmanager

P=C.c_void_p
DEST=b"org.freedesktop.systemd1"
PATH=b"/org/freedesktop/systemd1"
IFACE=DEST+b".Manager"
METHOD=b"StartTransientUnit"
MODEL="3768ffa55c6415dedf472c09bf64cc59c7f7e3249a99a5d93b15b00cc1509783"
class Hold(ValueError):
    pass
def need(test,tag):
    if not test:raise Hold(tag)
def load(raw):
    need(type(raw)is bytes and 0<len(raw)<=8192 and hashlib.sha256(raw).hexdigest()==MODEL,"exact_fixed_supervisor_request_model")
    n={"__name__":"fixed_supervisor_model"};exec(compile(raw,"fixed_supervisor_model","exec"),n)
    return n
def define(api):
    spec={
     "sd_bus_message_new_method_call":((P,C.POINTER(P),C.c_char_p,C.c_char_p,C.c_char_p,C.c_char_p),C.c_int),
     "sd_bus_message_append_basic":((P,C.c_char,P),C.c_int),
     "sd_bus_message_open_container":((P,C.c_char,C.c_char_p),C.c_int),
     "sd_bus_message_close_container":((P,),C.c_int),
     "sd_bus_message_get_signature":((P,C.c_int),C.c_char_p),
     "sd_bus_message_set_auto_start":((P,C.c_int),C.c_int),
     "sd_bus_message_set_allow_interactive_authorization":((P,C.c_int),C.c_int),
     "sd_bus_message_unref":((P,),P)
    }
    for k,(a,r) in spec.items():
        f=getattr(api,k);f.argtypes=a;f.restype=r
@contextmanager
def encode(api,bus,model_raw,controller,request):
    n=load(model_raw)
    need(type(request)is tuple and request==n["request"](controller) and
         n["SIGNATURE"]=="ssa(sv)a(sa(sv))" and n["METHOD"].encode()==METHOD,
         "only_one_approved_transient_wire_shape")
    define(api);m=P()
    def b(x):
        need(type(x)is str and 0<len(x)<=4096 and "\0" not in x,"known_transient_ascii")
        return x.encode("ascii")
    def basic(k,x):
        if k==b"s":
            q=C.c_char_p(b(x));v=C.cast(q,P)
        elif k==b"b":
            need(type(x)is bool,"typed_request_boolean")
            q=C.c_int(int(x));v=C.cast(C.byref(q),P)
        else:
            need(k==b"t" and type(x)is int and 0<x<2**64,"typed_request_microseconds")
            q=C.c_uint64(x);v=C.cast(C.byref(q),P)
        need(api.sd_bus_message_append_basic(m,k,v)>=0,"typed_request_basic_append")
    def op(k,s):
        need(api.sd_bus_message_open_container(m,k,s)>=0,"typed_request_container")
    def done():
        need(api.sd_bus_message_close_container(m)>=0,"typed_request_close_container")
    try:
        need(type(bus)is P and bus and api.sd_bus_message_new_method_call(bus,C.byref(m),DEST,PATH,IFACE,METHOD)>=0 and m,
             "could_not_marshal_fixed_supervisor")
        need(api.sd_bus_message_set_auto_start(m,0)>=0 and api.sd_bus_message_set_allow_interactive_authorization(m,0)>=0,
             "request_no_autostart_no_interactive_authorization")
        unit,mode,props,aux=request
        basic(b"s",unit);basic(b"s",mode)
        need(type(props)is tuple and type(aux)is tuple and aux==(),"no_auxiliary_services")
        op(b"a",b"(sv)")
        for field,sig,val in props:
            op(b"r",b"sv");basic(b"s",field);op(b"v",b(sig))
            if field=="ExecStart":
                need(sig=="a(sasb)" and val==((n["EXE"],(n["EXE"],),False),),"only_fixed_exec_image_and_argv0")
                (path,argv,ignore),=val
                op(b"a",b"(sasb)");op(b"r",b"sasb")
                basic(b"s",path)
                op(b"a",b"s")
                for arg in argv:basic(b"s",arg)
                done();basic(b"b",ignore)
                done();done()
            else:
                basic(b(sig),val)
            done();done()
        done()
        op(b"a",b"(sa(sv))");done()
        need(api.sd_bus_message_get_signature(m,1)==b"ssa(sv)a(sa(sv))","fixed_raw_manager_dbus_signature")
        yield m
    finally:
        if m:api.sd_bus_message_unref(m)
