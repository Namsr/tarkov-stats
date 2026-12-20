"""One exact synthetic engine start on the trusted disposable guest bus."""
import time
def start(b,unit,check,deadline,mark=lambda _:None):
 ref=False
 try:
  b.method(b"RefUnit",unit);ref=True
  mark("engine_dbus_ref")
  path=b.method(b"GetUnit",unit,returns=b"o")
  if not isinstance(path,bytes) or not path.startswith(b"/org/freedesktop/systemd1/unit/"):raise ValueError("wrong unit")
  check(b,path)
  mark("engine_props_verified")
  b.watch(unit)
  mark("engine_watch_ready")
  if time.monotonic_ns()>=deadline:raise ValueError("deadline")
  job=b.method(b"StartUnit",unit,b"fail",returns=b"o")
  prefix=b"/org/freedesktop/systemd1/job/"
  if not isinstance(job,bytes) or not job.startswith(prefix) or not job[len(prefix):].isdigit() or len(job)>len(prefix)+12:raise ValueError("wrong job")
  mark("engine_job_enqueued")
  closed=b.wait(job,int(job[len(prefix):]),deadline)
  mark("engine_job_done" if closed==b"done" else "engine_job_other")
  if closed!=b"done" or time.monotonic_ns()>=deadline:raise ValueError("job hold")
  if b.prop(path,b"Unit",b"ActiveState",b"s")!=b"active":raise ValueError("not active")
 finally:
  try:
   if ref:b.method(b"UnrefUnit",unit)
  finally:b.close()
def compound(b,p,g,k,sig):
 a=b.api
 def enter(m,typ,contents):
  if a.sd_bus_message_enter_container(m,typ,contents)<=0:raise ValueError("signature")
 def leave(m):
  if a.sd_bus_message_at_end(m,0)<=0 or a.sd_bus_message_exit_container(m)<0:raise ValueError("trailing fields")
 def rows(m,contents,reader,limit):
  enter(m,b"a",contents);q=[]
  while a.sd_bus_message_at_end(m,0)==0:
   if len(q)>=limit:raise ValueError("array limit")
   q.append(reader(m))
  leave(m);return q
 def arrstr(m):return rows(m,b"s",lambda m:b.read(m,b"s").decode("ascii"),96)
 def execrow(m):
  enter(m,b"r",b"sasasttttuii")
  out=[b.read(m,b"s").decode("ascii"),arrstr(m),arrstr(m)]
  out += [b.read(m,bytes([x])) for x in b"ttttuii"]
  leave(m);return out
 def envrow(m):
  enter(m,b"r",b"sb");out=[b.read(m,b"s").decode("ascii"),bool(b.read(m,b"b"))];leave(m);return out
 with b.call(p,b"org.freedesktop.DBus.Properties",b"Get",b"org.freedesktop.systemd1."+g,k) as m:
  enter(m,b"v",sig)
  if sig==b"as":v=arrstr(m)
  elif sig==b"a(sb)":v=rows(m,b"(sb)",envrow,32)
  elif sig==b"a(sasasttttuii)":v=rows(m,b"(sasasttttuii)",execrow,8)
  else:raise ValueError("signature")
  leave(m)
  if a.sd_bus_message_at_end(m,1)<=0:raise ValueError("extra")
  return v
