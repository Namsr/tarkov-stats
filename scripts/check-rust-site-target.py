#!/usr/bin/env python3
"""Check the proposed Caddy origin against real binaries on synthetic loopback data."""
import argparse
import base64
import contextlib
import hashlib
import hmac
import http.client
import json
import os
from pathlib import Path
import re
import socket
import sqlite3
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--caddy', required=True, type=Path)
parser.add_argument('--runtime', required=True, type=Path)
parser.add_argument('--compose-config', required=True, type=Path,
                    help='docker compose config --format json rendered with synthetic env files')
a = parser.parse_args()
a.caddy = a.caddy.resolve(strict=True)
a.runtime = a.runtime.resolve(strict=True)
backend = a.runtime / 'bin/tarkov-backend'
worker = a.runtime / 'bin/tarkov-cohort-worker'
production_file = Path(__file__).resolve().parents[1] / 'ops/Caddyfile.rust-site-target'
roles = json.loads(a.compose_config.read_text())['services']
assert set(roles) == {'site-native', 'profile-admission-native'}
assert all(not x.get('ports') and x['pull_policy'] == 'never' for x in roles.values())
assert roles['site-native']['image'] == roles['profile-admission-native']['image']
assert not roles['profile-admission-native'].get('volumes')
assert roles['profile-admission-native']['command'] == ['serve-profile-admission']


def port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def request(where, path, host='tarkovstats.ru', source='127.0.0.1', method='GET', headers=None):
    con = http.client.HTTPConnection('127.0.0.1', where, timeout=1.5, source_address=(source, 0))
    try:
        con.request(method, path, headers={'Host': host, 'Accept': 'text/html', **(headers or {})})
        r = con.getresponse()
        return r.status, r.read(1_048_576)
    finally:
        con.close()


@contextlib.contextmanager
def process(args, log, **kw):
    with log.open('wb') as stream:
        p = subprocess.Popen([str(x) for x in args], stdout=stream, stderr=subprocess.STDOUT, **kw)
        try:
            yield p
        except BaseException:
            print(log.read_text(errors='replace')[-3500:])
            raise
        finally:
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()


def ready(p, call):
    for _ in range(100):
        if p.poll() is not None:
            raise RuntimeError(f'process exited: {p.returncode}')
        try:
            if call()[0] == 200:
                return
        except (ConnectionError, OSError):
            pass
        time.sleep(.04)
    raise RuntimeError('timed out waiting for fixture health')


with tempfile.TemporaryDirectory(prefix='tarkov-target-fixture-') as name:
    root = Path(name)
    site_port, admission_port, proxy_port = port(), port(), port()
    data = root / 'data'
    data.mkdir()
    nice = root / 'bin'
    nice.mkdir()
    (nice / 'nice').symlink_to('/usr/bin/nice')

    # Only use known rollout switches, never copy a developer or production env.
    approved_env = re.compile(r'(RUST_[A-Z_]+_ENABLED|[A-Z_]+_UPSTREAM|NODE_ENV|RUST_REQUIRE_COHORT_CONTRACT)')
    app_env = {k:v for k,v in roles['site-native']['environment'].items() if approved_env.fullmatch(k)}
    dbs = {k:data / Path(v).name for k,v in roles['site-native']['environment'].items() if k.endswith('SQLITE_PATH')}
    app_env.update({k:str(v) for k,v in dbs.items()})
    for db in dbs.values():
        with sqlite3.connect(db) as c:
            c.execute('CREATE TABLE marker(t TEXT)')
    with sqlite3.connect(dbs['ADMIN_ANALYTICS_SQLITE_PATH']) as c:
        c.executescript("""
        CREATE TABLE axis_archive_state(id INTEGER PRIMARY KEY, updated_at INTEGER, complete INTEGER);
        INSERT INTO axis_archive_state VALUES(1,1797240000000,1);
        CREATE TABLE axis_league_snapshot(id INTEGER PRIMARY KEY,payload TEXT);
        CREATE TABLE axis_archive_seasons(id INTEGER PRIMARY KEY,payload TEXT);
        INSERT INTO axis_archive_seasons VALUES(1,'[{"id":"current","startsAt":0}]');
        CREATE TABLE axis_archive_matches(number INTEGER PRIMARY KEY,payload TEXT);
        CREATE TABLE axis_match_kda(match_number INTEGER,discord_id TEXT,kills INTEGER,deaths INTEGER,assists INTEGER);
        """)
        game = {'number':1,'time':1797240000000,'queueId':'1343726040421367842','winner':0,
                'teams':[{'players':[{'id':'synthetic-a','name':'Synthetic A'}]},
                         {'players':[{'id':'synthetic-b','name':'Synthetic B'}]}]}
        c.execute('INSERT INTO axis_archive_matches VALUES(1,?)', (json.dumps(game),))
    app_env.update(PATH=str(nice), HOME=name, RUST_API_BIND=f'127.0.0.1:{site_port}',
                   RUST_COHORT_BIN=str(worker), RUST_ABOUT_CONTACT_ADDRESS='help@example.invalid',
                   SECURITY_TXT_CONTACT='security@example.invalid',
                   AUTH_SECRET='fixture-key-not-used-by-production'*2, ADMIN_GOOGLE_SUB='1001',
                   RUST_SUPPORT_GITHUB_URL='https://github.com/example-fixture/project',
                   RUST_SUPPORT_DISCORD_URL='https://discord.gg/example-fixture',
                   AXIS_NATIVE_ONNX_LIBRARY=str(a.runtime/'native/libonnxruntime.so.1.30.0'),
                   AXIS_NATIVE_VIPS_LIBRARY=str(a.runtime/'native/libvips-cpp.so.8.18.7'),
                   AXIS_NATIVE_OCR_ASSETS=str(a.runtime/'assets/axis-ocr'),
                   HTTP_PROXY='http://127.0.0.1:1', HTTPS_PROXY='http://127.0.0.1:1',
                   ALL_PROXY='http://127.0.0.1:1', NO_PROXY='localhost,127.0.0.1')
    proxy_secret = bytes.fromhex('01' * 32)
    tag = base64.urlsafe_b64encode(hmac.digest(proxy_secret, b'tarkovstats-profile-admission-proxy-v1', hashlib.sha256)).rstrip(b'=').decode()
    admission_env = dict(PATH='', HOME=name, PROFILE_ADMISSION_BIND=f'127.0.0.1:{admission_port}',
                         PROFILE_ADMISSION_PROXY_KEY=proxy_secret.hex(),
                         PROFILE_CHALLENGE_SIGNING_KEY='02'*32,
                         PROFILE_CHALLENGE_HOSTS=roles['profile-admission-native']['environment']['PROFILE_CHALLENGE_HOSTS'],
                         TURNSTILE_SITE_KEY='synthetic-site-key-only',
                         TURNSTILE_SECRET_KEY='synthetic-secret-key-only',
                         HTTPS_PROXY='http://127.0.0.1:1')
    proxy_env = dict(PATH='', HOME=name, XDG_CONFIG_HOME=name, XDG_DATA_HOME=name, GOMEMLIMIT='128MiB',
                     PROFILE_ADMISSION_PROXY_TAG=tag)
    raw = production_file.read_text()
    source_trust = re.search(r'trusted_proxies static (.+)$',raw,re.M)
    direct_trust = re.search(r'@directOnline not remote_ip (.+)$',raw,re.M)
    assert source_trust and direct_trust and source_trust[1] == direct_trust[1]
    fixture = raw.replace(source_trust[1], '127.0.0.2/32')
    fixture = fixture.replace('site-native:3001', f'127.0.0.1:{site_port}').replace(
        'profile-admission-native:3119', f'127.0.0.1:{admission_port}')
    fixture = fixture.replace('{', '{\n admin off\n persist_config off\n auto_https off\n default_bind 127.0.0.1\n',1)
    fixture = re.sub(r'^tarkovstats\.(ru|online), www\.tarkovstats\.\1 \{',
                      lambda m:f'http://tarkovstats.{m[1]}:{proxy_port}, http://www.tarkovstats.{m[1]}:{proxy_port} {{', fixture, flags=re.M)
    assert fixture.count(f':{proxy_port}') == 4
    startup = root / 'Caddyfile'
    startup.write_text(fixture)
    subprocess.run([a.caddy, 'validate', '--config', startup, '--adapter', 'caddyfile'],
                   env=proxy_env, check=True, capture_output=True)
    caddy_cmd = [a.caddy, 'run', '--config', startup, '--adapter', 'caddyfile']
    caddy_args = {'env':proxy_env}
    checks = 0

    def assert_status(actual, expected):
        global checks
        assert actual[0] == expected, (actual[0], expected, actual[1][:250])
        checks += 1
        return actual[1]

    with process([backend,'serve-profile-admission'], root/'admission.log', env=admission_env) as admit:
        ready(admit, lambda:request(admission_port,'/__health','localhost'))
        with process(caddy_cmd, root/'origin.log', **caddy_args) as caddy:
            with process([backend], root/'native.log', cwd=a.runtime, env=app_env) as app:
                ready(app, lambda:request(site_port,'/healthz'))
                ready(caddy, lambda:request(proxy_port,'/healthz'))
                for host in ('tarkovstats.ru','www.tarkovstats.ru','tarkovstats.online','www.tarkovstats.online'):
                    trusted = '127.0.0.2' if host.endswith('.online') else '127.0.0.1'
                    via = lambda path,**kw:request(proxy_port,path,host,trusted,**kw)
                    assert_status(via('/healthz'),200)
                    html = assert_status(via('/about'),200)
                    assert b'<html' in html and b'/_next/' not in html
                    axis = json.loads(assert_status(via('/api/axis-league/statistics?season=current'),200))
                    assert axis['totals']['matches'] == 1 and axis['totals']['players'] == 2, host
                    for private in ('/__health','/internal/profile-admission','/.env'):
                        assert_status(via(private),404)
                    assert_status(via('/api/player/profile?aid='),400)
                    # Normal profile passes the authenticated admission preflight.
                    allowed = assert_status(via('/player', headers={'X-Profile-Proxy-Auth':'not-the-configured-tag'}),404)
                    assert b'<html' in allowed, 'an unauthenticated admission denial is not a native HTML response'
                    deny = assert_status(request(admission_port,'/internal/profile-admission',host,
                                             headers={'X-Profile-Client-IP':'127.0.0.1'}),404)
                    assert b'<html' not in deny
                    assert_status(via('/player', headers={'User-Agent':'Firefox/123.0 synthetic fixture'}),403)
                    if host.endswith('.online'):
                        assert_status(request(proxy_port,'/healthz',host,headers={'CF-Connecting-IP':'127.0.0.2'}),403)
                        assert_status(request(proxy_port,'/player',host),403)
                assert 'native_worker_contract' in (root/'native.log').read_text()
            for host,source in [('tarkovstats.ru','127.0.0.1'),('tarkovstats.online','127.0.0.2')]:
                assert_status(request(proxy_port,'/api/axis-league/statistics',host,source),502)
        with process([backend], root/'native-restarted.log', cwd=a.runtime, env=app_env) as app:
            ready(app, lambda:request(site_port,'/healthz'))
            with process(caddy_cmd, root/'origin-restarted.log', **caddy_args) as caddy:
                ready(caddy, lambda:request(proxy_port,'/healthz'))
                assert_status(request(proxy_port,'/api/axis-league/statistics','tarkovstats.online','127.0.0.2'),200)
                admit.terminate()
                admit.wait(timeout=10)
                assert_status(request(proxy_port,'/player','tarkovstats.online','127.0.0.2'),502)
                assert_status(request(proxy_port,'/player','tarkovstats.online','127.0.0.1'),403)
                assert_status(request(proxy_port,'/api/axis-league/statistics','tarkovstats.online','127.0.0.2'),200)
    print(f'{checks} route assertions passed: all hosts, origin guard, private health, typed admission, native AXIS, failure and restart')
