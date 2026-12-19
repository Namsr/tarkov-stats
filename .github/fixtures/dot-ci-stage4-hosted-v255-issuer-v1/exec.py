"""Offline-only projection of a retained exact web stop adapter."""
import hashlib
from contextlib import contextmanager

UNIT=b"tarkovstats-native-runtime@rust-site.service"
PROPS=b"org.freedesktop.DBus.Properties"
SERVICE=b"org.freedesktop.systemd1.Service"
FIELDS=("ExecStartEx","ExecStopEx","ExecConditionEx","ExecStartPreEx","ExecStartPostEx","ExecStopPostEx")
ROW=b"sasasttttuii"
TYPE=b"a("+ROW+b")"
SHAPE="6bf22cbf6b2094cb9c1079abf898bf83a2d02bdd1ba79872e87eab2d84b87d56"

class Hold(ValueError): pass

def need(ok):
 if not ok: raise Hold("typed_retained_web_stop_exec")

def decode(bus,m,rows):
 a=bus.api
 def enter(k,s): need(a.sd_bus_message_enter_container(m,k,s)>0)
 def end(k=0): return a.sd_bus_message_at_end(m,k)
 def leave():
  need(end()==1)
  need(a.sd_bus_message_exit_container(m)>=0)
 def string(cap):
  raw=bus.read(m,b"s")
  need(type(raw)is bytes and len(raw)<=cap)
  try: return raw.decode("utf-8","strict")
  except UnicodeError: raise Hold("typed_retained_web_stop_exec") from None
 def array(cap,nbytes):
  enter(b"a",b"s")
  out=[]
  while end()==0:
   need(len(out)<cap)
   out.append(string(nbytes))
  leave()
  return out
 need(rows in (0,1))
 enter(b"v",TYPE);enter(b"a",b"("+ROW+b")")
 data=[]
 for _ in range(rows):
  enter(b"r",ROW)
  row=[string(4096),array(32,4096),array(16,128)]
  row.extend(bus.read(m,bytes((k,))) for k in b"ttttuii")
  leave();data.append(row)
 leave();leave()
 need(end(1)==1)
 return {"type":TYPE.decode("ascii"),"data":data}

def retained_sample(bus,path,actor,wrapper75):
 need(type(actor)is bytes and len(actor)==16 and any(actor))
 def u(n,s):return bus.prop(path,b"Unit",n,s)
 def v(n,s):return bus.prop(path,b"Service",n,s)
 def sample():
  inv=u(b"InvocationID",b"ay")
  need(u(b"Id",b"s")==UNIT and u(b"LoadState",b"s")==b"loaded" and u(b"NeedDaemonReload",b"b")==0 and
       inv in (actor,b"",bytes(16)) and v(b"ControlPID",b"u")==0 and
       v(b"MainPID",b"u")==0 and u(b"Job",b"(uo)")== (0,b"/"))
  z=(u(b"ActiveState",b"s"),u(b"SubState",b"s"),v(b"Result",b"s"))
  need(z in ((b"inactive",b"dead",b"success"),(b"failed",b"failed",b"exit-code")))
  need(type(wrapper75)is bool and wrapper75==(z[0]==b"failed"))
  if wrapper75:need(v(b"ExecMainCode",b"i")==1 and v(b"ExecMainStatus",b"i")==75)
  return z,inv
 before=sample()
 props={}
 for f in FIELDS:
  with bus.call(path,PROPS,b"Get",SERVICE,f.encode("ascii")) as m:
   props[f]=decode(bus,m,int(f in FIELDS[:2]))
 need(sample()==before)
 return dict(zip(("ActiveState","SubState","Result"),(x.decode("ascii") for x in before[0])),
             Id=UNIT.decode("ascii"),MainPID=0,Job=(0,"/"),Exec=props)

def project(raw):
 """Unbound source transformer. Existing actuator bytes are inputs only."""
 need(hashlib.sha256(raw).hexdigest()=="e56639e8757531f22ab4bba9a3ee26822638780f5a2b9e639149e9bb226dfcc5")
 s=raw.decode("ascii")
 def replace(a,b):
  nonlocal s
  need(s.count(a)==1);s=s.replace(a,b)
 replace("self.raw=exact_Bus();self.path=None","self.raw=exact_Bus();self.path=None;self.stop_done=None")
 replace("  return self.raw.wait(job,id,end)","  result=self.raw.wait(job,id,end)\n  if self.member==b'StopUnit' and result==b'done':self.stop_done=(job,id)\n  return result")
 replace("*,whenAccepted=None):","*,whenAccepted=None,terminalReadback=None):")
 anchor=" def new_bus():return Closed(cls,name)"
 replace(anchor,""" need(terminalReadback is None or (name=="stop_candidate_once" and callable(terminalReadback)),"terminal_callback_scope")
 closed=[]
 def new_bus():
  b=Closed(cls,name);closed.append(b);return b
 def scoped_readback(action,old,receipt):
  if terminalReadback is None:return readback(action,old,receipt)
  need(action=="stop_candidate_once","terminal_callback_scope")
  b,=closed
  need(b.stop_done==(receipt["jobPath"].encode("ascii"),receipt["jobId"]) and receipt["managerJobDone"] is True,
       "same_retained_stop_done")
  actor=bytes.fromhex(receipt["invocation"])
  active=True
  def unit_sample(unit):
   need(active and unit==UNIT.decode("ascii"),"only_retained_callback")
   return retained_sample(b.raw,b.path,actor,receipt["managedStopWrapperExit75"])
  try:return terminalReadback(action,old,receipt,unit_sample)
  finally:active=False""")
 replace("readback=readback,whenAccepted=whenAccepted)","readback=scoped_readback,whenAccepted=whenAccepted)")
 compile(s,"offline_held_exec_projection","exec")
 return s.encode("ascii")

def bind(reader_raw,reader_pin,adapter_raw):
 """Return bound projected namespace; expected reader digest is detached/trusted."""
 need(type(reader_pin)is str and len(reader_pin)==64 and type(reader_raw)is bytes and
      len(reader_raw)<=16384 and hashlib.sha256(reader_raw).hexdigest()==reader_pin)
 verified={"__name__":"verified_exact_typed_reader"}
 exec(compile(reader_raw,"verified_exact_typed_reader","exec"),verified)
 projected=verified["project"](adapter_raw)
 ns={"__name__":"bound_exact_web_adapter","retained_sample":verified["retained_sample"]}
 exec(compile(projected,"bound_exact_web_adapter","exec"),ns)
 return ns
