#!/usr/bin/env python3
"""Exercise the production-shaped Compose target on a private hosted runner."""
import base64
from contextlib import closing
import hashlib
import hmac
import http.client
import io
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from urllib.parse import parse_qs, urlencode, urlsplit

from private_fixture_context import (CADDY, DOCKER, IMAGE_TAG, LABEL, Rejected,
                                     docker_environment, empty_project, inspect_owned, private_context)

REPO = 'Namsr/tarkov-stats'
STAGING = 'refs/heads/dot/rust-site-image-preview'
APP = ['site-native','profile-admission-native']
SITE_HOSTS = ('tarkovstats.ru','www.tarkovstats.ru','tarkovstats.online','www.tarkovstats.online')
expected = {'GITHUB_ACTIONS':'true','RUNNER_ENVIRONMENT':'github-hosted',
            'GITHUB_REPOSITORY':REPO,'GITHUB_EVENT_NAME':'push','GITHUB_REF':STAGING}
sha = os.environ.get('GITHUB_SHA','')
private = sys.argv[1:] == ['--private-attested']
ctx = None
if not __debug__:
    sys.exit('This fixture requires active test assertions.')
if private:
    try:
        ctx = private_context()
    except (Rejected,OSError,ValueError,TypeError):
        sys.exit('Private fixture context did not match a reviewed local engine.')
    sha, scratch = ctx['source'], ctx['scratch']
elif len(sys.argv)==1 and all(os.environ.get(k)==v for k,v in expected.items()) and re.fullmatch('[a-f0-9]{40}',sha):
    scratch = os.environ['RUNNER_TEMP']
else:
    sys.exit('Use the dedicated hosted preview or explicit attested private fixture mode.')
sandbox_env = None


def docker(*args, env=None, check=True, timeout=70, data=None):
    r = subprocess.run(DOCKER+list(args), env=env if env is not None else sandbox_env,
                       input=data, capture_output=True, timeout=timeout)
    if check and r.returncode:
        raise RuntimeError(f'{args[0]} failed: {r.stderr[-3500:].decode(errors="replace")}')
    return r


def docker_text(*args):
    return docker(*args).stdout.decode().strip()



def seed_timeline(db):
    # Minimal synthetic projection of a prior publisher's private SQLite rows;
    # equivalent timestamp controls share one known saved generation.
    db.executescript("""
        CREATE TABLE player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,nickname TEXT,
            experience INTEGER,pmc_raids INTEGER,scav_raids INTEGER,pmc_survived INTEGER,
            pmc_deaths INTEGER,pmc_kills INTEGER,killed_pmc INTEGER,lifetime_pvp_hours INTEGER);
        CREATE TABLE progression_snapshots(id INTEGER PRIMARY KEY,mode TEXT,cycle_id TEXT,aid INTEGER,
            profile_updated_at INTEGER,local_date TEXT,experience INTEGER,pmc_raids INTEGER,level INTEGER,
            pmc_survived INTEGER,pmc_deaths INTEGER,pmc_kills INTEGER,killed_pmc INTEGER,stats_json TEXT,
            series_id INTEGER,hours INTEGER,prestige INTEGER,longest_win_streak INTEGER,achievements TEXT);
        CREATE TABLE progression_intervals(id INTEGER,mode TEXT,cycle_id TEXT,aid INTEGER,from_snapshot_id INTEGER,
            to_snapshot_id INTEGER,local_date TEXT,ended_at INTEGER,elapsed_days INTEGER,status TEXT,experience INTEGER,
            pmc_raids INTEGER,scav_raids INTEGER,pmc_survived INTEGER,pmc_deaths INTEGER,pmc_kills INTEGER,killed_pmc INTEGER,
            tempo_score REAL,form_score REAL);
        CREATE TABLE progression_personal_revisions(mode TEXT,cycle_id TEXT,aid INTEGER,revision INTEGER);
        CREATE TABLE progression_population_current(mode TEXT,cycle_id TEXT,generation INTEGER);
        CREATE TABLE progression_population_generations(mode TEXT,cycle_id TEXT,generation INTEGER,
            generated_at INTEGER,payload TEXT);
        INSERT INTO progression_population_current VALUES('seasonal','timeline-fixture',41);
    """)
    starts = 1577836800000  # 2020-01-01 UTC
    observed = starts + 30*86400000
    payload = {'metrics':{}, 'riskBaselines':[], 'achievementBaseline':{'seasonStartsAt':starts,
               'achievements':[{'id':'synthetic-season-rare','owners':15,'eligibleN':102,
                                'timestampOwners':15,'samplePct':15,'unlockDayP20':20}]}}
    db.execute("INSERT INTO progression_population_generations VALUES('seasonal','timeline-fixture',41,?,?)",
               (observed,json.dumps(payload)))
    early = starts + 86400000
    for aid, timestamp in enumerate((hex(early), [[str(early)]], early, [1,2]), start=1):
        db.execute("INSERT INTO player_profiles VALUES('seasonal','timeline-fixture',?,'Synthetic fixture',3000,30,3,15,15,60,15,100)",(aid,))
        db.execute("""INSERT INTO progression_snapshots VALUES(?,'seasonal','timeline-fixture',?,?,'2020-01-31',
                   3000,30,10,15,15,60,15,'{"pmcKilledPmc":15,"pvpStatsKnown":true}',1,100,0,2,?)""",
                   (aid,aid,observed,json.dumps([{'id':'synthetic-season-rare','unlockedAt':timestamp}])))


def seed_saved_regular_profile(db):
    # Distinct persistent synthetic profile; keep Timeline's Seasonal rows
    # untouched. This is the index/shape the real native worker queries.
    db.executescript("""
        ALTER TABLE progression_snapshots ADD COLUMN captured_at INTEGER;
        ALTER TABLE progression_snapshots ADD COLUMN upstream_updated_at INTEGER;
        CREATE INDEX idx_progression_snapshots_identity_time
            ON progression_snapshots(mode,cycle_id,aid,profile_updated_at DESC);
    """)
    now=int(time.time()*1000)
    stats={'nickname':'NativeSiteFixture','level':25,'experience':10000,'pmcRaids':30,
           'hoursPlayed':100,'pmcKdRatio':2,'pmcSurvivalRate':0.5,
           'pvpStatsKnown':True,'pvpStatsVersion':1,'pvpStatsParserVersion':1000}
    db.execute("""INSERT INTO progression_snapshots
        (id,mode,cycle_id,aid,profile_updated_at,captured_at,upstream_updated_at,series_id,achievements,stats_json)
        VALUES(2100,'regular','persistent',2100,?,?,?,1,'[]',?)""",
        (now,now,now,json.dumps(stats)))


def verify_timeline(request, expect):
    for aid,early in ((1,True),(2,True),(3,True),(4,False)):
        path=f'/api/progression/timeline?mode=seasonal&cycle=timeline-fixture&aid={aid}'
        body=json.loads(expect(request(path),200))
        assert body['comparison']['generation']==41,(aid,'unexpected comparison publication')
        assert ('ach_early' in body['risk']['staticReasons']) is early,(aid,'legacy achievement parity')



def fixture(root):
    data = root/'sqlite'
    data.mkdir(mode=0o777)
    data.chmod(0o777)
    for name in ('players','progression','bans','admin-analytics','community-reports','average-publications',
                 'leaderboards','system-metrics'):
        file = data/(name+'.db')
        with sqlite3.connect(file) as db:
            db.execute('CREATE TABLE fixture(marker TEXT)')
            if name == 'progression':
                seed_timeline(db)
                seed_saved_regular_profile(db)
            elif name == 'admin-analytics':
                db.executescript("""
                    CREATE TABLE axis_archive_state(id INTEGER PRIMARY KEY, updated_at INTEGER, complete INTEGER);
                    INSERT INTO axis_archive_state VALUES(1,1797240000000,1);
                    CREATE TABLE axis_league_snapshot(id INTEGER PRIMARY KEY,payload TEXT);
                    CREATE TABLE axis_archive_seasons(id INTEGER PRIMARY KEY,payload TEXT);
                    INSERT INTO axis_archive_seasons VALUES(1,'[{"id":"current","startsAt":0}]');
                    CREATE TABLE axis_archive_matches(number INTEGER PRIMARY KEY,payload TEXT);
                    CREATE TABLE axis_match_kda(match_number INTEGER,discord_id TEXT,kills INTEGER,deaths INTEGER,assists INTEGER);
                    CREATE TABLE axis_google_accounts(google_sub TEXT PRIMARY KEY, name TEXT);
                    CREATE TABLE axis_match_roles(google_sub TEXT PRIMARY KEY, role TEXT NOT NULL);
                    CREATE TABLE axis_kda_editors(google_sub TEXT PRIMARY KEY);
                """)
                value = {'number':1,'time':1797240000000,'queueId':'1343726040421367842','winner':0,
                         'teams':[{'players':[{'id':'synthetic-a','name':'Synthetic A'}]},
                                  {'players':[{'id':'synthetic-b','name':'Synthetic B'}]}]}
                db.execute('INSERT INTO axis_archive_matches VALUES(1,?)',(json.dumps(value),))
        file.chmod(0o666)
    return data


def write_env(path, values):
    path.write_text(''.join(f'{k}={v}\n' for k,v in values.items()))
    path.chmod(0o600)
    return str(path)


class SocketBytes:
    def __init__(self, value):
        self.value = value
    def makefile(self, *_):
        return io.BytesIO(self.value)



def verify_idle_contract(html):
    scripts = re.findall(rb'<script\b[^>]*type="module"[^>]*>(.*?)</script>', html, re.S)
    guard, = [body for body in scripts if b'window.requestIdleCallback = bounded' in body]
    node = shutil.which('node')
    assert node and len(guard) <= 4096
    probe = r"""
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
const guard=readFileSync(0,"utf8");
const hooks=[];
function install(window){
  hooks.length=0;
  runInNewContext(guard,{window,document:{addEventListener(name,fn,opts){
    assert.equal(name,"DOMContentLoaded"); assert.equal(opts.once,true); hooks.push(fn);
  }}},{timeout:200});
}
const absent={};
install(absent);
assert.equal("requestIdleCallback" in absent,false);
assert.equal(hooks.length,0);
const wake=[];
const partial={requestIdleCallback:undefined,setTimeout(fn,delay){
  assert.equal(delay,0); wake.push(fn); return 77;
}};
install(partial);
let done=0;
assert.equal(partial.requestIdleCallback(()=>done++),77);
assert.equal(partial.requestIdleCallback,undefined);
assert.equal(done,0); wake.shift()(); assert.equal(done,1);
install(partial); hooks[0]();
assert.equal(partial.requestIdleCallback,undefined);
const native=function(fn,opts){
  assert.equal(this,full); assert.equal(opts.timeout,500); wake.push(fn); return 91;
};
const full={requestIdleCallback:native};
install(full);
assert.equal(full.requestIdleCallback(()=>done++),91);
assert.equal(full.requestIdleCallback,native);
wake.shift()(); assert.equal(done,2);
console.log("SSR idle bootstrap: absent and callable behavior preserved; non-callable API hydrates via timer");
"""
    result = subprocess.run([node, '--input-type=module', '-e', probe], input=guard,
                            env={'PATH':'/usr/bin:/bin','LANG':'C'}, capture_output=True, timeout=5)
    assert result.returncode == 0, result.stderr[-3500:].decode(errors='replace')
    print(result.stdout.strip().decode(), flush=True)


def axis_cookie(secret, *, admin):
    # This is scoped to the generated key of this disposable fixture.
    assert re.fullmatch('[a-f0-9]{96}', secret)
    def encoded(value):
        return base64.urlsafe_b64encode(json.dumps(value).encode()).rstrip(b'=')
    now = int(time.time())
    unsigned = encoded({'alg':'HS256'}) + b'.' + encoded(
        {'sub':'999' if admin else 'synthetic-nonadmin','iat':now,'exp':now+150})
    signature = hmac.digest(secret.encode(),unsigned,hashlib.sha256)
    return 'session=' + (unsigned + b'.' + base64.urlsafe_b64encode(signature).rstrip(b'=')).decode()


def axis_editor_wire(host, origin, cookie, subject):
    assert host in SITE_HOSTS
    assert origin in ('https://'+host,'https://unrelated.example.invalid')
    assert cookie is None or re.fullmatch(r'session=[A-Za-z0-9._-]+',cookie)
    assert re.fullmatch(r'fixture-editor-[0-6]', subject)
    body = json.dumps({'subject':subject,'enabled':True,'role':'player'},separators=(',',':')).encode()
    return ('POST /api/admin/axis-league/editors HTTP/1.1\r\n'
            f'Host: {host}\r\nOrigin: {origin}\r\n'
            'User-Agent: synthetic-origin-check\r\nCF-Connecting-IP: 192.0.2.10\r\n'
            'Accept: application/json\r\nContent-Type: application/json\r\n'
            + (f'Cookie: {cookie}\r\n' if cookie else '')
            + f'Content-Length: {len(body)}\r\nConnection: close\r\n\r\n').encode() + body


def verify_axis_www(request, expect, database, secret):
    admin, other = axis_cookie(secret,admin=True), axis_cookie(secret,admin=False)
    for i, host in enumerate(SITE_HOSTS):
        subject = f'fixture-editor-{i}'
        answer = json.loads(expect(request(axis_editor_wire(host,'https://'+host,admin,subject)),200))
        assert answer.get('ok') is True and any(row.get('subject')==subject and row.get('role')=='player'
                                               for row in answer['editors'])
    host = 'www.tarkovstats.online'
    for i, (origin, cookie, status) in enumerate((
        ('https://'+host,None,401),('https://'+host,other,403),
        ('https://unrelated.example.invalid',admin,403),
    ),4):
        expect(request(axis_editor_wire(host,origin,cookie,f'fixture-editor-{i}')),status)
    with closing(sqlite3.connect(database.resolve().as_uri()+'?mode=ro', uri=True)) as db:
        saved = db.execute('SELECT google_sub,role FROM axis_match_roles ORDER BY google_sub').fetchall()
        assert saved == [(f'fixture-editor-{i}','player') for i in range(4)]
        assert db.execute('SELECT count(*) FROM axis_kda_editors').fetchone()==(0,)


def verify_admin_www(request, expect, database, secret):
    admin, other = axis_cookie(secret,admin=True), axis_cookie(secret,admin=False)
    def notice_wire(host, origin, cookie, title):
        assert host in SITE_HOSTS and origin in {'https://'+name for name in SITE_HOSTS} | {'https://unrelated.example.invalid'}
        assert cookie is None or re.fullmatch(r'session=[A-Za-z0-9._-]+',cookie)
        assert re.fullmatch(r'native-www-notice-[0-6]', title)
        body=json.dumps({'action':'create_notification','title':title,'body':'Synthetic only',
                         'href':'/about','language':'en','level':'info'},separators=(',',':')).encode()
        return ('POST /api/admin/support HTTP/1.1\r\n'
                f'Host: {host}\r\nOrigin: {origin}\r\n'
                'User-Agent: synthetic-origin-check\r\nCF-Connecting-IP: 192.0.2.10\r\n'
                'Accept: application/json\r\nContent-Type: application/json\r\n'
                + (f'Cookie: {cookie}\r\n' if cookie else '')
                + f'Content-Length: {len(body)}\r\nConnection: close\r\n\r\n').encode()+body
    for i, host in enumerate(SITE_HOSTS):
        title=f'native-www-notice-{i}'
        answer=json.loads(expect(request(notice_wire(host,'https://'+host,admin,title)),200))
        assert any(row.get('title')==title and row.get('body')=='Synthetic only' for row in answer['notifications'])
    host='www.tarkovstats.online'
    for i,(origin,cookie,status,reason) in enumerate((
        ('https://'+host,None,401,'Unauthorized'),('https://'+host,other,403,'Forbidden'),
        ('https://www.tarkovstats.ru',admin,403,'Invalid origin'),
    ),4):
        answer=json.loads(expect(request(notice_wire(host,origin,cookie,f'native-www-notice-{i}')),status))
        assert answer=={'error':reason}
    with closing(sqlite3.connect(database.resolve().as_uri()+'?mode=ro', uri=True)) as db:
        observed=db.execute('SELECT title,body FROM support_notifications ORDER BY title').fetchall()
        assert observed==[(f'native-www-notice-{i}','Synthetic only') for i in range(4)]


def verify_oauth_canonical(request, expect):
    canonical='tarkovstats.ru'
    start='/api/auth/google'
    for host in SITE_HOSTS:
        status,body,headers=request(host,start+'?returnTo=%2Fabout')
        expect((status,body),307)
        assert headers.get('Cache-Control')=='no-store'
        redirect=urlsplit(headers.get('Location',''))
        cookies=headers.get_all('Set-Cookie') or []
        if host!=canonical:
            assert redirect.geturl()=='https://'+canonical+start and not cookies
            continue
        assert redirect.scheme=='https' and redirect.netloc=='accounts.google.com'
        params=parse_qs(redirect.query)
        assert params.get('redirect_uri')==['https://'+canonical+start+'/callback']
        state,=params['state']
        assert re.fullmatch(r'[a-f0-9]{8}(?:-[a-f0-9]{4})-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}',state) and len(cookies)==1
        cookie,=cookies
        attrs=cookie.lower().split('; ')
        assert (cookie.startswith('oauth_state='+state+';') and 'secure' in attrs
                and 'httponly' in attrs and 'samesite=lax' in attrs
                and not any(attr.startswith('domain=') for attr in attrs))
    status,body,headers=request(canonical,start+'/callback?code=synthetic&state=unpaired')
    expect((status,body),307)
    assert headers.get('Location')=='https://'+canonical+'/?auth_error=invalid_state'
    # Login has no user-selected redirect destination. Keep the separately
    # supported relative returnTo for the language handler intact.
    for target,wanted in (('/about?tab=fixture','/about?tab=fixture'),('https://unused.invalid/','/')):
        query=urlencode({'lang':'en','returnTo':target})
        status,body,headers=request('www.tarkovstats.online','/api/language?'+query)
        expect((status,body),303)
        assert headers.get('Location')==wanted


def verify_site_documents(request, expect, secret):
    # Family-specific module paths distinguish a real native document from
    # a shared shell or another page returning the same HTTP status.
    public_docs=(
        ('/','home'),('/about','arena'),('/community','community'),('/leaderboard','leaderboard'),
        ('/compare','compare'),('/population','population'),('/population/regular','population'),
        ('/population/pve','population'),('/population/arena','arena'),('/population/pvp-season','population'),
        ('/player/2100','player'),('/player/regular/2100','player'),('/player/pve/2100','player'),
        ('/player/arena/2100','player'),('/player/pvp-season/2100?cycle=timeline-fixture','player'),
        ('/profile','account'),('/support','support'),
    )
    assets=set()
    pattern=rb'(?:src|href)="(/_rust/(?:arena|client/[a-z]+)/[a-f0-9]{64}/[a-zA-Z0-9_.-]+[.](?:js|css|wasm|webp))"'
    auth=axis_cookie(secret,admin=True)
    other=axis_cookie(secret,admin=False)
    admin_asset=None

    def document(host,path,lang,family,cookie=None):
        status,body,headers=request(host,path,lang=lang,cookie=cookie)
        expect((status,body),200)
        assert headers.get('Content-Type','').startswith('text/html')
        assert b'<html lang="'+lang.encode()+b'"' in body and b'/_next/' not in body,(host,path)
        paths={value.decode() for value in re.findall(pattern,body)}
        prefix='/_rust/arena/' if family=='arena' else f'/_rust/client/{family}/'
        assert any(p.startswith(prefix) and p.endswith('.js') for p in paths),(host,path,'wrong native page')
        return paths,headers

    for host,lang in (('tarkovstats.ru','ru'),('tarkovstats.online','en')):
        for path,family in public_docs:
            found,headers=document(host,path,lang,family)
            assert all('/_rust/client/admin/' not in p for p in found)
            assets.update(found)
            if path=='/profile':
                assert headers.get('Cache-Control')=='private, no-store'
        found,headers=document(host,'/admin?tab=showcase',lang,'admin',auth)
        assert headers.get('Cache-Control')=='private, no-store'
        assert headers.get('X-Robots-Tag')=='noindex, nofollow'
        selected,={p for p in found if p.startswith('/_rust/client/admin/')}
        assert admin_asset is None or admin_asset==selected
        admin_asset=selected
        assets.update(found-{selected})
    assert admin_asset and 10<=len(assets)<=32
    # Fetch real bytes once per distinct generated path, including the shared
    # Wasm (bounded at the native package's compiled size limit plus headers).
    for path in sorted(assets):
        status,body,headers=request('tarkovstats.ru',path,limit=9*1024*1024 if path.endswith('.wasm') else 1052672)
        expect((status,body),200)
        assert body and headers.get('ETag')=='"'+hashlib.sha256(body).hexdigest()+'"',path
        assert headers.get('Cache-Control')=='public, max-age=31536000, immutable',path
        if path.endswith('.wasm'):
            assert headers.get('Content-Type')=='application/wasm' and body.startswith(b'\x00asm')
    assert any(p.endswith('.wasm') for p in assets)

    status,body,headers=request('tarkovstats.ru',admin_asset,cookie=auth)
    expect((status,body),200)
    assert body and headers.get('Cache-Control')=='private, no-store'
    assert headers.get('ETag')=='"'+hashlib.sha256(body).hexdigest()+'"'
    for cookie in (None,other):
        for path in ('/admin',admin_asset):
            status,body,headers=request('tarkovstats.ru',path,cookie=cookie)
            expect((status,body),404)
            assert headers.get('Cache-Control')=='private, no-store' and b'/_rust/client/admin/' not in body

    # Admission and the real data endpoint must serve a matching stored
    # synthetic player, independently of whether SSR's 150ms overview fits.
    path='/api/player/profile?mode=regular&aid=2100'
    status,body,headers=request('tarkovstats.ru',path,accept='application/json')
    saved=json.loads(expect((status,body),200))
    assert saved['identity']['aid']==2100 and saved['capture']['status']=='stored'
    assert saved['stats']['nickname']=='NativeSiteFixture'
    status,body,headers=request('tarkovstats.online','/average?mode=pve&x=1&x=2')
    expect((status,body),308)
    assert headers.get('Location')=='/population?mode=pve&x=1&x=2'
    print(f'Production-shaped complete native documents: {len(public_docs)} per language, protected admin, {len(assets)} immutable actual assets, stored profile and URL parity.',flush=True)


with tempfile.TemporaryDirectory(prefix='tk-site-target-', dir=scratch) as tmp:
    root = Path(tmp)
    if private:
        sandbox_env = docker_environment(root)
    name = 'tk-site-'+secrets.token_hex(6)
    network, volume, caddy = name+'-net', name+'-db', name+'-caddy'
    fixture_image = name+':exact'
    trusted, direct = name+'-trusted', name+'-direct'
    alias = 'origin-preview'
    compose_file = str(Path('ops/docker-compose.rust-site-target.yml').resolve())
    empty_project(docker,name)
    image = docker_text('image','inspect','--format','{{.Id}}',IMAGE_TAG)
    assert re.fullmatch('sha256:[a-f0-9]{64}',image)
    assert docker_text('image','inspect','--format','{{index .Config.Labels "org.opencontainers.image.revision"}}',image)==sha
    if private:
        fixture_image=image  # never retag or remove a preloaded private image
    if private and image != ctx['image']:
        raise Rejected('private fixture tag changed during preparation')
    axis_secret = secrets.token_hex(48)
    site_env = write_env(root/'site.env', {
        'RUST_ABOUT_CONTACT_ADDRESS':'help@example.invalid', 'SECURITY_TXT_CONTACT':'security@example.invalid',
        'AUTH_SECRET':axis_secret, 'ADMIN_GOOGLE_SUB':'999',
        'COMMUNITY_REVIEW_ENABLED':'true', 'COMMUNITY_HELPER_ENABLED':'false',
        'HELPER_COOKIE_SECRET':secrets.token_hex(32),
        'PUBLIC_BASE_URL':'https://tarkovstats.ru', 'GOOGLE_CLIENT_ID':'synthetic-client-only',
        'SEASONAL_ENABLED':'true', 'SEASONAL_CYCLE_ID':'timeline-fixture', 'SEASONAL_STARTS_AT':'2020-01-01',
        'SEASONAL_COLLECTION_SOURCE':'operator', 'SEASONAL_UPSTREAM_CONTRACT':'direct_profile',
        'SEASONAL_PROFILE_URL_TEMPLATE':'https://players.tarkov.dev/pvp-season/{aid}.json',
        'RUST_SUPPORT_GITHUB_URL':'https://github.com/example-fixture/project',
        'RUST_SUPPORT_DISCORD_URL':'https://discord.gg/example-fixture',
    })
    proxy_key = secrets.token_bytes(32)
    admission_env = write_env(root/'admission.env', {
        'PROFILE_ADMISSION_PROXY_KEY':proxy_key.hex(), 'PROFILE_CHALLENGE_SIGNING_KEY':secrets.token_hex(32),
        'TURNSTILE_SITE_KEY':'synthetic-site-key-only', 'TURNSTILE_SECRET_KEY':'synthetic-secret-key-only',
    })
    tag = base64.urlsafe_b64encode(hmac.digest(proxy_key,b'tarkovstats-profile-admission-proxy-v1',hashlib.sha256)).rstrip(b'=').decode()
    caddy_env = write_env(root/'caddy.env', {'PROFILE_ADMISSION_PROXY_TAG':tag,'GOMEMLIMIT':'128MiB'})
    overlay = root/'scope.json'
    overlay.write_text(json.dumps({'services':{svc:{'labels':{LABEL:name}} for svc in APP}}))
    env = {**(sandbox_env if private else os.environ),'TARKOVSTATS_NATIVE_IMAGE':fixture_image,'TARKOVSTATS_NATIVE_SITE_ENV':site_env,
           'TARKOVSTATS_NATIVE_ADMISSION_ENV':admission_env,'TARKOVSTATS_NATIVE_NETWORK':network,
           'TARKOVSTATS_NATIVE_VOLUME':volume}
    def compose(*args, check=True, timeout=100):
        return docker('compose','--project-name',name,'--file',compose_file,'--file',str(overlay),*args,env=env,check=check,timeout=timeout)
    def request(probe, host, path, *, accept='text/html', user_agent='synthetic-origin-check',
                spoof=False, with_headers=False):
        result = docker('exec',probe,'/bin/bash','-ec',
            'exec 3<>/dev/tcp/' + alias + '/8080; printf "GET %s HTTP/1.1\r\nHost: %s\r\n'
            'User-Agent: %s\r\nCF-Connecting-IP: %s\r\nAccept: %s\r\nX-Profile-Proxy-Auth: fixture-untrusted\r\n'
            'Connection: close\r\n\r\n" "$1" "$2" "$3" "$4" "$5" >&3; head -c 1048577 <&3',
            'request',path,host,user_agent,str(trusted_ip if spoof else '192.0.2.10'),accept,timeout=6)
        assert len(result.stdout)<=1048576
        response = http.client.HTTPResponse(SocketBytes(result.stdout))
        response.begin()
        data=response.read()
        return (response.status,data,response.headers) if with_headers else (response.status,data)
    def scoped_request(wire, limit):
        # Cookie-bearing synthetic requests use stdin, never arguments or logs.
        assert 8192<=limit<=9*1024*1024
        result=docker('exec','-i',trusted,'/bin/bash','-ec',
            'exec 3<>/dev/tcp/' + alias + '/8080; cat >&3; head -c "$1" <&3',
            'request',str(limit+1),data=wire,timeout=10)
        assert len(result.stdout)<=limit
        response=http.client.HTTPResponse(SocketBytes(result.stdout))
        response.begin()
        return response.status,response.read(),response.headers
    def private_mutation(wire):
        status,body,headers=scoped_request(wire,8192)
        assert headers.get('Cache-Control')=='no-store'
        return status,body
    def site_document(host,path,*,lang='ru',cookie=None,accept='text/html',limit=524288):
        assert host in SITE_HOSTS and lang in ('ru','en')
        assert accept in ('text/html','application/json')
        assert re.fullmatch(r'/[a-zA-Z0-9/_.?=&-]*',path) and len(path)<=256
        assert cookie is None or re.fullmatch(r'session=[A-Za-z0-9._-]+',cookie)
        cookie_header=f'Cookie: lang={lang}' + ('; '+cookie if cookie else '')
        return scoped_request((f'GET {path} HTTP/1.1\r\nHost: {host}\r\n'
            'User-Agent: synthetic-origin-check\r\nCF-Connecting-IP: 192.0.2.10\r\n'
            f'Accept: {accept}\r\n{cookie_header}\r\nConnection: close\r\n\r\n').encode(),limit)
    def expect(result, code):
        global hits
        assert result[0]==code,(result[0],code,result[1][:250])
        hits+=1
        return result[1]
    hits = 0
    data = fixture(root)
    tagged = False
    try:
        # Docker Hub supplies only the exact pinned Caddy package. It runs with
        # --pull never afterwards; no service has egress or a host port.
        if private:
            docker('image','inspect',CADDY)
        else:
            docker('pull','--platform','linux/amd64',CADDY)
        if not private:
            assert docker('image','inspect',fixture_image,check=False).returncode != 0
            docker('tag',image,fixture_image)
            tagged = True
        docker('network','create','--internal','--label',f'{LABEL}={name}',network)
        assert inspect_owned(docker,'network',network,name)
        assert docker_text('network','inspect','--format','{{.Internal}}',network) == 'true'
        common = ['run','-d','--pull','never','--network',network,'--label',f'{LABEL}={name}','--read-only','--cap-drop','ALL',
                  '--security-opt','no-new-privileges','--pids-limit','128']
        for probe in (trusted,direct):
            docker(*common,'--name',probe,'--entrypoint','/bin/sleep',image,'infinity')
        # Docker can assign a subnet automatically, but then may refuse --ip
        # on join. Read the actual isolated peer and trust just that address.
        def peer(probe):
            spec = json.loads(docker_text('inspect',probe))[0]
            attached = spec['NetworkSettings']['Networks']
            assert set(attached)=={network}
            return ipaddress.IPv4Address(attached[network]['IPAddress'])
        trusted_ip = peer(trusted)
        assert trusted_ip != peer(direct)
        docker('volume','create','--label',f'{LABEL}={name}','--driver','local','--opt','type=none','--opt','o=bind','--opt',f'device={data}',volume)
        assert inspect_owned(docker,'volume',volume,name)
        raw = Path('ops/Caddyfile.rust-site-target').read_text()
        source = re.search(r'trusted_proxies static (.+)$',raw,re.M)
        denial = re.search(r'@directOnline not remote_ip (.+)$',raw,re.M)
        assert source and denial and source[1]==denial[1] and raw.count(source[1])==2
        tuned = raw.replace(source[1],f'{trusted_ip}/32')
        tuned = tuned.replace('{','{\n admin off\n persist_config off\n auto_https off\n',1)
        tuned = re.sub(r'^tarkovstats\.(ru|online), www\.tarkovstats\.\1 \{',
            lambda m:f'http://tarkovstats.{m[1]}:8080, http://www.tarkovstats.{m[1]}:8080 {{',tuned,flags=re.M)
        assert tuned.count(':8080')==4
        startup = root/'Caddyfile'
        startup.write_text(tuned)
        normalized = json.loads(compose('config','--format','json').stdout)
        assert set(normalized['services'])==set(APP)
        for spec in normalized['services'].values():
            assert spec['image']==fixture_image and spec['pull_policy']=='never' and spec['read_only'] and not spec.get('ports')
        compose('up','-d','--wait','--wait-timeout','45',*APP)
        for svc in APP:
            instance = compose('ps','-q',svc).stdout.decode().strip()
            deployed = docker_text('inspect','--format','{{.Image}}',instance)
            assert docker_text('image','inspect','--format','{{.Id}}',deployed)==image
            compose('exec','-T',svc,'/bin/bash','-ec','test "$(id -u)" = 1001; ! command -v node')
        log = compose('logs','site-native')
        assert b'native_worker_contract' in log.stdout+log.stderr
        command = ['exec','-T','site-native','/app/tarkov-backend']
        backup = json.loads(compose(*command,'archive-sqlite-backup-set','--cutover-inventory',
                            '/data','/tmp/backup-preview','0').stdout)
        assert backup['inventoryVersion']==3 and backup['absent']==['achievement-tempo']
        restored = json.loads(compose(*command,'restore-sqlite-backup-set',
                              '/tmp/backup-preview','/tmp/restore-preview','0').stdout)
        assert restored['inventoryVersion']==3 and restored['absent']==['achievement-tempo']
        assert len(restored['databases'])==8 and 'system-metrics' in restored['databases']
        compose('exec','-T','site-native','/bin/bash','-ec',
                'test -s /tmp/restore-preview/system-metrics.db; test ! -e /tmp/restore-preview/achievement-tempo.db')
        print('Published v3 synthetic inventory to scratch, restored eight native DBs; tempo explicitly absent',flush=True)
        docker(*common,'--name',caddy,'--network-alias',alias,'--cap-add','NET_BIND_SERVICE',
               '--tmpfs','/tmp','--tmpfs','/config','--tmpfs','/data',
               '--volume',f'{startup}:/etc/caddy/Caddyfile:ro','--env-file',caddy_env,
               '--entrypoint','caddy',CADDY,'run','--config','/etc/caddy/Caddyfile','--adapter','caddyfile')
        def ready():
            for _ in range(40):
                try:
                    if request(trusted,'tarkovstats.online','/healthz')[0]==200:
                        return
                except (RuntimeError, subprocess.TimeoutExpired, http.client.HTTPException):
                    pass
                time.sleep(.2)
            raise RuntimeError('private Caddy fixture did not reach native serving')
        ready()
        for host in SITE_HOSTS:
            about = expect(request(trusted,host,'/about'),200)
            assert b'/_next/' not in about
            if host == SITE_HOSTS[0]:
                verify_idle_contract(about)
            axis = json.loads(expect(request(trusted,host,'/api/axis-league/statistics?season=current'),200))
            assert axis['totals']['matches']==1 and axis['totals']['players']==2
            expect(request(trusted,host,'/.env'),404)
            expect(request(trusted,host,'/__health'),404)
            expect(request(trusted,host,'/internal/profile-admission'),404)
            # /player has no subject in this fixture; 404 HTML proves native
            # serving got past admission, not a 404 returned by admission.
            body = expect(request(trusted,host,'/player'),404)
            assert b'<html' in body,(host,'missing native HTML with Accept text/html',len(body))
            api_body = expect(request(trusted,host,'/player',accept='application/json'),404)
            assert b'<html' not in api_body,(host,'unexpected native HTML for API Accept')
            expect(request(trusted,host,'/player',user_agent='Firefox/123.0 synthetic'),403)
            if host.endswith('.online'):
                expect(request(direct,host,'/player',spoof=True),403)
        verify_axis_www(private_mutation,expect,data/'admin-analytics.db',axis_secret)
        verify_admin_www(private_mutation,expect,data/'admin-analytics.db',axis_secret)
        verify_oauth_canonical(lambda host,path:request(trusted,host,path,with_headers=True),expect)
        verify_site_documents(site_document,expect,axis_secret)
        verify_timeline(lambda path:request(trusted,'tarkovstats.online',path,accept='application/json'),expect)
        compose('stop','profile-admission-native')
        expect(request(trusted,'tarkovstats.online','/player'),502)
        expect(request(direct,'tarkovstats.online','/player'),403)
        expect(request(trusted,'tarkovstats.online','/api/axis-league/statistics'),200)
        compose('stop','site-native')
        expect(request(trusted,'tarkovstats.online','/api/axis-league/statistics'),502)
        compose('up','-d','--wait','--wait-timeout','45',*APP)
        docker('restart',caddy)
        ready()
        expect(request(trusted,'tarkovstats.online','/api/axis-league/statistics'),200)
        print(f'{hits} production-shaped synthetic assertions passed at {sha}; local tested OCI ID {image}',flush=True)
    except (Exception, KeyboardInterrupt):
        # Only logs from this random isolated project and synthetic env.
        for diagnostic in (
            lambda:compose('ps','--all',check=False,timeout=12),
            lambda:compose('logs','--no-color','--tail','50',*APP,check=False,timeout=12),
            lambda:docker('logs','--tail','50',caddy,check=False,timeout=12) if inspect_owned(docker,'container',caddy,name) else None,
        ):
            try:
                result = diagnostic()
                if result is None:
                    continue
                print((result.stdout+result.stderr)[-7000:].decode(errors='replace'),flush=True)
            except subprocess.TimeoutExpired:
                print('fixture diagnostics timed out',flush=True)
        raise
    finally:
        for cname in (trusted,direct,caddy):
            if inspect_owned(docker,'container',cname,name):
                docker('container','rm','-f',cname,check=False)
        # Compose only addresses resources with our new random project label.
        compose('down','--timeout','5',check=False)
        if inspect_owned(docker,'volume',volume,name):
            docker('volume','rm',volume,check=False)
        if inspect_owned(docker,'network',network,name):
            docker('network','rm',network,check=False)
        if tagged:
            still=docker('image','inspect','--format','{{.Id}}',fixture_image,check=False)
            if still.returncode==0 and still.stdout.decode().strip()==image:
                docker('image','rm',fixture_image,check=False)
