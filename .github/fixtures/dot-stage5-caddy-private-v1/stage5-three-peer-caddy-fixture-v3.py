#!/usr/bin/python3
"""LAB ONLY: three private namespaces. Execute inside disposable guest unshare -Urn."""
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import socket
import ssl
import stat
import subprocess as sp
import sys
import threading
import time
import urllib.error
import urllib.request
from tempfile import TemporaryDirectory

HOST="192.0.2.1"; PROXY="192.0.2.2"; DENIED="192.0.2.3"; PORTS=(38081,38082)
IP="/usr/sbin/ip"; NFT="/usr/sbin/nft"; PY="/usr/bin/python3"; UNSHARE="/usr/bin/unshare"
ENV={"PATH":"/usr/bin:/usr/sbin:/bin","LC_ALL":"C","HOME":"/nonexistent"}

def check(ok,tag):
    if not ok: raise RuntimeError(tag)
def command(args,stdin=None,timeout=8):
    r=sp.run(args,input=stdin,text=True,stdout=sp.PIPE,stderr=sp.PIPE,timeout=timeout,env=ENV)
    check(r.returncode==0,"command:"+Path(args[0]).name)
    return r.stdout
def ip(*a):return command([IP,*a])
def no_routes():
    check(not ip("-4","route","show","default").strip() and not ip("-6","route","show","default").strip(),"no_default_routes")
def role_server(port,role,bind_override=None):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self,*a): pass
        def do_GET(self):
            if role=="web":
                check(self.path=="/healthz","web_path")
                status,body=200,b"rust-web"
            elif role=="admission":
                check(self.path=="/internal/profile-admission","admission_path")
                check(self.headers.get("X-Forwarded-Uri")=="/healthz","original_uri")
                check(self.headers.get("X-Forwarded-Method")=="GET","original_method")
                status,body=(204,b"") if self.headers.get("X-Fixture-Allow")=="yes" else (403,b"admission-denied")
            else:
                status,body=200,b"egress-fixture"
            self.send_response(status);self.end_headers();self.wfile.write(body)
    srv=http.server.ThreadingHTTPServer((bind_override or (HOST if role!="egress" else DENIED),port),Handler)
    threading.Thread(target=srv.serve_forever,daemon=True).start()
    return srv
def test_request(addr,port,path="/healthz",headers=None):
    factory=urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with factory.open(urllib.request.Request(f"http://{addr}:{port}{path}",headers=headers or {}),timeout=1.5) as r:
            return r.status,r.read(64)
    except urllib.error.HTTPError as e:return e.code,e.read(64)
    except urllib.error.URLError as e:
        if isinstance(e.reason,(ConnectionRefusedError,ConnectionResetError,TimeoutError)):return 0,b""
        raise
    except TimeoutError:return 0,b""
def render(web,auth,cert,key):
    return """
{
    admin off
    auto_https disable_redirects
}
https://fixture.invalid:38443 {
    bind 127.0.0.1
    tls CERT KEY
    route {
        @private path /internal/profile-admission /internal/profile-admission/*
        respond @private 404
        forward_auth AUTH {
            uri /internal/profile-admission
        }
        reverse_proxy WEB
    }
}
""".replace("WEB",web).replace("AUTH",auth).replace("CERT",str(cert)).replace("KEY",str(key)).lstrip()
def phase_command(cmd):
    line=sys.stdin.readline().strip()
    check(line==cmd,"phase:"+cmd)
def peer(mode):
    # This subprocess enters a fresh netns before exec, under the outer lab user namespace.
    no_routes();ip("link","set","lo","up");print("ready",flush=True)
    phase_command("bridge")
    ip("addr","add",(PROXY if mode=="proxy" else DENIED)+"/24","dev","labpeer")
    ip("link","set","labpeer","up");no_routes()
    for port in PORTS:
        check(test_request("127.0.0.1",port)==(0,b""),"peer_cannot_use_own_loopback")
    if mode=="denied":
        for port in PORTS:check(test_request(HOST,port)==(0,b""),"third_peer_access")
        srv=role_server(38089,"egress")
        print("verified-denied",flush=True)
        try:phase_command("exit")
        finally:srv.shutdown();srv.server_close()
        return
    check(test_request(HOST,PORTS[0])==(200,b"rust-web"),"proxy_bridge_web")
    check(test_request(HOST,PORTS[1],"/internal/profile-admission",{"X-Forwarded-Uri":"/healthz","X-Forwarded-Method":"GET","X-Fixture-Allow":"yes"})==(204,b""),"proxy_bridge_admission")
    print("verified-direct",flush=True)
    phase_command("exit")

def fixture(binary,expected,outer_ns):
    a=binary.lstat()
    check(stat.S_ISREG(a.st_mode) and not a.st_mode&0o022 and os.access(binary,os.X_OK),"caddy_file")
    with binary.open("rb") as f:check(hashlib.file_digest(f,"sha256").hexdigest()==expected,"caddy_hash")
    check(os.readlink("/proc/self/ns/net")!=outer_ns and bool(re.fullmatch(r"net:\[\d+\]",outer_ns)),"private_namespace")
    check({x["ifname"] for x in json.loads(ip("-j","link","show"))}=={"lo"},"isolated_interfaces")
    no_routes()
    self_path=Path(__file__).resolve()
    peers={};servers=[]
    try:
        ip("link","set","lo","up")
        ip("link","add","labbr","type","bridge")
        ip("addr","add",HOST+"/24","dev","labbr");ip("link","set","labbr","up")
        for idx,mode in enumerate(("proxy","denied")):
            p=sp.Popen([UNSHARE,"--net",PY,"-I","-B",str(self_path),mode],stdin=sp.PIPE,stdout=sp.PIPE,text=True,env=ENV)
            peers[mode]=p
            check(p.stdout.readline().strip()=="ready","peer_ready")
            side="lablink"+str(idx)
            ip("link","add",side,"type","veth","peer","name","labpeer")
            ip("link","set","labpeer","netns",str(p.pid))
            ip("link","set",side,"master","labbr");ip("link","set",side,"up")
        no_routes()
        command([NFT,"-f","-"],"""table inet stage5_fixture {
 chain input {
  type filter hook input priority 0; policy accept;
  iifname "labbr" ip saddr 192.0.2.2 ip daddr 192.0.2.1 tcp dport { 38081, 38082 } accept
  tcp dport { 38081, 38082 } drop
 }
}
""")
        for port,role in ((PORTS[0],"web"),(PORTS[1],"admission")):servers.append(role_server(port,role))
        for mode,p in peers.items():
            p.stdin.write("bridge\n");p.stdin.flush()
            check(p.stdout.readline().strip()==("verified-direct" if mode=="proxy" else "verified-denied"),"peer_verified")
        check(test_request(DENIED,38089)==(200,b"egress-fixture"),"host_egress_unblocked")
        check(test_request("127.0.0.1",PORTS[0])==(0,b""),"not_bound_loopback")
        # Same immutable lab cert/front policy; compare Caddy's canonical adapted
        # JSON after mapping only two known handler dial fields.
        with TemporaryDirectory(prefix="stage5-lab-") as raw:
            d=Path(raw);cert=d/"fixture.crt";key=d/"fixture.key"
            command(["/usr/bin/openssl","req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=fixture.invalid","-addext","subjectAltName=DNS:fixture.invalid","-keyout",str(key),"-out",str(cert)])
            old=d/"old.Caddyfile";new=d/"new.Caddyfile"
            old.write_text(render("127.0.0.1:38081","127.0.0.1:38082",cert,key))
            new.write_text(render(HOST+":38081",HOST+":38082",cert,key))
            def adapted(conf):return json.loads(command([str(binary),"adapt","--adapter","caddyfile","--config",str(conf)]))
            a,b=adapted(old),adapted(new)
            n=set()
            def norm(v):
                if isinstance(v,list):return [norm(x) for x in v]
                if not isinstance(v,dict):return v
                z={k:norm(x) for k,x in v.items()}
                if z.get("dial") in (HOST+":38081",HOST+":38082"):
                    n.add(z["dial"]);z["dial"]="127.0.0.1:"+z["dial"].rsplit(":",1)[1]
                return z
            check(norm(b)==a and n=={HOST+":38081",HOST+":38082"},"only_two_dials_changed")
            # Verify actual Caddy TLS, 403/404 and success in the same allowed
            # peer namespace. Join by the exact process held above, not a name.
            verify_code="import runpy;runpy.run_path("+repr(str(self_path))+")['tls_proxy'](*__import__('sys').argv[1:])"
            prefix=["/usr/bin/nsenter",f"--net=/proc/{peers['proxy'].pid}/ns/net",PY,"-I","-B","-c",verify_code,str(binary)]
            command([*prefix,str(old),str(cert),"old"],timeout=16)
            command([*prefix,str(new),str(cert),"new"],timeout=16)
            servers[0].shutdown();servers[0].server_close();servers.pop(0)
            command([*prefix,str(new),str(cert),"web-unavailable"],timeout=16)
            command([*prefix,str(old),str(cert),"old"],timeout=16)
        for p in peers.values():
            p.stdin.write("exit\n");p.stdin.flush();check(p.wait(timeout=5)==0,"peer_exit")
        print("STAGE5_LAB_PASS isolated_bridge_caddy_tls_admission_denied_peer_egress_only_two_dials_502_old_route_recovered")
    finally:
        for p in peers.values():
            if p.poll() is None:p.kill();p.wait()
        for s in servers:s.shutdown();s.server_close()

def tls_proxy(binary,config,cert,mode):
    check(mode in ("old","new","web-unavailable"),"tls_mode")
    local=[]
    try:
        if mode=="old":
            for port,role in ((PORTS[0],"web"),(PORTS[1],"admission")):
                local.append(role_server(port,role,"127.0.0.1"))
        verify_tls(binary,config,cert,mode)
    finally:
        for x in local:x.shutdown();x.server_close()

def verify_tls(binary,config,cert,mode):
    with TemporaryDirectory(prefix="stage5-caddy-private-") as d:
        e=dict(ENV,XDG_DATA_HOME=d,XDG_CONFIG_HOME=d)
        ctx=ssl.create_default_context(cafile=cert)
        p=sp.Popen([binary,"run","--adapter","caddyfile","--config",config],stdout=sp.DEVNULL,stderr=sp.DEVNULL,env=e)
        def tls(path,h):
            with socket.create_connection(("127.0.0.1",38443),timeout=1) as network:
                with ctx.wrap_socket(network,server_hostname="fixture.invalid") as conn:
                    conn.sendall((f"GET {path} HTTP/1.1\r\nHost: fixture.invalid\r\nConnection: close\r\n"+h+"\r\n").encode())
                    return b"".join(iter(lambda:conn.recv(4096),b""))
        try:
            for i in range(25):
                check(p.poll() is None,"caddy_started")
                try: denied=tls("/healthz","");break
                except ConnectionRefusedError:time.sleep(.15)
            else:raise RuntimeError("caddy_not_ready")
            allowed=tls("/healthz","X-Fixture-Allow: yes\r\n")
            blocked=tls("/internal/profile-admission","X-Fixture-Allow: yes\r\n")
            check(denied.startswith(b"HTTP/1.1 403 ") and b"admission-denied" in denied,"tls_admission_denied")
            if mode=="web-unavailable":
                check(allowed.startswith(b"HTTP/1.1 502 ") and b"rust-web" not in allowed,"tls_web_loss_fails_closed")
            else:
                check(allowed.startswith(b"HTTP/1.1 200 ") and b"rust-web" in allowed,"tls_web_allowed")
            check(blocked.startswith(b"HTTP/1.1 404 ") and b"rust-web" not in blocked,"tls_private_hidden")
        finally:p.terminate();p.wait(timeout=4)

if __name__=="__main__":
    if len(sys.argv)==2 and sys.argv[1] in ("proxy","denied"):peer(sys.argv[1])
    else:
        check(len(sys.argv)==5 and sys.argv[1]=="--one-disposable-stage5-fixture" and re.fullmatch(r"[a-f0-9]{64}",sys.argv[3]),"mode")
        fixture(Path(sys.argv[2]),sys.argv[3],sys.argv[4])
