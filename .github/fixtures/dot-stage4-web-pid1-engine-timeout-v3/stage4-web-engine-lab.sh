#!/bin/bash
# Source-only lab. Requires the reviewed same-job sd-bus source as its sole argument.
set -Eeuo pipefail
export PATH=/usr/local/go/bin:/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
unset PYTHONPATH PYTHONHOME BASH_ENV ENV GITHUB_TOKEN GH_TOKEN SSH_AUTH_SOCK
[[ ${RUNNER_ENVIRONMENT:-} = github-hosted && ${GITHUB_REPOSITORY:-} = Namsr/tarkov-stats &&
   ${GITHUB_HEAD_REF:-} = dot-ci-stage4-web-pid1-engine-timeout-v3 &&
   ${GITHUB_BASE_REF:-} = dot-ci-systemd-base-744343a9 &&
   ${GITHUB_EVENT_NAME:-} = pull_request && ${GITHUB_RUN_ATTEMPT:-} = 1 ]] || exit 75
export LC_ALL=C PYTHONDONTWRITEBYTECODE=1
[[ $EUID = 0 && ${GITHUB_ACTIONS:-} = true && ${TS_DISPOSABLE_HOSTED_LAB:-} = yes && $# = 1 ]]
[[ ${GOROOT_1_26_X64:-} =~ ^/opt/hostedtoolcache/go/1\.26\.[0-9]+/x64$ ]] || exit 75
GO_BIN="$GOROOT_1_26_X64/bin/go"
[[ -x $GO_BIN && $(realpath -e "$GO_BIN") = "$GO_BIN" ]] || exit 75
[[ $(cat /proc/1/comm) = systemd && $(uname -m) = x86_64 ]]
[[ $(sha256sum -- "$1" | cut -d' ' -f1) = e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23 ]]
if [[ ${TS_LAB_BOUND:-} != enclosing ]]; then
 export TS_LAB_BOUND=enclosing
 exec /usr/bin/timeout --kill-after=20s 240s /bin/bash "$0" "$1"
fi
unset DOCKER_CONTEXT DOCKER_HOST DOCKER_TLS_VERIFY DOCKER_CERT_PATH
D=(/usr/bin/docker --host unix:///var/run/docker.sock)
daemon() {
 [[ -S /run/docker.sock && ! -L /run/docker.sock ]] || return 75
 local uid active v inode invocation
 uid=$(stat -c '%u' /run/docker.sock) && [[ $uid = 0 ]] || return 75
 active=$(systemctl show docker.service -p ActiveState --value) && [[ $active = active ]] || return 75
 v=$("${D[@]}" info --format '{{.DockerRootDir}}|{{.ID}}') && [[ $v =~ ^/var/lib/docker\|[[:alnum:]:-]+$ ]] || return 75
 inode=$(stat -c '%d:%i' /run/docker.sock) || return 75
 invocation=$(systemctl show docker.service -p InvocationID --value) && [[ $invocation =~ ^[0-9a-f]{32}$ && $invocation != 00000000000000000000000000000000 ]] || return 75
 printf '%s|%s|%s\n' "$v" "$inode" "$invocation"
}
TS_ENGINE_FIRST=$(daemon) || exit 75
export TS_ENGINE_FIRST
base=$(mktemp -d /var/tmp/ts-web-fixture-XXXXXXXX)
chmod 0700 "$base"
raw_suffix=${base##*-}
[[ $raw_suffix =~ ^[A-Za-z0-9]{8}$ ]]
suffix=${raw_suffix,,}
export BASE=$base UNIT=ts-web-fixture-$suffix.service
export NET=ts-web-fixture-$suffix VOL=ts-web-fixture-$suffix
export OLD=ts-web-old-$suffix NEW=ts-web-new-$suffix OBS=ts-web-observer-$suffix
export IMAGE=ts-web-fixture-$suffix:local DOCKER_CONFIG=$base/docker-config
unit=/run/systemd/system/$UNIT
cleanup() {
 rc=$?; trap - EXIT TERM INT
 if [[ -f $unit && ! -L $unit && -f $base/unit.expected && -n ${unit_inode:-} && $(stat -c '%u:%d:%i' "$unit") = "$unit_inode" ]] && cmp -s "$unit" "$base/unit.expected"; then
  timeout 14 systemctl stop "$UNIT" >/dev/null 2>&1 || :
  rm -- "$unit"
  timeout 8 systemctl daemon-reload >/dev/null 2>&1 || :
 fi
 for n in "$OBS" "$NEW" "$OLD"; do
  [[ $(timeout 3 "${D[@]}" container inspect -f '{{index .Config.Labels "org.tarkovstats.synthetic-web-fixture"}}' "$n" 2>/dev/null) = "$raw_suffix" ]] && timeout 8 "${D[@]}" rm -f "$n" >/dev/null 2>&1 || :
 done
 for r in network volume image; do
  case $r in network) n=$NET; f=Labels;; volume) n=$VOL; f=Labels;; image) n=$IMAGE; f=Config.Labels;; esac
  [[ $(timeout 3 "${D[@]}" "$r" inspect -f "{{index .$f \"org.tarkovstats.synthetic-web-fixture\"}}" "$n" 2>/dev/null) = "$raw_suffix" ]] &&
    timeout 6 "${D[@]}" "$r" rm "$n" >/dev/null 2>&1 || :
 done
 [[ $base = /var/tmp/ts-web-fixture-"$raw_suffix" && -d $base && ! -L $base ]] && rm -rf -- "$base"
 exit "$rc"
}
label=org.tarkovstats.synthetic-web-fixture
export LAB_LABEL=$label LAB_NONCE=$raw_suffix
for n in "$OLD" "$NEW" "$OBS"; do
 found=$("${D[@]}" container ls -a --filter "name=^/$n$" --format '{{.ID}}'); [[ -z $found ]]
done
found=$("${D[@]}" network ls --filter "name=^$NET$" --format '{{.ID}}'); [[ -z $found ]]
found=$("${D[@]}" volume ls --filter "name=^$VOL$" --format '{{.Name}}'); [[ -z $found ]]
found=$("${D[@]}" image ls --filter "reference=$IMAGE" --format '{{.ID}}'); [[ -z $found ]]
[[ ! -e $unit && ! -L $unit ]]
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
[[ ! -e $unit && ! -L $unit ]]
mkdir "$DOCKER_CONFIG" "$base/context" "$base/context/data" "$base/go-home" "$base/go-cache"
cp -- "$1" "$base/bus.py"
chmod 0600 "$base/bus.py"
[[ $(sha256sum -- "$base/bus.py" | cut -d' ' -f1) = e89f7c4079e682855b9f2deee0d8e444583e1d37c3053c27719dc1fff2c70b23 ]]
cat > "$base/fixture.go" <<'GO'
package main
import("context";"fmt";"io";"net";"net/http";"os";"syscall";"time")
func main(){
 if len(os.Args)<2 {os.Exit(2)}
 switch os.Args[1] {
 case "sleep": for {time.Sleep(time.Second)}
 case "dns":
  r:=&net.Resolver{PreferGo:true,Dial:func(c context.Context,network,_ string)(net.Conn,error){return (&net.Dialer{Timeout:time.Second}).DialContext(c,network,"127.0.0.11:53")}}
  c,cancel:=context.WithTimeout(context.Background(),2*time.Second); defer cancel()
  x,e:=r.LookupIP(c,"ip4","webproof"); if e!=nil || len(x)!=1 {os.Exit(3)}; fmt.Print(x[0].String())
 case "get":
  client:=&http.Client{Timeout:2*time.Second,Transport:&http.Transport{Proxy:nil}}
  x,e:=client.Get("http://"+os.Args[2]+":38081/"); if e!=nil {os.Exit(4)}
  defer x.Body.Close(); io.Copy(io.Discard,io.LimitReader(x.Body,64))
  fmt.Printf("%d:%s",x.StatusCode,x.Header.Get("X-Fixture-Role"))
 case "old","new":
  if os.Args[1]=="new" { if _,e:=os.Stat("/data/MUST_NOT_POPULATE"); !os.IsNotExist(e){os.Exit(5)} }
  f,e:=os.Open("/data"); if e!=nil || syscall.Flock(int(f.Fd()),syscall.LOCK_EX|syscall.LOCK_NB)!=nil {os.Exit(6)}
  defer f.Close()
  addr:=&http.Server{Addr:":38081",ReadHeaderTimeout:2*time.Second,Handler:http.HandlerFunc(func(w http.ResponseWriter,_ *http.Request){
   w.Header().Set("X-Fixture-Role",os.Args[1]); if os.Args[1]=="new"{w.WriteHeader(503)};fmt.Fprint(w,"synthetic")
  })}
  go func(){ c:=make(chan os.Signal,1); signalNotify(c); <-c; ctx,cancel:=context.WithTimeout(context.Background(),2*time.Second);defer cancel(); addr.Shutdown(ctx) }()
  if e:=addr.ListenAndServe(); e!=http.ErrServerClosed {os.Exit(7)}
 default:os.Exit(2)
 }
}
GO
sed -i 's/"os";"syscall"/"os";"os\/signal";"syscall"/; s/signalNotify(c)/signal.Notify(c,syscall.SIGTERM)/' "$base/fixture.go"
HOME="$base/go-home" GOCACHE="$base/go-cache" GOENV=off GOWORK=off GOTOOLCHAIN=local GOPROXY=off GOSUMDB=off CGO_ENABLED=0 "$GO_BIN" build -trimpath -o "$base/context/fixture" "$base/fixture.go"
printf '%s\n' synthetic-image-only > "$base/context/data/MUST_NOT_POPULATE"
timeout 25 tar -C "$base/context" -cf "$base/rootfs.tar" fixture data
timeout 35 "${D[@]}" image import --change 'USER 1001:1001' --change 'ENTRYPOINT ["/fixture"]' --change "LABEL $label=$raw_suffix" "$base/rootfs.tar" "$IMAGE" >/dev/null
"${D[@]}" network create --label "$label=$raw_suffix" --internal --ipv6=false "$NET" >/dev/null
"${D[@]}" volume create --label "$label=$raw_suffix" --driver local "$VOL" >/dev/null
"${D[@]}" run -d --label "$label=$raw_suffix" --restart=no --memory=48m --memory-swap=48m --pids-limit=32 --cap-drop=ALL --security-opt=no-new-privileges --network "$NET" --name "$OBS" "$IMAGE" sleep >/dev/null
"${D[@]}" create --label "$label=$raw_suffix" --restart=no --memory=48m --memory-swap=48m --pids-limit=32 --cap-drop=ALL --security-opt=no-new-privileges --read-only --network "$NET" --network-alias webproof --name "$OLD" --mount "type=volume,source=$VOL,target=/data,volume-nocopy" "$IMAGE" old >/dev/null
printf '%s\n' "$OLD" > "$base/slot"
cat > "$base/wrapper.py" <<'PY'
import os,pathlib,select,subprocess,sys
D=("/usr/bin/docker","--host","unix:///var/run/docker.sock")
root=pathlib.Path(__file__).parent
mode,old,new=sys.argv[1:]
selected=(root/"slot").read_text().strip()
assert selected in (old,new)
def c(*a):return subprocess.check_output((*D,*a),timeout=12).strip()
if mode=="run":
 assert c("start",selected)==selected.encode()
 wait=subprocess.run((*D,"wait",selected),capture_output=True,timeout=185)
 assert wait.returncode==0 and wait.stdout.strip()==b"0"
 print("TS_WEB_LAB_WRAPPER_WAIT_ZERO",flush=True)
 sys.exit(75)
assert mode=="stop"
print("TS_WEB_LAB_WRAPPER_STOP_ENTERED",flush=True)
pid=int(os.environ["MAINPID"])
fd=os.pidfd_open(pid)
print("TS_WEB_LAB_WRAPPER_PIDFD_OPEN",flush=True)
try:
 assert c("stop","--timeout","6",selected)==selected.encode()
 print("TS_WEB_LAB_WRAPPER_DOCKER_STOP_ACK",flush=True)
 poll=select.poll();poll.register(fd,select.POLLIN)
 assert poll.poll(5000), "main did not exit after clean Docker stop"
 print("TS_WEB_LAB_WRAPPER_PIDFD_TERMINAL",flush=True)
finally:os.close(fd)
PY
cat > "$base/unit.expected" <<UNIT
[Service]
Type=exec
Environment=DOCKER_CONFIG=$DOCKER_CONFIG
ExecStart=/usr/bin/python3 -I -B $base/wrapper.py run $OLD $NEW
ExecStop=/usr/bin/python3 -I -B $base/wrapper.py stop $OLD $NEW
Restart=on-failure
RestartSec=5s
TimeoutStopSec=20s
UNIT
(set -o noclobber; cat "$base/unit.expected" > "$unit")
unit_inode=$(stat -c '%u:%d:%i' "$unit"); [[ $unit_inode = 0:* ]]
systemctl daemon-reload
cat > "$base/controller.py" <<'PY'
import json,os,pathlib,re,runpy,subprocess,time
D=("/usr/bin/docker","--host","unix:///var/run/docker.sock")
E=os.environ; root=pathlib.Path(E["BASE"]);unit=E["UNIT"].encode()
old,new,obs,vol,net,image=(E[k] for k in ("OLD","NEW","OBS","VOL","NET","IMAGE"))
def c(*a,timeout=10):return subprocess.check_output((*D,*a),timeout=timeout).strip()
def obj(*a):return json.loads(c(*a,'--format','{{json .}}'))
def read(n):return obj("container","inspect",n)
bus_type=runpy.run_path(str(root/'bus.py'))["Bus"]
def action(verb):
 b=bus_type(); b.method(b"RefUnit",unit)
 try:
  path=b.method(b"GetUnit",unit,returns=b"o");u=lambda f,t:b.prop(path,b"Unit",f,t);v=lambda f,t:b.prop(path,b"Service",f,t)
  before=u(b"InvocationID",b"ay")
  b.watch(unit); at=time.monotonic_ns()
  job=b.method(verb,unit,b"fail",returns=b"o")
  assert re.fullmatch(rb"/org/freedesktop/systemd1/job/[1-9][0-9]{0,9}",job)
  assert b.wait(job,int(job.rsplit(b"/",1)[1]),at+20_000_000_000)==b"done" and u(b"Job",b"(uo)")== (0,b"/")
  if verb==b"StopUnit":
   x=json.loads(subprocess.check_output(("/usr/bin/busctl","--system","--json=short","get-property","org.freedesktop.systemd1",path.decode(),"org.freedesktop.systemd1.Service","ExecStopEx"),timeout=5))
   assert x["type"]=="a(sasasttttuii)" and len(x["data"])==1
   z=x["data"][0]
   expected=['/usr/bin/python3',['/usr/bin/python3','-I','-B',str(root/'wrapper.py'),'stop',old,new],[]]
   observed=time.monotonic_ns()//1000
   if type(z)is not list or len(z)!=10:
    print("TS_WEB_LAB_EXECSTOP_LAYOUT_HOLD",flush=True)
   else:
    def i32(v):return v if type(v)is int and -(1<<31)<=v<(1<<31) else None
    stamps=all(type(z[k])is int and 0<=z[k]<1<<64 for k in (4,6))
    mark=dict(path=z[0]==expected[0],argv=z[1]==expected[1],flags=z[2]==expected[2],
              code=i32(z[8]),status=i32(z[9]),startAfterRequest=stamps and at//1000<=z[4],
              endAfterStart=stamps and z[4]<=z[6],endBeforeRead=stamps and z[6]<=observed)
    print("TS_WEB_LAB_EXECSTOP_DIAGNOSTIC:"+json.dumps(mark,sort_keys=True,separators=(",",":")),flush=True)
   allow={b"TS_WEB_LAB_WRAPPER_"+v for v in (b"STOP_ENTERED",b"PIDFD_OPEN",b"DOCKER_STOP_ACK",b"PIDFD_TERMINAL",b"WAIT_ZERO")}
   try:
    with subprocess.Popen(("/usr/bin/timeout","--kill-after=1s","2s","/usr/bin/journalctl","--no-pager","--quiet","--boot","--unit",unit.decode(),"--lines=16","--output=cat"),
                          stdout=subprocess.PIPE,stderr=subprocess.DEVNULL) as log:
     raw=log.stdout.read(8193)
     if len(raw)>8192:log.kill()
     rc=log.wait(timeout=3)
    if rc==0 and len(raw)<=8192:
     for line in raw.splitlines()[-16:]:
      if line in allow: print(line.decode("ascii"),flush=True)
   except (OSError,ValueError,subprocess.SubprocessError):pass
   assert z[:3]==expected and z[8:]==[1,0] and at//1000<=z[4]<=z[6]<=observed
   assert v(b"MainPID",b"u")==0 and v(b"ExecMainCode",b"i")==1 and v(b"ExecMainStatus",b"i")==75
   fields=[u(b"ActiveState",b"s"),u(b"SubState",b"s"),v(b"Result",b"s")]
   assert tuple(fields) in ((b"inactive",b"dead",b"success"),(b"failed",b"failed",b"exit-code"))
   print("TS_WEB_LAB_JOB_DONE_CLEAN_STOP_MAIN75:"+":".join(f.decode() for f in fields),flush=True)
  else:
   n=u(b"InvocationID",b"ay")
   assert len(n)==16 and any(n) and n!=before and v(b"MainPID",b"u")>1
   return n
 finally:
  b.method(b"UnrefUnit",unit);b.close()
def route(n,status):
 until=time.monotonic()+10
 while time.monotonic()<until:
  try:
   rr=read(n); ip=rr["NetworkSettings"]["Networks"][net]["IPAddress"]
   assert ip and c("exec",obs,"/fixture","dns")==ip.encode()
   assert c("exec",obs,"/fixture","get",ip)==status
   links=obj("network","inspect",net)["Containers"]
   assert set(links)=={rr["Id"],read(obs)["Id"]}
   return
  except (subprocess.CalledProcessError,AssertionError):time.sleep(.12)
 raise AssertionError("fixture route not exclusive")
def stopped(n):
 rr=read(n);s=rr["State"]
 assert s["Pid"]==0 and s["Running"] is False and s["OOMKilled"] is False and s["ExitCode"]==0
 assert rr["Id"] not in obj("network","inspect",net)["Containers"]
def empty():
 d=obj("volume","inspect",vol)
 assert d["Name"]==vol and d["Driver"]=="local" and d["Mountpoint"]==f"/var/lib/docker/volumes/{vol}/_data"
 assert not list(pathlib.Path(d["Mountpoint"]).iterdir())
def tick():
 n=time.time_ns();return f"{n//10**9}.{n%10**9:09d}"
since=tick()
a=action(b"StartUnit");route(old,b"200:old");empty()
c("create","--label",E["LAB_LABEL"]+"="+E["LAB_NONCE"],"--restart=no","--memory=48m","--memory-swap=48m","--pids-limit=32","--cap-drop=ALL","--security-opt=no-new-privileges","--read-only","--network",net,"--network-alias","webproof","--name",new,"--mount",f"type=volume,source={vol},target=/data,volume-nocopy",image,"new")
i=read(new); assert i["State"]["Status"]=="created" and not i["State"]["Pid"] and not i["NetworkSettings"].get("SandboxID")
assert not i["NetworkSettings"]["Networks"][net].get("EndpointID") and i["Id"] not in obj("network","inspect",net)["Containers"]
empty();route(old,b"200:old"); print("TS_WEB_LAB_NOCOPY_DORMANT_NO_ALIAS",flush=True)
action(b"StopUnit");stopped(old)
(root/"slot").write_text(new+'\n')
b=action(b"StartUnit");assert b!=a;route(new,b"503:new");print("TS_WEB_LAB_CANDIDATE_EXACT_HTTP503",flush=True)
action(b"StopUnit");stopped(new)
(root/"slot").write_text(old+'\n')
c2=action(b"StartUnit");assert c2 not in (a,b);route(old,b"200:old")
ends=tick()
ids={read(old)["Id"]:old,read(new)["Id"]:new}
events=c("events","--since",since,"--until",ends,"--filter","type=container","--filter","event=start","--filter","label="+E["LAB_LABEL"]+"="+E["LAB_NONCE"],"--format","{{json .}}")
rows=[json.loads(line) for line in events.splitlines()]
assert [ids[e["Actor"]["ID"]] for e in rows]==[old,new,old] and all(e["Action"]=="start" for e in rows)
print("TS_WEB_LAB_STOCK_RETURN_OK",flush=True)
PY
/usr/bin/python3 -I -B "$base/controller.py"
final_engine=$(daemon) || exit 75
[[ $final_engine = "$TS_ENGINE_FIRST" ]]
printf '%s\n' TS_WEB_LAB_DAEMON_CONTINUITY_OK
