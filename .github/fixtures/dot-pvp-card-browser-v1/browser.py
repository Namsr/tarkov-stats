"""A fresh local ChromeDriver session on synthetic data. No browser sandbox exceptions."""
from contextlib import contextmanager
import http.server
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit
from urllib.request import build_opener, HTTPRedirectHandler, ProxyHandler, Request

CHROME = Path("/opt/google/chrome/google-chrome")
DRIVER = Path("/usr/local/share/chromedriver-linux64/chromedriver")
assert Path(os.environ["TEST_CHROME"]) == CHROME
assert Path(os.environ["TEST_CHROMEDRIVER"]) == DRIVER
assert os.geteuid() != 0 and CHROME.is_file() and DRIVER.is_file()
NO_SANDBOX = {
    "--no-sandbox", "--disable-setuid-sandbox", "--disable-namespace-sandbox",
    "--disable-seccomp-filter-sandbox", "--disable-gpu-sandbox", "--single-process",
}
ELEMENT = "element-6066-11e4-a52e-4f735466cecf"
NOTICE = "Только данные из лидерборда. Полный профиль недоступен."


class DenyProxy(http.server.BaseHTTPRequestHandler):
    def handle(self):
        self.close_connection = True
        self.request.sendall(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


private_http = build_opener(ProxyHandler({}), NoRedirect())


def read_proc(pid, name, cap):
    with open(f"/proc/{pid}/{name}", "rb") as file:
        data = file.read(cap + 1)
    if len(data) > cap:
        raise ValueError("process-field")
    return data


def sandbox_fields(pid):
    raw = read_proc(pid, "status", 16384).decode()
    names = ("Uid", "NoNewPrivs", "Seccomp", "Seccomp_filters")
    return {name: re.search(r"^"+name+r":[ \t]+([^\n]+)$", raw, re.MULTILINE).group(1).split()
            for name in names}


def checked_renderer(driver_pid):
    baseline = int(sandbox_fields(os.getpid())["Seccomp_filters"][0])
    pending, visited = [driver_pid], set()
    proof = False
    while pending:
        pid = pending.pop()
        if pid in visited:
            continue
        visited.add(pid)
        assert len(visited) <= 64
        try:
            flags = read_proc(pid, "cmdline", 16384).decode().split("\0")
            assert not ({f.split("=")[0] for f in flags} & NO_SANDBOX), "unsafe-browser-flag"
            if "--type=renderer" in flags:
                state = sandbox_fields(pid)
                proof |= (state["Uid"][0] == str(os.getuid()) and state["NoNewPrivs"] == ["1"]
                          and state["Seccomp"] == ["2"] and int(state["Seccomp_filters"][0]) > baseline)
            tasks = list(Path(f"/proc/{pid}/task").iterdir())
            assert len(tasks) <= 192
            for task in tasks:
                try:
                    pending.extend(int(child) for child in read_proc(
                        pid, f"task/{task.name}/children", 2048).split() if child.isdigit())
                except (FileNotFoundError, ProcessLookupError):
                    pass
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
    return proof


class WebDriver:
    def __init__(self, port):
        self.url = f"http://127.0.0.1:{port}"
        self.session = None

    def send(self, method, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        with private_http.open(Request(self.url + path, data=data, method=method,
                                        headers={"Content-Type":"application/json"}), timeout=7) as reply:
            raw = reply.read(262145)
        assert len(raw) <= 262144
        return json.loads(raw)["value"]

    def call(self, method, path, body=None):
        assert re.fullmatch(r"[a-f0-9]{32}", self.session)
        return self.send(method, f"/session/{self.session}"+path, body)

    def js(self, code, *args):
        return self.call("POST","/execute/sync",{"script":code,"args":list(args)})

    def wait(self, fn, label, seconds=5):
        end=time.monotonic()+seconds
        while time.monotonic()<end:
            value=fn()
            if value:
                return value
            time.sleep(.09)
        raise AssertionError(label)

    def open(self, url):
        self.call("POST","/url",{"url":url})


def stop_driver(proc):
    try:
        # The runner starts this process group solely for the test.
        os.killpg(proc.pid,signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        try: os.killpg(proc.pid,signal.SIGKILL)
        except ProcessLookupError: pass
        proc.wait(timeout=2)
    proc.stdout.close()


@contextmanager
def chrome_session():
    proxy = http.server.ThreadingHTTPServer(("127.0.0.1",0), DenyProxy)
    thread=threading.Thread(target=proxy.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="pvpcard-chrome-") as directory:
            p=subprocess.Popen([DRIVER,"--port=0"], stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL, start_new_session=True)
            driver=None
            try:
                data=b""
                end=time.monotonic()+8
                match=None
                while time.monotonic()<end and len(data)<8192:
                    if select.select([p.stdout],[],[],.25)[0]:
                        block=os.read(p.stdout.fileno(),min(4096,8192-len(data)))
                        if not block:
                            break
                        data+=block
                        match=re.search(rb"ChromeDriver was started successfully on port ([0-9]{1,5})\b",data)
                        if match:
                            break
                assert match is not None, "driver-start"
                port=int(match.group(1))
                assert 0<port<=65535
                driver=WebDriver(port)
                opts=[
                    "--headless=new", "--window-size=1440,920", "--lang=en-US",
                    "--disable-background-networking", "--disable-component-update", "--disable-sync",
                    f"--user-data-dir={directory}",
                    f"--proxy-server=http://127.0.0.1:{proxy.server_port}",
                    "--proxy-bypass-list=127.0.0.1",
                    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
                ]
                value=driver.send("POST","/session",{"capabilities":{"alwaysMatch":{
                    "browserName":"chrome","pageLoadStrategy":"eager","acceptInsecureCerts":False,
                    "goog:chromeOptions":{"binary":str(CHROME),"args":opts}}}})
                driver.session=value["sessionId"]
                driver.call("POST","/timeouts",{"script":6000,"pageLoad":6500,"implicit":0})
                driver.open("chrome://sandbox")
                driver.wait(lambda:bool(re.search(r"(?m)^You are adequately sandboxed[.!]?$",
                    driver.js("return document.body?.innerText || ''").strip())),
                    "browser-sandbox-document")
                driver.wait(lambda:checked_renderer(p.pid),"renderer-seccomp")
                print("CHROMIUM_SANDBOX_ATTESTED",flush=True)
                yield driver, p.pid
            finally:
                try:
                    if driver and driver.session:
                        driver.call("DELETE","")
                except (OSError,ValueError,KeyError):
                    pass
                finally:
                    stop_driver(p)
    finally:
        proxy.shutdown()
        proxy.server_close()
        thread.join(timeout=3)


def see_cards(driver,pid,base,asset,partial_id,deathless_id,full_id):
    origin=urlsplit(base)
    assert (origin.scheme,origin.hostname,origin.path)==("http","127.0.0.1","") and origin.port
    assert re.fullmatch(r"[a-f0-9]{64}",asset)
    assert all(re.fullmatch(r"[1-9][0-9]{0,11}",v) for v in (partial_id,deathless_id,full_id))
    driver.open(base+"/leaderboard")
    asset_url=base+"/_rust/client/leaderboard/"+asset+"/leaderboard.js"
    driver.wait(lambda:driver.js("return document.documentElement.lang==='ru' && performance.getEntriesByName(arguments[0]).some(e=>e.initiatorType==='script'&&e.transferSize>0)",asset_url),
                "authentic-client-asset")
    def count(aid):
        return driver.js("""return performance.getEntriesByType('resource').filter(e=>{
            const u=new URL(e.name);return u.origin===location.origin && u.pathname==='/api/leaderboard/preview' &&
              u.searchParams.get('mode')==='regular' && u.searchParams.get('aid')===arguments[0];
        }).length""",aid)
    def open_card(name,aid,partial,deathless=False):
        elem=driver.wait(lambda:driver.js("""const links=[...document.querySelectorAll('a.leaderboard-player__name')].filter(a=>
          a.textContent.trim()===arguments[0]&&a.getClientRects().length);
          if(links.length!==1)return null;
          links[0].scrollIntoView({block:'center'});
          return links[0];""",name),"visible-ranked-row")
        assert ELEMENT in elem
        before=count(aid)
        driver.call("POST","/actions",{"actions":[{"type":"pointer","id":"mouse",
            "parameters":{"pointerType":"mouse"},"actions":[{"type":"pointerMove","origin":elem,"x":1,"y":1,"duration":60}]}]})
        driver.wait(lambda:count(aid)==before+1,"observed-card-request")
        state=driver.wait(lambda:driver.js("""const d=document.querySelector('[role=dialog].leaderboard-preview');
             if(!d||!d.getClientRects().length||!d.querySelector('.leaderboard-preview__metrics dd'))return null;
             const rows=[...d.querySelectorAll('.leaderboard-preview__metrics dt')];
             const kd=rows.find(e=>e.textContent.trim()==='K/D ЧВК');
             const totals=[...d.querySelectorAll('.leaderboard-preview__totals dt')];
             return {text:d.innerText,kd:kd?.parentElement.querySelector('dd')?.firstChild?.textContent?.trim()||'',
                deaths:totals.find(e=>e.textContent.trim()==='Смерти')?.previousElementSibling?.textContent?.trim()||''};"""),
            "rendered-card")
        assert (NOTICE in state["text"]) == partial
        assert "Данные профиля недоступны" not in state["text"]
        if deathless:
            assert state["kd"]=="—" and state["deaths"]=="0"
        if not partial:
            assert "Ур. 35" in state["text"]
        close=driver.js("return document.querySelector('[role=dialog] .leaderboard-preview__close')")
        driver.call("POST",f"/element/{close[ELEMENT]}/click",{})
        driver.wait(lambda:driver.js("return !document.querySelector('[role=dialog].leaderboard-preview')"),
                    "card-closed")
    open_card("Synthetic published player",partial_id,True)
    open_card("Synthetic published player",partial_id,True)
    assert count(partial_id)==2, "partial cache"
    open_card("Synthetic comparison 0",deathless_id,True,True)
    open_card("Synthetic comparison 1",full_id,False)
    assert checked_renderer(pid), "renderer-in-fixture"
    print("GENUINE_PVP_CARD_BROWSER_PASS partial=2 deathless=1 full=1",flush=True)


def main():
    args=sys.argv[1:]
    assert args==["--sandbox-only"] or len(args)==5
    with chrome_session() as (driver,pid):
        if args!=["--sandbox-only"]:
            see_cards(driver,pid,*args)


def test_timeout(_signum, _frame):
    raise TimeoutError("browser-budget")


if __name__=="__main__":
    signal.signal(signal.SIGTERM,test_timeout)
    signal.alarm(56)
    signal.signal(signal.SIGALRM,test_timeout)
    try:
        main()
    except Exception as error:
        # Keep browser/driver payloads private, while preserving fixed assertion reasons.
        reason=str(error) if isinstance(error,AssertionError) else ""
        if reason not in {"driver-start","browser-sandbox-document","renderer-seccomp","unsafe-browser-flag",
                          "authentic-client-asset","visible-ranked-row","observed-card-request","rendered-card",
                          "card-closed","partial cache","renderer-in-fixture","browser-budget"}:
            reason="fixture"
        print(f"PVP_CARD_BROWSER_HOLD {type(error).__name__} {reason}",flush=True)
        sys.exit(75)
