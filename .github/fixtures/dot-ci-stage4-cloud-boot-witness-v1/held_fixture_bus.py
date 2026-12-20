"""Same D-Bus ref, enqueued job, and terminal witness for one exact child service."""
import ctypes as C
from contextlib import contextmanager
import re
import time

NAME=b"org.freedesktop.systemd1"
ROOT=b"/org/freedesktop/systemd1"
MANAGER=NAME+b".Manager"
PROPS=b"org.freedesktop.DBus.Properties"
P=C.c_void_p
CB=C.CFUNCTYPE(C.c_int,P,P,P)
ROLE=("player-index-sync","seasonal-index-sync","pve-index-sync","arena-index-sync",
      "profile-queue","leaderboard-materialize","publications")
LIMIT=(3600,3600,3600,3600,18000,10800,10800)

class WitnessHold(Exception):pass
class WriterFailed(WitnessHold):
 def __init__(self,witness):
  super().__init__("same job failed");self.witness=witness
def require(x):
 if not x:raise WitnessHold("typed manager result/refused")

class Bus:
 def __init__(self):
  self.api=C.CDLL("/usr/lib/x86_64-linux-gnu/libsystemd.so.0")
  spec={"sd_bus_new":([C.POINTER(P)],C.c_int),"sd_bus_set_address":([P,C.c_char_p],C.c_int),
   "sd_bus_set_bus_client":([P,C.c_int],C.c_int),"sd_bus_start":([P],C.c_int),
   "sd_bus_message_new_method_call":([P,C.POINTER(P),C.c_char_p,C.c_char_p,C.c_char_p,C.c_char_p],C.c_int),
   "sd_bus_message_append_basic":([P,C.c_char,P],C.c_int),
   "sd_bus_message_set_auto_start":([P,C.c_int],C.c_int),
   "sd_bus_message_set_allow_interactive_authorization":([P,C.c_int],C.c_int),
   "sd_bus_call":([P,P,C.c_uint64,P,C.POINTER(P)],C.c_int),
   "sd_bus_message_read_basic":([P,C.c_char,P],C.c_int),
   "sd_bus_message_read_array":([P,C.c_char,C.POINTER(P),C.POINTER(C.c_size_t)],C.c_int),
   "sd_bus_message_enter_container":([P,C.c_char,C.c_char_p],C.c_int),
   "sd_bus_message_exit_container":([P],C.c_int),
   "sd_bus_message_at_end":([P,C.c_int],C.c_int),
   "sd_bus_add_match":([P,C.POINTER(P),C.c_char_p,CB,P],C.c_int),
   "sd_bus_process":([P,C.POINTER(P)],C.c_int),"sd_bus_wait":([P,C.c_uint64],C.c_int),
   "sd_bus_message_unref":([P],P),"sd_bus_slot_unref":([P],P),"sd_bus_unref":([P],P)}
  for n,(a,r) in spec.items():
   f=getattr(self.api,n);f.argtypes=a;f.restype=r
  self.b=P();self.slot=P();self.events=[];self.bad=False
  try:
   require(self.api.sd_bus_new(C.byref(self.b))>=0 and self.b)
   require(self.api.sd_bus_set_address(self.b,b"unix:path=/run/dbus/system_bus_socket")>=0 and
           self.api.sd_bus_set_bus_client(self.b,1)>=0 and self.api.sd_bus_start(self.b)>=0)
  except BaseException:
   self.close();raise
 def close(self):
  if self.slot:self.api.sd_bus_slot_unref(self.slot);self.slot=P()
  if self.b:self.api.sd_bus_unref(self.b);self.b=P()
 @contextmanager
 def call(self,path,interface,member,*args):
  a=self.api; msg=P();out=P()
  try:
   require(a.sd_bus_message_new_method_call(self.b,C.byref(msg),NAME,path,interface,member)>=0)
   for s in args:
    x=C.c_char_p(s);require(a.sd_bus_message_append_basic(msg,b's',C.cast(x,P))>=0)
   require(a.sd_bus_message_set_auto_start(msg,0)>=0 and a.sd_bus_message_set_allow_interactive_authorization(msg,0)>=0)
   require(a.sd_bus_call(self.b,msg,3_000_000,None,C.byref(out))>=0 and out)
   yield out
  finally:
   if out:a.sd_bus_message_unref(out)
   if msg:a.sd_bus_message_unref(msg)
 def read(self,m,sig):
  t={b's':C.c_char_p,b'o':C.c_char_p,b'u':C.c_uint32,b'i':C.c_int32,b't':C.c_uint64,b'b':C.c_int}[sig]
  v=t();require(self.api.sd_bus_message_read_basic(m,sig,C.cast(C.byref(v),P))>0);return v.value
 def method(self,name,*arg,returns=None):
  with self.call(ROOT,MANAGER,name,*arg) as m:
   q=None if returns is None else self.read(m,returns)
   require(self.api.sd_bus_message_at_end(m,1)>0)
   return q
 def prop(self,path,group,field,sig):
  a=self.api
  with self.call(path,PROPS,b"Get",NAME+b"."+group,field) as m:
   require(a.sd_bus_message_enter_container(m,b'v',sig)>0)
   if sig==b"ay":
    arr=P();size=C.c_size_t()
    require(a.sd_bus_message_read_array(m,b'y',C.byref(arr),C.byref(size))>0 and size.value in (0,16))
    v=C.string_at(arr,size.value) if size.value else b""
   elif sig==b"(uo)":
    require(a.sd_bus_message_enter_container(m,b'r',b'uo')>0)
    v=(self.read(m,b'u'),self.read(m,b'o'))
    require(a.sd_bus_message_at_end(m,0)>0 and a.sd_bus_message_exit_container(m)>=0)
   else:v=self.read(m,sig)
   require(a.sd_bus_message_at_end(m,0)>0 and a.sd_bus_message_exit_container(m)>=0 and a.sd_bus_message_at_end(m,1)>0)
   return v
 def watch(self,unit):
  @CB
  def callback(m,userdata,error):
   try:
    id=self.read(m,b'u');path=self.read(m,b'o');name=self.read(m,b's');result=self.read(m,b's')
    require(self.api.sd_bus_message_at_end(m,1)>0)
    if name==unit:
     require(len(self.events)<8);self.events.append((id,path,result))
   except Exception:self.bad=True
   return 0
  self.callback=callback
  match=(b"type='signal',sender='org.freedesktop.systemd1',path='/org/freedesktop/systemd1',"
         b"interface='org.freedesktop.systemd1.Manager',member='JobRemoved'")
  require(self.api.sd_bus_add_match(self.b,C.byref(self.slot),match,self.callback,None)>=0)
  self.method(b"Subscribe")
 def wait(self,job,id,end):
  while time.monotonic_ns()<end:
   require(not self.bad)
   if self.events:
    require(len(self.events)==1 and self.events[0][:2]==(id,job))
    return self.events[0][2]
   n=self.api.sd_bus_process(self.b,None);require(n>=0)
   if n==0:
    require(self.api.sd_bus_wait(self.b,min(1_000_000,max(1,(end-time.monotonic_ns())//1000)))>=0)
  raise WitnessHold("same start job terminal was not observed")

def run_writer(role,prestart,deadline,*,bus_class=Bus,mono=time.monotonic_ns):
 """Only this named start. Failure/deadline never stops a unit or tries again."""
 require(role in ROLE and type(deadline)is int and deadline>0)
 unit=("tarkovstats-"+role+".service").encode()
 bus=bus_class();ref=False
 def unitprop(p,f,s):return bus.prop(p,b"Unit",f,s)
 def svcprop(p,f,s):return bus.prop(p,b"Service",f,s)
 try:
  bus.method(b"RefUnit",unit);ref=True
  path=bus.method(b"GetUnit",unit,returns=b"o")
  require(type(path)is bytes and path.startswith(ROOT+b"/unit/") and unitprop(path,b"Id",b"s")==unit)
  require(unitprop(path,b"LoadState",b"s")==b"loaded" and unitprop(path,b"NeedDaemonReload",b"b")==0 and
          unitprop(path,b"ActiveState",b"s") in (b"inactive",b"failed") and
          unitprop(path,b"Job",b"(uo)")== (0,b"/"))
  prev=unitprop(path,b"InvocationID",b"ay");old=svcprop(path,b"ExecMainStartTimestampMonotonic",b"t")
  require(svcprop(path,b"Type",b"s")==b"oneshot" and svcprop(path,b"RemainAfterExit",b"b")==0)
  bus.watch(unit)
  prestart()
  at=mono()
  require(at<deadline)
  job=bus.method(b"StartUnit",unit,b"fail",returns=b"o")
  require(type(job)is bytes and re.fullmatch(ROOT+rb"/job/[1-9][0-9]{0,12}",job))
  id=int(job.rsplit(b"/",1)[1])
  result=bus.wait(job,id,min(deadline,at+(LIMIT[ROLE.index(role)]+60)*1_000_000_000))
  ended=mono()
  invoke=unitprop(path,b"InvocationID",b"ay")
  started=svcprop(path,b"ExecMainStartTimestampMonotonic",b"t")
  stopped=svcprop(path,b"ExecMainExitTimestampMonotonic",b"t")
  state=unitprop(path,b"ActiveState",b"s");sub=unitprop(path,b"SubState",b"s")
  rr=svcprop(path,b"Result",b"s");code=svcprop(path,b"ExecMainCode",b"i");rc=svcprop(path,b"ExecMainStatus",b"i")
  require(len(invoke)==16 and any(invoke) and invoke!=prev and started>old and
          at//1000<=started<=stopped<=ended//1000 and unitprop(path,b"Job",b"(uo)")== (0,b"/"))
  receipt={"job":id,"invocation":invoke.hex(),"started":started,"ended":stopped}
  if result==b"failed" and state==b"failed" and sub==b"failed" and rr==b"exit-code" and code==1 and 0<rc<=255:
   raise WriterFailed({**receipt,"code":code,"status":rc})
  require(result==b"done" and state==b"inactive" and sub==b"dead" and rr==b"success" and code==1 and rc==0)
  return receipt
 finally:
  try:
   if ref:bus.method(b"UnrefUnit",unit)
  finally:bus.close()
