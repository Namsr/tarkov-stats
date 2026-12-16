import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import http2 from 'node:http2';
import net from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import test from 'node:test';

// Run against the production Caddy version, without Docker or the live VPS:
// CADDY_BIN=/path/to/caddy npm run test:ops
const caddy = process.env.CADDY_BIN;

test('Caddy rejects excess HTTP/2 requests across sites and releases timed-out slots', {
  skip: !caddy && 'Set CADDY_BIN to run the Caddy integration check',
  timeout: 60_000,
}, async (t) => {
  const shadowEnabled = process.env.PROFILE_BOT_SHADOW !== 'false';
  const dir = await mkdtemp(join(tmpdir(), 'caddy-overload-'));
  let child;
  let client;
  let closed;
  const held = new Set();
  let active = 0;
  let peak = 0;
  let received = 0;
  let lastUpstreamSocket;
  const upstream = http.createServer((req, res) => {
    res.setHeader("Server", "test-upstream");
    res.setHeader("Via", "test-upstream");
    received++;
    lastUpstreamSocket = req.socket;
    active++;
    peak = Math.max(peak, active);
    res.once('close', () => { active--; held.delete(res); });
    if (req.url === '/reset') req.socket.destroy();
    else if (req.url === '/admin?fixture=application-503') res.writeHead(503).end('application unavailable');
    else if (['/echo', '/api/admin/axis-league/match-stats', '/api/axis-league/match-submission', '/api/integrations/discord/axis-submission'].includes(req.url)) {
      let body = '';
      req.setEncoding('utf8');
      req.on('data', (chunk) => { body += chunk; });
      req.on('end', () => res.end(body));
    }
    else if (req.url === '/hold' || req.url === '/stall' || /^\/player\/(regular|pve|arena|seasonal)\/hold(?:\?|$)/.test(req.url)) held.add(res);
    else {
      res.setHeader('Content-Type', 'application/json');
      res.end(JSON.stringify({ ip: req.headers['x-real-ip'], requestId: req.headers['x-request-id'] }));
    }
  });
  // Match the advertised Next.js timeout without Node's optional grace buffer.
  upstream.keepAliveTimeout = 5000;
  upstream.keepAliveTimeoutBuffer = 0;
  // Stand-in for ops/profile-challenge.mjs: the integration test checks the
  // Caddy wiring, while the service's own decisions live in its unit suite.
  const admissions = [];
  const admissionsServer = http.createServer((req, res) => {
    const uri = req.headers['x-forwarded-uri'] ?? '';
    admissions.push({ method: req.method, uri, ip: req.headers['x-profile-client-ip'] });
    if (uri.includes('admission=deny')) return res.writeHead(429, { 'Retry-After': '7' }).end();
    if (uri.includes('admission=challenge')) {
      return res.writeHead(302, { Location: `/__profile-check?return=${encodeURIComponent(uri)}` }).end();
    }
    res.writeHead(204).end();
  });
  admissionsServer.listen(0, '127.0.0.1');
  await once(admissionsServer, 'listening');
  t.after(async () => {
    client?.destroy();
    if (child) {
      child.kill();
      await closed;
    }
    admissionsServer.closeAllConnections();
    await new Promise((resolve) => admissionsServer.close(resolve));
    const stopped = new Promise((resolve) => upstream.close(resolve));
    upstream.closeAllConnections();
    await stopped;
    await rm(dir, { recursive: true, force: true });
  });
  upstream.listen(0, '127.0.0.1');
  await once(upstream, 'listening');
  const portProbe = net.createServer();
  portProbe.listen(0, '127.0.0.1');
  await once(portProbe, 'listening');
  const port = portProbe.address().port;
  await new Promise((resolve) => portProbe.close(resolve));

  const upstreamPort = upstream.address().port;
  // Adapt the actual production source first; only network addresses and the
  // certificate issuer change for the local test. Keep all proxy limits intact.
  const source = await readFile('ops/Caddyfile', 'utf8');
  execFileSync(caddy, ['adapt', '--config', 'ops/Caddyfile', '--adapter', 'caddyfile'], {
    stdio: 'pipe', timeout: 10_000, windowsHide: true,
  });
  const config = source.replace('{', `{
    admin off
    persist_config off
    local_certs
    skip_install_trust
    auto_https disable_redirects
    default_bind 127.0.0.1`)
    .replace('servers {', 'servers {\n        protocols h1 h2')
    .replaceAll('web:3000', `127.0.0.1:${upstream.address().port}`)
    .replace(/^tarkovstats\.ru, www\.tarkovstats\.ru \{/m,
      `https://tarkovstats.ru:${port}, https://www.tarkovstats.ru:${port} {`)
    .replace(/^tarkovstats\.online, www\.tarkovstats\.online \{/m,
      `https://tarkovstats.online:${port}, https://www.tarkovstats.online:${port} {`);
  const file = join(dir, 'Caddyfile');
  await writeFile(file, config);
  child = spawn(caddy, ['run', '--config', file, '--adapter', 'caddyfile'], {
    cwd: dir, windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
    env: { ...process.env, PROFILE_BOT_SHADOW: String(shadowEnabled), PROFILE_CHALLENGE_UPSTREAM: `127.0.0.1:${admissionsServer.address().port}`, ARENA_UI_UPSTREAM: `127.0.0.1:${upstreamPort}`, HOME_SHOWCASE_API_UPSTREAM: `127.0.0.1:${upstreamPort}`, LEADERBOARD_API_UPSTREAM: `127.0.0.1:${upstreamPort}`, SEASONAL_API_UPSTREAM: `127.0.0.1:${upstreamPort}`, GOMEMLIMIT: '192MiB', APPDATA: dir, XDG_DATA_HOME: dir, XDG_CONFIG_HOME: dir },
  });
  let logs = '';
  const profileLogs = [];
  const accessLogs = [];
  let partial = '';
  child.stderr.on('data', (chunk) => {
    logs = (logs + chunk).slice(-12_000);
    const lines = (partial + chunk).split('\n');
    partial = lines.pop();
    for (const line of lines) {
      try {
        const entry = JSON.parse(line);
        if (entry.event === 'profile_access_v1') profileLogs.push(entry);
        if (entry.logger?.startsWith('http.log.access')) accessLogs.push(entry);
      } catch { /* Caddy may emit an unstructured startup diagnostic. */ }
    }
  });
  closed = once(child, 'close');
  const deadline = Date.now() + 10_000;
  while (true) {
    assert.equal(child.exitCode, null, logs);
    const ready = await new Promise((resolve) => {
      const socket = net.connect(port, '127.0.0.1');
      socket.once('connect', () => { socket.destroy(); resolve(true); });
      socket.once('error', () => resolve(false));
    });
    if (ready) break;
    assert.ok(Date.now() < deadline, logs);
    await delay(50);
  }
  // The listener opens before the local TLS certificates finish provisioning.
  while (true) {
    client = http2.connect(`https://127.0.0.1:${port}`, {
      rejectUnauthorized: false, servername: 'tarkovstats.ru',
    });
    try { await once(client, 'connect'); break; }
    catch {
      client.destroy();
      assert.ok(Date.now() < deadline, logs);
      await delay(100);
    }
  }
  function request(path = '/', host = 'tarkovstats.ru', method = 'GET', body, extraHeaders = {}) {
    return new Promise((resolve, reject) => {
      const stream = client.request({ ':path': path, ':authority': `${host}:${port}`, ':method': method,
        authorization: 'Bearer private-test-token', cookie: 'session=private-test-cookie',
        'x-request-id': 'forged-private-request-id',
        'x-real-ip': '203.0.113.7', 'cf-connecting-ip': '203.0.113.8', ...extraHeaders });
      let headers;
      let responseBody = '';
      stream.on('response', (value) => { headers = value; });
      stream.setEncoding('utf8');
      stream.on('data', (chunk) => { responseBody += chunk; });
      stream.on('error', (error) => reject(new Error(`${host}${path}: ${logs.slice(-3000)}`, { cause: error })));
      stream.on('end', () => resolve({ status: headers?.[':status'], headers, body: responseBody }));
      stream.end(body);
    });
  }
  const normal = await request();
  assert.equal(normal.status, 200);
  assert.equal(JSON.parse(normal.body).ip, '127.0.0.1', 'untrusted IP headers must stay ignored');
  assert.equal(normal.headers.server, undefined);
  assert.match(normal.headers['strict-transport-security'], /max-age=31536000/);
  t.diagnostic('ordinary request and client IP handling passed');
  const photoPayload = 'x'.repeat(300 * 1024);
  const uploaded = await request('/api/admin/axis-league/match-stats', 'tarkovstats.ru', 'POST', photoPayload);
  assert.equal(uploaded.status, 200, 'photo POST permits a body above the ordinary 256KB limit');
  for (const path of ['/api/axis-league/match-submission', '/api/integrations/discord/axis-submission']) {
    assert.equal((await request(path, 'tarkovstats.ru', 'POST', photoPayload)).status, 200, `${path} permits screenshot JSON`);
    assert.equal((await request(path, 'tarkovstats.ru', 'PUT', photoPayload)).status, 413, `${path} keeps the ordinary limit outside POST`);
  }
  assert.equal(uploaded.body, photoPayload);
  assert.equal((await request('/echo', 'tarkovstats.ru', 'POST', photoPayload)).status, 413, 'other writes retain the small body limit');
  assert.equal((await request('/api/admin/axis-league/match-stats', 'tarkovstats.ru', 'PUT', photoPayload)).status, 413, 'only photo POST gets the larger limit');
  assert.equal((await request('/api/admin/axis-league/match-stats', 'tarkovstats.ru', 'POST', 'x'.repeat(14 * 1024 * 1024 + 1))).status, 413, 'photo requests remain bounded at the proxy');

  const beforeIdlePost = received;
  assert.equal((await request('/', 'tarkovstats.ru', 'POST')).status, 200);
  const idleSocket = lastUpstreamSocket;
  const idleStarted = Date.now();
  let idleClosedAfter = Infinity;
  idleSocket.once('close', () => { idleClosedAfter = Date.now() - idleStarted; });
  await delay(5200);
  assert.ok(idleClosedAfter < 4800,
    `Caddy must retire the idle socket before the upstream's 5s timeout; closed after ${idleClosedAfter}ms`);
  assert.equal((await request('/', 'tarkovstats.ru', 'POST')).status, 200);
  assert.notEqual(lastUpstreamSocket, idleSocket, 'POST must use a fresh upstream connection');
  assert.equal(received, beforeIdlePost + 2, 'POST after upstream idle timeout must be handled exactly once');
  const beforePostReset = received;
  assert.equal((await request('/reset', 'tarkovstats.ru', 'POST')).status, 502);
  assert.equal(received, beforePostReset + 1, 'a POST accepted by upstream must never be retried after reset');
  const beforeEmpty = received;
  const emptyPaths = ['/api/player/profile', '/api/player/profile?aid=',
    '/api/player/profile?mode=pve', '/api/player/profile?%61id=',
    '/api/player/profile?aid=&aid=123', '/api/player/profile?aid'];
  for (const host of ['tarkovstats.ru', 'tarkovstats.online']) {
    for (const path of emptyPaths) {
      const response = await request(path, host);
      assert.equal(response.status, 400, `${host}${path}`);
      assert.equal(response.headers['cache-control'], 'no-store');
      assert.equal(response.headers['content-type'], 'application/json');
      assert.match(JSON.parse(response.body).error, /Invalid account ID/);
    }
  }
  assert.equal(received, beforeEmpty, 'empty IDs must never reach Next or consume its rate limit');
  const passedPaths = ['/api/player/profile?aid=123&aid=',
    '/api/player/profile?%61id=%31%32%33',
    '/api/player/profile?aid=123&mode=pve&secret=private-query',
    '/api/player/profile?aid=https%3A%2F%2Ftarkov.dev%2Fplayers%2Fregular%2F456%3Ftoken%3Dprivate-query',
    '/api/player/profile?aid=not-an-id-private-query'];
  const forwardedIds = [];
  for (const path of passedPaths) {
    const response = await request(path);
    assert.equal(response.status, 200, path);
    forwardedIds.push(JSON.parse(response.body).requestId);
  }
  const logDeadline = Date.now() + 3000;
  while (profileLogs.length < emptyPaths.length * 2 + passedPaths.length && Date.now() < logDeadline) await delay(10);
  assert.equal(profileLogs.length, emptyPaths.length * 2 + passedPaths.length, 'profile access logging must not sample');
  const identityLogs = profileLogs.slice(-passedPaths.length);
  assert.deepEqual(identityLogs.map((entry) => entry.request_id), forwardedIds);
  assert.ok(new Set(profileLogs.map((entry) => entry.request_id)).size === profileLogs.length);
  assert.ok(forwardedIds.every((id) => /^[0-9a-f-]{36}$/i.test(id)), 'Caddy must overwrite the client request ID');
  assert.deepEqual(identityLogs.map((entry) => String(entry.aid)), ['123', '123', '123', '456', 'none']);
  assert.equal(identityLogs[2].mode, 'pve');
  assert.equal(identityLogs[4].aid_state, 'unparsed');
  for (const entry of profileLogs) {
    assert.ok(Number.isFinite(entry.ts));
    assert.equal(entry.request.uri, undefined);
    assert.equal(entry.request.headers, undefined);
    assert.equal(entry.resp_headers, undefined);
    assert.equal(JSON.stringify(entry).includes('private-'), false);
  }
  assert.ok(profileLogs.slice(0, emptyPaths.length * 2).every((entry) => entry.status === 400 && String(entry.aid) === 'none'));
  t.diagnostic('empty IDs rejected before Next; every profile request logged with safe identity fields');
  // A desktop browser UA without all three Fetch Metadata headers is the
  // incident signature; Googlebot and mobile WebViews must stay exempt.
  const desktopChrome = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36';
  for (const host of ['tarkovstats.ru', 'tarkovstats.online']) {
    for (const path of ['/player/regular/123', '/api/player/profile?aid=123']) {
      assert.equal((await request(path, host, 'GET', undefined, { 'user-agent': desktopChrome })).status, 403,
        `${host}${path} must reject a browser UA without Fetch Metadata`);
    }
  }
  assert.equal((await request('/player/regular/123', 'tarkovstats.online', 'HEAD', undefined, { 'user-agent': desktopChrome })).status, 403,
    'HEAD must not bypass the browser check');
  const browserPasses = [
    ['/player/regular/123', 'tarkovstats.ru', { 'user-agent': desktopChrome, 'sec-fetch-site': 'none' }],
    ['/player/regular/123', 'tarkovstats.online', { 'user-agent': desktopChrome, 'sec-fetch-mode': 'navigate' }],
    ['/api/player/profile?aid=123', 'tarkovstats.online', { 'user-agent': desktopChrome, 'sec-fetch-user': '?1' }],
    ['/player/regular/123', 'tarkovstats.online', { 'user-agent': `${desktopChrome} Googlebot/2.1` }],
    ['/player/regular/123', 'tarkovstats.online', { 'user-agent': 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Mobile Safari/537.36' }],
    ['/leaderboard', 'tarkovstats.online', { 'user-agent': desktopChrome }],
  ];
  for (const [path, host, headers] of browserPasses) {
    assert.equal((await request(path, host, 'GET', undefined, headers)).status, 200, `${host}${path} must stay available`);
  }
  // The challenge service owns the 429/challenge decisions; Caddy must pass
  // them through unchanged and always ask with GET + the original URI.
  assert.equal((await request('/player/regular/123', 'tarkovstats.ru')).status, 200);
  const limited = await request('/player/regular/123?admission=deny', 'tarkovstats.ru');
  assert.equal(limited.status, 429);
  assert.equal(limited.headers['retry-after'], '7');
  const challenged = await request('/player/regular/123?admission=challenge', 'tarkovstats.online');
  assert.equal(challenged.status, 302);
  assert.match(challenged.headers.location, /^\/__profile-check\?return=%2Fplayer%2Fregular%2F123/);
  assert.equal(admissions.at(-1).method, 'GET');
  assert.equal(admissions.at(-1).ip, '127.0.0.1');
  assert.equal(admissions.at(-1).uri, '/player/regular/123?admission=challenge');
  assert.equal((await request('/player/regular/123', 'tarkovstats.ru', 'HEAD')).status, 200);
  assert.equal(admissions.at(-1).method, 'GET', 'HEAD admission is evaluated as a GET');
  assert.equal(admissions.at(-1).uri, '/player/regular/123');
  t.diagnostic('fake desktop browsers rejected; admission 429/302 pass through with the original URI');
  const beforeShadow = accessLogs.length;
  const chrome = { 'user-agent': 'Mozilla/5.0 Chrome/116.0.0.0 Safari/537.36' };
  const shadowCases = [
    ['/player/regular/123?secret=private-query', 'tarkovstats.online', 'GET', chrome, 403],
    ['/api/player/profile?aid=123', 'www.tarkovstats.online', 'GET', chrome, 403],
    ['/player/regular/123', 'tarkovstats.online', 'GET', { ...chrome, 'sec-fetch-mode': 'navigate' }, 200],
    ['/player/regular/123', 'tarkovstats.online', 'GET', { ...chrome, 'sec-fetch-site': 'none' }, 200],
    ['/player/regular/123', 'tarkovstats.online', 'GET', { 'user-agent': `${chrome['user-agent']} Googlebot` }, 200],
    ['/player/regular/123', 'tarkovstats.online', 'GET', { 'user-agent': `Android ${chrome['user-agent']}` }, 200],
    ['/player/regular/123', 'tarkovstats.online', 'GET', { 'user-agent': 'HeadlessChrome/151.0.0.0' }, 403],
    ['/player/regular/123', 'tarkovstats.online', 'GET', { ...chrome, rsc: '1', 'next-router-prefetch': '1' }, 403],
    ['/player/regular/123', 'tarkovstats.online', 'HEAD', chrome, 403],
    ['/player/regular/123', 'tarkovstats.ru', 'GET', chrome, 403],
    ['/leaderboard', 'tarkovstats.online', 'GET', chrome, 200],
    ['/api/player/profile?aid=987654', 'tarkovstats.ru', 'GET', chrome, 403],
  ];
  for (const [path, host, method, headers, status] of shadowCases) {
    assert.equal((await request(path, host, method, undefined, headers)).status, status, `${host}${path}`);
  }
  const shadowDeadline = Date.now() + 3000;
  while (!profileLogs.some((entry) => String(entry.aid) === '987654') && Date.now() < shadowDeadline) await delay(10);
  assert.ok(profileLogs.some((entry) => String(entry.aid) === '987654'));
  const shadowWindow = accessLogs.slice(beforeShadow);
  assert.equal(shadowWindow.length, shadowEnabled ? 8 : 2, 'only existing profile logs and scoped shadow logs should be emitted');
  assert.deepEqual(shadowWindow.filter((entry) => entry.profile_bot_shadow_v1).map((entry) => [entry.profile_bot_shadow_route, entry.profile_bot_shadow_v1]), shadowEnabled ? [
    ['player_page', 'missing_fetch_metadata'],
    ['profile_api', 'missing_fetch_metadata'],
    ['player_page', 'no_match'],
    ['player_page', 'no_match'],
    ['player_page', 'no_match'],
    ['player_page', 'no_match'],
    ['player_page', 'headless'],
  ] : []);
  for (const entry of shadowWindow) {
    assert.equal(entry.request.uri, undefined);
    assert.equal(entry.request.headers, undefined);
    assert.equal(entry.resp_headers, undefined);
    assert.doesNotMatch(JSON.stringify(entry), /private-|Mozilla|HeadlessChrome|Googlebot/);
  }
  t.diagnostic(`profile bot shadow logging ${shadowEnabled ? 'enabled' : 'disabled'}; proxy responses unchanged`);
  const beforePost = received;
  assert.equal((await request('/api/player/profile', 'tarkovstats.ru', 'POST')).status, 200);
  assert.equal(received, beforePost + 1, 'unsupported-method handling must remain with Next, preserving 405/OPTIONS');
  const beforeScans = received;
  const privatePaths = ['/.env', '/.env.production', '/config/.env.local', '/.git/HEAD',
    '/%2egit/config', '/.GIT/config', '/.aws/credentials', '/.ssh/id_rsa',
    '/.terraform/terraform.tfstate', '/terraform.tfstate.backup', '/wp-config.php',
    '/docker-compose.yml', '/docker-compose.prod.yaml'];
  for (const host of ['tarkovstats.ru', 'tarkovstats.online']) {
    for (const path of privatePaths) {
      assert.equal((await request(path, host)).status, 404, `${host}${path}`);
    }
  }
  assert.equal(received, beforeScans, 'scans must never consume backend capacity');
  for (const path of ['/healthz', '/api/player/search?nickname=test', '/player/regular/1',
    '/compare', '/.well-known/security.txt', '/.well-known/acme-challenge/fixture',
    '/_next/static/chunk.js', '/config.json', '/environment', '/.github-logo.svg']) {
    assert.equal((await request(path)).status, 200, `public route ${path}`);
  }
  t.diagnostic('26 private-file scans bypassed the backend; public paths still pass');
  assert.equal((await request('/reset')).status, 502, 'a reset upstream connection must fail only that request');
  const afterReset = await Promise.all([
    request('/leaderboard'),
    request('/_next/static/fixture.js', 'tarkovstats.online'),
  ]);
  assert.ok(afterReset.every((r) => r.status === 200), 'one upstream reset must not block either site or static assets');
  t.diagnostic('both sites respond immediately after one upstream connection reset');
  // Background prefetch uses a lower threshold on the SAME upstream counter.
  // It must stop before ordinary navigation and API requests lose capacity.
  const prefetchHeaders = { rsc: '1', 'next-router-prefetch': '1' };
  const prefetched = [];
  for (let i = 0; i < 8; i++) {
    prefetched.push(request('/hold', i % 2 ? 'tarkovstats.online' : 'tarkovstats.ru', 'GET', undefined, prefetchHeaders));
    const accepted = Date.now() + 2000;
    while (held.size < i + 1 && Date.now() < accepted) await delay(10);
    assert.equal(held.size, i + 1);
  }
  const beforePrefetchOverflow = received;
  assert.equal((await request('/hold', 'tarkovstats.ru', 'GET', undefined, prefetchHeaders)).status, 503);
  assert.equal((await request('/player/regular/hold', 'tarkovstats.online', 'GET', undefined, prefetchHeaders)).status, 503, 'profile prefetch must retain the stricter threshold of 8');
  assert.equal((await request('/api/leaderboard', 'tarkovstats.online', 'GET', undefined, prefetchHeaders)).status, 503, 'default leaderboard routing must retain the prefetch threshold');
  assert.equal(received, beforePrefetchOverflow, 'excess prefetch must not reach Next');
  assert.equal((await request('/healthz')).status, 200);
  assert.equal((await request('/leaderboard', 'tarkovstats.online')).status, 200);
  assert.equal((await request('/api/player/search?nickname=test')).status, 200);
  // Ordinary RSC navigation must retain the full budget; one spoofed header is
  // insufficient to turn a document request into speculative work.
  assert.equal((await request('/leaderboard', 'tarkovstats.ru', 'GET', undefined, { rsc: '1' })).status, 200);
  assert.equal((await request('/leaderboard', 'tarkovstats.ru', 'GET', undefined, { 'next-router-prefetch': '1' })).status, 200);
  for (const res of held) res.end('released');
  assert.ok((await Promise.all(prefetched)).every((r) => r.status === 200));
  assert.equal((await request('/', 'tarkovstats.ru', 'GET', undefined, prefetchHeaders)).status, 200);
  t.diagnostic('prefetch stops at 8 shared requests while navigation, health and APIs remain available');
  // Profile bursts stop at half the shared capacity on either domain. Include
  // ordinary RSC navigation and HEAD: neither may bypass profile admission.
  const profilePending = [];
  const modes = ['regular', 'pve', 'arena', 'seasonal'];
  for (let i = 0; i < 16; i++) {
    profilePending.push(request(`/player/${modes[i % modes.length]}/hold?fixture=1`,
      i % 2 ? 'tarkovstats.online' : 'tarkovstats.ru', i === 15 ? 'HEAD' : 'GET', undefined,
      i === 12 ? { rsc: '1' } : {}));
    const accepted = Date.now() + 2000;
    while (held.size < i + 1 && Date.now() < accepted) await delay(10);
    assert.equal(held.size, i + 1);
  }
  const beforeProfileOverflow = received;
  for (const host of ['tarkovstats.ru', 'tarkovstats.online']) {
    for (const path of ['/player', '/player/', '/player/regular/1', '/player/pve/1',
      '/player/arena/1', '/player/seasonal/1', '/player/%72egular/1']) {
      assert.equal((await request(path, host)).status, 503, `${host}${path} shares profile admission`);
    }
  }
  assert.equal((await request('/player/regular/1', 'tarkovstats.ru', 'HEAD')).status, 503);
  assert.equal((await request('/player/arena/1', 'tarkovstats.ru', 'GET', undefined, { rsc: '1' })).status, 503);
  assert.equal(received, beforeProfileOverflow, 'excess profile documents must never reach Next');
  for (const path of ['/', '/healthz', '/api/player/profile?aid=123', '/api/player/search?nickname=test',
    '/leaderboard', '/_next/static/fixture.js', '/playerish']) {
    assert.equal((await request(path)).status, 200, `${path} remains available during a profile burst`);
  }
  assert.equal((await request('/player/regular/1', 'tarkovstats.ru', 'POST')).status, 200,
    'profile admission is limited to read-only page requests');
  // The remaining 16 slots belong to the same 32-request budget, not a second
  // independent pool. Show that ordinary requests can actually occupy them.
  const reservedPending = [];
  for (let i = 0; i < 16; i++) {
    reservedPending.push(request('/hold', i % 2 ? 'tarkovstats.online' : 'tarkovstats.ru'));
    const accepted = Date.now() + 2000;
    while (held.size < 17 + i && Date.now() < accepted) await delay(10);
    assert.equal(held.size, 17 + i);
  }
  assert.equal((await request('/healthz')).status, 503, 'the combined pool still stops at 32');
  for (const res of held) res.end('released');
  assert.ok((await Promise.all([...profilePending, ...reservedPending])).every((r) => r.status === 200));
  assert.equal((await request('/player/regular/1')).status, 200, 'profile capacity recovers after release');
  t.diagnostic('profile bursts stop at 16 shared requests and leave 16 ordinary slots available');
  const pending = [];
  for (let i = 0; i < 32; i++) {
    pending.push(request('/hold', i % 2 ? 'tarkovstats.online' : 'tarkovstats.ru'));
    const accepted = Date.now() + 2000;
    while (held.size < i + 1 && Date.now() < accepted) await delay(10);
    assert.equal(held.size, i + 1);
  }
  // Ordinary work also counts against the prefetch threshold: it is not a
  // second independent pool with eight additional slots.
  const beforeSharedProfiles = received;
  assert.equal((await request('/player/regular/1')).status, 503, 'ordinary work also counts against profile admission');
  assert.equal(received, beforeSharedProfiles);
  const beforeSharedPrefetch = received;
  assert.equal((await request('/hold', 'tarkovstats.online', 'GET', undefined, prefetchHeaders)).status, 503);
  assert.equal(received, beforeSharedPrefetch);
  const before = received;
  t.diagnostic('32 pending requests accepted across both sites');
  const overflowStarted = Date.now();
  const rejected = await Promise.all(Array.from({ length: 64 }, (_, i) =>
    request('/', i % 2 ? 'tarkovstats.online' : 'tarkovstats.ru')));
  assert.ok(rejected.every((r) => r.status === 503), 'overflow must fail promptly');
  assert.ok(rejected.every((r) => /max-age=31536000/.test(r.headers['strict-transport-security'])));
  assert.ok(Date.now() - overflowStarted < 1500, 'admission control must reject excess requests without a retry queue');
  assert.equal(received, before, 'overflow must never reach the backend');
  assert.equal(peak, 32, 'both domains must share the upstream budget');
  t.diagnostic('64 excess requests rejected without reaching the backend');
  const sessionHeaders = { cookie: 'theme=dark; session=testHeader.testPayload.testSignature; lang=ru' };
  const immediateReadStarted = Date.now();
  const ordinaryAdminResponses = await Promise.all([
    request('/admin', 'tarkovstats.online', 'GET', undefined, sessionHeaders),
    request('/admin', 'tarkovstats.ru', 'POST', undefined, sessionHeaders),
    request('/admin', 'tarkovstats.ru', 'GET', undefined, { ...prefetchHeaders, ...sessionHeaders }),
    request('/admin', 'tarkovstats.ru', 'GET', undefined, { cookie: '' }),
    request('/admin', 'tarkovstats.ru'),
    request('/admin', 'tarkovstats.ru', 'GET', undefined, { cookie: 'other_session=testHeader.testPayload.testSignature' }),
    request('/api/admin/system-metrics', 'tarkovstats.ru'),
  ]);
  assert.ok(ordinaryAdminResponses.every((response) => response.status === 503));
  assert.ok(Date.now() - immediateReadStarted < 1500, 'only .ru admin page reads wait for capacity');
  assert.equal(received, before);

  const adminOverloadStarted = Date.now();
  const adminOverflow = await request('/admin?domain=tarkovstats.ru', 'tarkovstats.ru', 'GET', undefined, sessionHeaders);
  assert.equal(adminOverflow.status, 503, 'sustained overload still fails');
  assert.ok(Date.now() - adminOverloadStarted >= 1800 && Date.now() - adminOverloadStarted < 4000,
    'an overloaded admin page waits only briefly for capacity');
  assert.equal(received, before, 'a timed-out admission attempt must not reach the application');

  const adminReads = [
    request('/admin?domain=tarkovstats.ru', 'tarkovstats.ru', 'GET', undefined, sessionHeaders),
    request('/admin/', 'www.tarkovstats.ru', 'HEAD', undefined, sessionHeaders),
  ];
  await delay(250);
  assert.equal(received, before, 'waiting admin reads must still honor the shared limit');
  held.values().next().value.end('released');
  assert.ok((await Promise.all(adminReads)).every((response) => response.status === 200),
    'an admin read should recover when a slot becomes available');
  assert.equal(received, before + adminReads.length, 'each recovered read must reach the backend once');
  assert.equal(peak, 32, 'admin reads must not raise the shared concurrency limit');

  for (const res of held) res.end('released');
  assert.ok((await Promise.all(pending)).every((r) => r.status === 200));
  assert.equal((await request()).status, 200, 'capacity returns without a restart');
  const beforeAdminFailure = received;
  const adminFailure = await request('/admin?fixture=application-503', 'tarkovstats.ru', 'GET', undefined, sessionHeaders);
  assert.equal(adminFailure.status, 503);
  assert.equal(adminFailure.body, 'application unavailable');
  assert.equal(received, beforeAdminFailure + 1, 'a 503 returned by the application must not be retried');
  t.diagnostic('capacity recovered after releasing the pending requests');
  const started = Date.now();
  const stalled = await request('/stall');
  assert.equal(stalled.status, 504, 'an upstream withholding headers must time out');
  assert.match(stalled.headers['strict-transport-security'], /max-age=31536000/);
  assert.ok(Date.now() - started >= 19_000 && Date.now() - started < 25_000);
  const afterTimeout = await Promise.all([request(), request('/', 'tarkovstats.online')]);
  assert.ok(afterTimeout.every((r) => r.status === 200), 'a timed-out request must release capacity without blocking either site');
  // Reproduce a Compose replacement gap without stopping the proxy. A POST body
  // must remain intact and reach the application only once after TCP can connect.
  let stopped = new Promise((resolve) => upstream.close(resolve));
  upstream.closeAllConnections();
  await stopped;
  const beforeRecovery = received;
  const recoveryStarted = Date.now();
  const restart = setTimeout(() => upstream.listen(upstreamPort, '127.0.0.1'), 650);
  try {
    const payload = 'profile-update-body-'.repeat(2048);
    const recovered = await Promise.all([request(), request('/echo', 'tarkovstats.online', 'POST', payload)]);
    assert.ok(recovered.every((response) => response.status === 200), 'refused dials must recover when the listener returns');
    assert.ok(recovered.every((response) => response.headers.server === undefined && response.headers.via === undefined));
    assert.ok(recovered.every((response) => /max-age=31536000/.test(response.headers['strict-transport-security'])));
    assert.equal(recovered[1].body, payload, 'a retried dial must preserve the complete POST body');
    assert.equal(received, beforeRecovery + 2, 'each recovered request must reach upstream exactly once');
    assert.ok(Date.now() - recoveryStarted >= 500 && Date.now() - recoveryStarted < 4500);
  } finally { clearTimeout(restart); }
  stopped = new Promise((resolve) => upstream.close(resolve));
  upstream.closeAllConnections();
  await stopped;
  const refusedStarted = Date.now();
  assert.equal((await request()).status, 502, 'a listener that stays absent must still fail');
  assert.ok(Date.now() - refusedStarted < 5000, 'dial-only recovery must remain bounded');
  await new Promise((resolve) => upstream.listen(upstreamPort, '127.0.0.1', resolve));
  assert.equal((await request()).status, 200);
  t.diagnostic('refused-dial recovery preserved POST bodies, single delivery and bounded failure');

});
