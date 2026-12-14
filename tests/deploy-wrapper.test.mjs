import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import test from 'node:test';
const shell = process.platform === 'win32'
  ? resolve(execFileSync('git', ['--exec-path'], { encoding: 'utf8' }).trim(), '../../../bin/bash.exe') : '/bin/sh';

// Rewrites the production APP, data-sync lock and state paths in ops/deploy.sh
// to a temp dir so the spawned script exercises deploy logic, not the VPS. The
// rewrites are literal string replacements, so a reworded or requoted line
// silently no-ops and spawns deploy logic against the real production paths.
function sandboxDeployScript(source, dir, mock) {
  const target = dir.replaceAll('\\', '/');
  const script = source.replace('APP=/opt/tarkovstats-auto', () => `APP='${target}'\n${mock}`)
    .replaceAll('exec 9>/run/tarkovstats-data-sync.lock', 'exec 9>"$APP/data-sync.lock"')
    .replaceAll('< ops/Caddyfile', '< "$APP/Caddyfile"')
    .replace('state=/var/lib/tarkovstats-deploy', 'state="$APP/state"');
  for (const [applied, rewritten] of [
    [`APP='${target}'`, 'sets APP=/opt/tarkovstats-auto'],
    ['exec 9>"$APP/data-sync.lock"', 'opens exec 9>/run/tarkovstats-data-sync.lock'],
    ['state="$APP/state"', 'sets state=/var/lib/tarkovstats-deploy'],
  ]) assert.ok(script.includes(applied), `sandbox rewrite did not apply: ops/deploy.sh no longer ${rewritten}`);
  for (const production of ['/opt/tarkovstats-auto', '/run/tarkovstats-data-sync.lock', '/var/lib/tarkovstats-deploy'])
    assert.ok(!script.includes(production), `sandbox rewrite left the production path ${production} in the spawned script`);
  return script;
}

test('deploy consumes verified CI images and preserves recovery and rollback', async () => {
  const source = await readFile('ops/deploy.sh', 'utf8');
  const compose = await readFile('ops/docker-compose.vps.yml', 'utf8');
  assert.doesNotMatch(compose, /NEXT_PUBLIC_TURNSTILE_SITE_KEY/);
  assert.match(compose, /image: tarkovstats-web:latest\s+pull_policy: never/);
  // CI writes release files under umask 077. The bind-mounted admission script
  // must stay readable or the container restarts on EACCES after a deploy.
  assert.match(source, /chmod 0644 "\$APP\/ops\/profile-challenge\.mjs"/);
  assert.ok(source.indexOf('chmod 0644 "$APP/ops/profile-challenge.mjs"') > source.indexOf('git merge --ff-only origin/main'),
    'the admission script must be healed after the checkout is written');
  const { createHash } = await import('node:crypto');
  const checksum = createHash('sha256').update('fixture').digest('hex');
  const scenarios = ['startup-drift', 'stale-mount', 'rollback-tag-fail', 'rollback-up-fail', 'routing-to-rust', 'routing-invalid', 'unsupported-rollback', 'native-candidate-incompatible', 'native-upgrade', 'current-rust', 'current-rust-sick', 'current-rust-mismatch', 'current', 'current-sick', 'current-redirect', 'current-no-ip',
    'current-unreachable', 'current-sync-busy', 'current-isolated-sync-busy', 'current-restart-fail', 'checkout-ahead',
    'tag-fail', 'sync-busy', 'image-missing', 'download-fail', 'checksum-fail',
    'invalid-checksum', 'multiline-checksum', 'load-fail', 'revision-mismatch', 'tag-target-fail', 'merge-fail',
    'signal', 'start-fail', 'health-fail', 'admission-healthy', 'admission-missing'];
  const showcaseScenarios = ['routing-to-rust', 'routing-invalid', 'unsupported-rollback',
    'native-candidate-incompatible', 'native-upgrade', 'current-rust', 'current-rust-sick'];
  const routingCases = [...scenarios.map((scenario) => ({ scenario, selector: 'SEASONAL_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'HOME_SHOWCASE_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'PLAYER_SEARCH_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'HOME_COVERAGE_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'ARENA_UI_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'LEADERBOARD_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'AXIS_STATISTICS_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'PROGRESSION_TIMELINE_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'BASELINE_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'PLAYER_RISK_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'ARENA_COHORT_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'ARENA_BATCH_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'PERSISTENT_POPULATION_API_UPSTREAM' })),
    ...showcaseScenarios.map((scenario) => ({ scenario, selector: 'SEASONAL_POPULATION_API_UPSTREAM' }))];
  for (const { scenario, selector } of routingCases) {
    const dir = await mkdtemp(join(tmpdir(), 'deploy-behavior-'));
    try {
      await writeFile(join(dir, 'Caddyfile'), '# fixture only\n');
      const mock = `
      git() {
        echo "git $*" >> "$APP/calls"
        case "$*" in
          'rev-parse HEAD'|'rev-parse origin/main') echo remote;;
          'merge --ff-only origin/main') touch "$APP/merged"; echo "git-umask $(umask)" >> "$APP/calls"; [ "$SCENARIO" != merge-fail ];;
          *'diff --quiet'*'ops/Caddyfile'*) case "$SCENARIO" in admission-healthy|admission-missing) return 1;; esac;;
        esac
      }
      docker() {
        echo "docker $*" >> "$APP/calls"
        case "$*" in
          *'sha256sum /etc/caddy/Caddyfile')
            if [ "$SCENARIO" = startup-drift ] || { [ "$SCENARIO" = stale-mount ] && [ -f "$APP/merged" ]; }; then
              echo stale
            else
              sha256sum "$APP/Caddyfile"
            fi;;
          *'ps -q web') echo web;;
          *'ps -q caddy') echo fixture-caddy;;
          *'ps -q profile-challenge') case "$SCENARIO" in admission-healthy|admission-missing) echo admission;; esac;;
          *'config --services') case "$SCENARIO" in admission-healthy|admission-missing) echo profile-challenge;; esac;;
          *'config --environment')
            if [ "$SELECTOR" != AXIS_STATISTICS_API_UPSTREAM ]; then echo AXIS_STATISTICS_API_UPSTREAM=web:3000; else
              case "$SCENARIO" in *native*|current-rust*|unsupported-rollback|routing-*) ;; current) ;; *) echo AXIS_STATISTICS_API_UPSTREAM=web:3000;; esac
            fi
            case "$SCENARIO" in
              current) echo "$SELECTOR=web:3000";;
              routing-invalid) echo "$SELECTOR=invalid";;
              routing-to-rust|unsupported-rollback|native-*|current-rust*) echo "$SELECTOR=web:3001";;
            esac;;
          'image inspect '*)
            case "$*" in
              *org.tarkovstats.rust-http*|*org.tarkovstats.rust-leaderboard-reads*|*org.tarkovstats.rust-player-search*|*org.tarkovstats.rust-home-showcase*|*org.tarkovstats.rust-home-coverage*|*org.tarkovstats.rust-arena-ui*|*org.tarkovstats.rust-arena-cohort-api*|*org.tarkovstats.rust-arena-batch-api*|*org.tarkovstats.rust-player-risk-api*|*org.tarkovstats.rust-baseline-api*|*org.tarkovstats.rust-population-api*|*org.tarkovstats.rust-seasonal-population-api*|*org.tarkovstats.rust-progression-timeline*|*org.tarkovstats.rust-axis-statistics*)
                if [ "$SCENARIO" != unsupported-rollback ]; then
                  case "$SCENARIO:$*" in native-candidate-incompatible:*tarkovstats-web:remote) ;; *) case "$*" in *org.tarkovstats.rust-leaderboard-reads*|*org.tarkovstats.rust-player-search*|*org.tarkovstats.rust-home-showcase*|*org.tarkovstats.rust-home-coverage*|*org.tarkovstats.rust-arena-ui*|*org.tarkovstats.rust-arena-cohort-api*|*org.tarkovstats.rust-arena-batch-api*|*org.tarkovstats.rust-player-risk-api*|*org.tarkovstats.rust-baseline-api*|*org.tarkovstats.rust-population-api*|*org.tarkovstats.rust-seasonal-population-api*|*org.tarkovstats.rust-progression-timeline*|*org.tarkovstats.rust-axis-statistics*) echo v1;; *) echo seasonal-v1;; esac;; esac
                fi;;
              *) if [ "$SCENARIO" = revision-mismatch ]; then echo wrong; else echo remote; fi;;
            esac;;
          *inspect*)
            case "$*" in
              *'.State.Health'*) case "$SCENARIO" in admission-healthy) echo healthy;; esac;;
              *'.NetworkSettings.Networks'*) if [ "$SCENARIO" != current-no-ip ]; then echo 172.18.0.3; fi;;
              *'.Image'*) echo old-image;;
              *'.Config.Env'*)
                case "$SCENARIO" in
                  unsupported-rollback|native-*|current-rust*)
                    if [ "$SELECTOR" != AXIS_STATISTICS_API_UPSTREAM ]; then echo AXIS_STATISTICS_API_UPSTREAM=web:3000; fi
                    case "$*" in *fixture-caddy*) if [ "$SCENARIO" = current-rust-mismatch ]; then echo "$SELECTOR=web:3000"; else echo "$SELECTOR=web:3001"; fi;; *) echo "$SELECTOR=web:3001";; esac;;
                  current-isolated-sync-busy) echo AXIS_STATISTICS_API_UPSTREAM=web:3000; echo WEB_BACKGROUND_WORKERS=false;;
                  *) echo AXIS_STATISTICS_API_UPSTREAM=web:3000;;
                esac;;
              *) case "$SCENARIO" in current*) echo remote;; *) if [ -f "$APP/started" ]; then echo remote; else echo old; fi;; esac;;
            esac;;
          'image load '*)
            if [ "$SCENARIO" = load-fail ]; then return 3; fi
            if [ "$SCENARIO" = signal ]; then kill -TERM $$; fi;;
          'image tag tarkovstats-web:remote tarkovstats-web:latest') [ "$SCENARIO" != tag-target-fail ];;
          'image tag old-image tarkovstats-web') [ "$SCENARIO" != rollback-tag-fail ];;
          *'up -d --no-build web'*)
            if [ "$SCENARIO" = rollback-up-fail ] && [ -f "$APP/started" ]; then return 55; fi
            if [ "$SCENARIO" = start-fail ]; then return 4; fi
            touch "$APP/started";;
          *'restart -t 10 web') [ "$SCENARIO" != current-restart-fail ];;
          'image tag old-image tarkovstats-web-previous') [ "$SCENARIO" != tag-fail ];;
        esac
      }
      curl() {
        echo "curl $*" >> "$APP/calls"
        case "$SCENARIO:$*" in current-rust-sick:*:3001/healthz) echo 503; return 0;; esac
        output=
        while [ "$#" -gt 0 ]; do
          case "$1" in --output) output=$2; shift;; esac
          shift
        done
        case "$output" in
          *.sha256)
            [ "$SCENARIO" != image-missing ] || return 22
            if [ "$SCENARIO" = invalid-checksum ]; then printf 'invalid  /etc/passwd\\n' > "$output"
            elif [ "$SCENARIO" = multiline-checksum ]; then printf '${checksum}  web.tar.gz\\n${checksum}  /etc/passwd\\n' > "$output"
            elif [ "$SCENARIO" = checksum-fail ]; then printf '%064d  web.tar.gz\\n' 0 > "$output"
            else printf '${checksum}  web.tar.gz\\n' > "$output"; fi;;
          */web.tar.gz)
            [ "$SCENARIO" != download-fail ] || return 22
            printf fixture > "$output";;
          /dev/null)
            case "$SCENARIO" in
              current-redirect) echo 308;; current-unreachable) return 7;;
              current-rust|current-rust-sick|current-rust-mismatch) echo 200;;
              current-*|health-fail|rollback-tag-fail|rollback-up-fail) echo 503;; *) echo 200;;
            esac;;
          *) return 90;;
        esac
      }
      logger() { echo "logger $*" >> "$APP/calls"; }
      flock() { echo "flock $*" >> "$APP/calls"; [ "$SCENARIO" != sync-busy ] && [ "$SCENARIO" != current-sync-busy ] && [ "$SCENARIO" != current-isolated-sync-busy ]; }
      sleep() { :; }
      `;
      // The proxy adapter contract is exercised separately against the real parser below.
      const script = sandboxDeployScript(source, dir, mock).replace('# Never discard operator edits.', `
native_target() {
  case "$SCENARIO" in unsupported-rollback|native-*|current-rust*) echo web;; *) echo none;; esac
}
# Never discard operator edits.`);
      const file = join(dir, 'deploy.sh');
      await writeFile(file, script.replaceAll('\r\n', '\n'));
      const run = (value = scenario) => spawnSync(shell, [file], {
        env: { ...process.env, SCENARIO: value, SELECTOR: selector }, encoding: 'utf8', timeout: 10_000,
      });
      const result = run();
      assert.ifError(result.error);
      const calls = await readFile(join(dir, 'calls'), 'utf8');
      if (scenario === 'stale-mount') {
        assert.equal(result.status, 75, calls);
        assert.match(calls, /git merge --ff-only/);
        assert.match(calls, /git reset --hard/);
        assert.doesNotMatch(calls, /up -d|caddy reload|image prune|image tag/);
        continue;
      }
      if (['startup-drift', 'routing-to-rust', 'routing-invalid', 'unsupported-rollback', 'current-rust-mismatch'].includes(scenario)) {
        assert.equal(result.status, 75, `${scenario}: ${result.stderr}\n${calls}`);
        assert.doesNotMatch(calls, /releases\/download|git reset --hard|git merge|up -d/);
        assert.match(calls, /deploy deferred:/);
        continue;
      }
      if (scenario === 'current-rust' || scenario === 'current-rust-sick' || scenario === 'native-upgrade') {
        assert.match(calls, /curl .*http:\/\/172\.18\.0\.3:3001\/healthz/);
      }
      const current = scenario.startsWith('current');
      const succeeds = current || ['checkout-ahead', 'tag-fail', 'image-missing', 'native-upgrade', 'admission-healthy'].includes(scenario);
      assert.equal(result.status === 0, succeeds, `${scenario}: ${result.stderr}\n${calls}`);
      assert.doesNotMatch(calls, /compose .*build --|buildx|docker pull|exec -T web node/);
      if (scenario === 'admission-healthy') {
        assert.match(calls, /up -d --no-recreate profile-challenge/);
        assert.match(calls, /exec -T caddy caddy reload --config - --adapter caddyfile/);
      }
      if (scenario === 'admission-missing') {
        assert.match(calls, /up -d --no-recreate profile-challenge/);
        assert.doesNotMatch(calls, /caddy reload/);
        assert.match(calls, /profile admission service is not healthy/);
      }
      if ((current && scenario !== 'current-no-ip') || ['checkout-ahead', 'tag-fail', 'health-fail'].includes(scenario)) {
        assert.match(calls, /curl .*--noproxy \* .*--max-time 5 .*http:\/\/172\.18\.0\.3:3000\/healthz/);
      }
      if (scenario === 'sync-busy') {
        assert.equal(result.status, 75);
        assert.doesNotMatch(calls, /releases\/download|git reset --hard|git merge/);
      } else if (current) {
        assert.doesNotMatch(calls, /releases\/download|^flock /m);
      } else {
        assert.match(calls, /--proto =https --proto-redir =https .*container-remote\/web.tar.gz.sha256/);
        if (scenario === 'image-missing') {
          assert.doesNotMatch(calls, /image load|git reset --hard|git merge|up -d|image prune/);
          assert.match(calls, /ready image unavailable/);
          assert.equal(run().status, 0, 'missing images must retry without the failure cooldown');
          const repeated = await readFile(join(dir, 'calls'), 'utf8');
          assert.equal((repeated.match(/container-remote\/web.tar.gz.sha256/g) ?? []).length, 2);
        } else if (['download-fail', 'checksum-fail', 'invalid-checksum', 'multiline-checksum'].includes(scenario)) {
          assert.doesNotMatch(calls, /image load|git merge|up -d/);
        } else if (['load-fail', 'revision-mismatch', 'signal', 'native-candidate-incompatible'].includes(scenario)) {
          assert.doesNotMatch(calls, /git merge|up -d/);
        } else {
          if (scenario === 'merge-fail') assert.doesNotMatch(calls, /image tag .*:latest/);
          else assert.match(calls, /image tag tarkovstats-web:remote tarkovstats-web:latest/);
          if (scenario === 'tag-target-fail') assert.doesNotMatch(calls, /up -d/);
          if (scenario === 'rollback-tag-fail') {
            assert.match(calls, /rollback image tag failed; operator intervention required/);
            assert.equal((calls.match(/up -d --no-build web/g) ?? []).length, 1);
          }
          if (scenario === 'rollback-up-fail') assert.match(calls, /web rollback failed; operator intervention required/);
          assert.match(calls, /git-umask 0022/, 'the checkout must not inherit the private download umask');
          assert.ok(calls.indexOf('image inspect') < calls.indexOf('git merge'));
        }
      }
      if (['checkout-ahead', 'tag-fail', 'native-upgrade', 'admission-healthy'].includes(scenario)) {
        assert.match(calls, /image tag old-image tarkovstats-web-previous/);
        if (scenario === 'tag-fail') assert.doesNotMatch(calls, /^docker image prune/m);
        else assert.match(calls, /image prune -f --filter until=24h/);
      } else assert.doesNotMatch(calls, /image prune/);
      if (!succeeds && scenario !== 'sync-busy') {
        assert.match(calls, /git reset --hard remote/);
        if (calls.includes("image tag tarkovstats-web:remote tarkovstats-web:latest")) assert.match(calls, /image tag old-image tarkovstats-web/);
        else assert.doesNotMatch(calls, /image tag/);
        await writeFile(join(dir, 'calls'), '');
        assert.equal(run().status, 0, 'failed image/deploy must enter the retry cooldown');
        assert.doesNotMatch(await readFile(join(dir, 'calls'), 'utf8'), /releases\/download|git merge/);
      }
      if (scenario === 'signal') assert.equal(result.status, 143);
      if (!current && scenario !== 'sync-busy') {
        const { readdir } = await import('node:fs/promises');
        assert.deepEqual((await readdir(join(dir, 'state'))).filter((name) => name.startsWith('image.')), [], 'download staging must be cleaned');
      }
      if (current && scenario !== 'current' && scenario !== 'current-rust') {
        for (let probe = 2; probe <= 6; probe++) {
          const retry = run();
          assert.ifError(retry.error);
          const expected = scenario === 'current-sync-busy' && probe >= 3 ? 75
            : scenario === 'current-restart-fail' && probe === 3 ? 1 : 0;
          assert.equal(retry.status, expected, `${scenario} probe ${probe}: ${retry.stderr}`);
        }
        const recoveryCalls = await readFile(join(dir, 'calls'), 'utf8');
        assert.doesNotMatch(recoveryCalls, /releases\/download|git reset --hard/);
        assert.equal((recoveryCalls.match(/restart -t 10 web/g) ?? []).length, scenario === 'current-sync-busy' ? 0 : 1);
        if (scenario === 'current-isolated-sync-busy') assert.doesNotMatch(recoveryCalls, /^flock /m);
        if (scenario !== 'current-sync-busy') assert.match(recoveryCalls, /restart cooldown/);
        assert.equal(run('current').status, 0);
        const { access } = await import('node:fs/promises');
        await assert.rejects(access(join(dir, 'state', 'unhealthy')), { code: 'ENOENT' });
      }
    } finally {
      assert.equal(dirname(resolve(dir)), resolve(tmpdir()));
      assert.ok(basename(dir).startsWith('deploy-behavior-'));
      await rm(dir, { recursive: true, force: true });
    }
  }
});

test('deploy sandbox rewrite refuses to spawn the production paths', async () => {
  const source = await readFile('ops/deploy.sh', 'utf8');
  const dir = join(tmpdir(), 'deploy-behavior-abc123').replaceAll('\\', '/');
  // Quoting the value is a no-op for the shell and a no-op for the rewrite: a
  // plausible refactor that would otherwise leave APP on the production checkout.
  const refactored = source.replace('APP=/opt/tarkovstats-auto', 'APP="/opt/tarkovstats-auto"');
  assert.notEqual(refactored, source, 'fixture drift: quoting APP must still change the source text');
  assert.throws(() => sandboxDeployScript(refactored, dir, 'git() { :; }'), /sandbox rewrite/);
  const script = sandboxDeployScript(source, dir, 'git() { :; }');
  assert.ok(script.includes(`APP='${dir}'`));
  for (const production of ['/opt/tarkovstats-auto', '/run/tarkovstats-data-sync.lock', '/var/lib/tarkovstats-deploy'])
    assert.ok(!script.includes(production), `sandbox rewrite left the production path ${production} in the spawned script`);
});

test('health follows active Caddy routes and refuses ambiguous topology', async () => {
  const script = (await readFile('ops/deploy.sh', 'utf8')).replaceAll('\r\n', '\n');
  assert.match(script, /^for selector in .* AXIS_STATISTICS_API_UPSTREAM; do$/m);
  assert.match(script, /if \[ "\$selector" = AXIS_STATISTICS_API_UPSTREAM \]; then\s+desired_api=\$\{desired_api:-web:3001\}/);
  const block = script.match(/^native_target\(\) \{[\s\S]*?^healthy\(\) \{[\s\S]*?^\}$/m)?.[0];
  assert.ok(block && !block.includes('git '));
  const servers = (...targets) => JSON.stringify({ site: { routes: targets.map(dial => ({
    handle: [{ handler: 'reverse_proxy', upstreams: [{ dial }] }],
  })) } });
  const expected = servers('web:3000', 'web:3001', 'web:3001');
  const split = servers('web:3000', 'rust-api:3001', 'rust-api:3001');
  const mock = `
    set -eu
    container() { echo web; }
    docker() { case "$*" in *NetworkSettings*) echo 192.0.2.1;; *Config.Env*) echo rust;; *) exit 99;; esac; }
    curl() { for url do :; done; echo "$url" >&2; case "$url" in *:3000/*) echo 200;; *:3001/*) echo "$WEB";; *) exit 99;; esac; }
    compose() {
      case "$*" in
        *'caddy adapt'*) echo "$ADAPTED";;
        *'/config/apps/http/servers/'*) echo "$LIVE";;
        *'http://rust-api:3001/healthz') echo 'HTTP/1.1 '"$SPLIT";;
        *) exit 99;;
      esac
    }
    ${process.platform === 'win32' ? 'python3() { python "$@"; }' : ''}
  `;
  for (const [live, web, external, status] of [
    [split, 200, 503, 2], [split, 503, 200, 0], [split, 200, 302, 2],
    [expected, 200, 503, 0], [expected, 503, 200, 1],
    [servers('web:3000', 'rust-api:3001', 'web:3001'), 200, 200, 2],
    [servers('web:3000'), 200, 200, 2], ['bad', 200, 200, 2],
    [servers('web:3000', 'other:3001', 'other:3001'), 200, 200, 2],
    [JSON.stringify({site: {...JSON.parse(split).site, errors: JSON.parse(expected).site}}), 200, 200, 2],
  ]) {
    const result = spawnSync(shell, ['-s'], {
      env: { ...process.env, WEB: String(web), SPLIT: String(external), LIVE: live,
        ADAPTED: JSON.stringify({ apps: { http: { servers: JSON.parse(expected) } } }) },
      input: mock + '\n' + block + '\nhealthy\n', encoding: 'utf8', timeout: 10000,
    });
    assert.ifError(result.error);
    assert.equal(result.status, status, result.stderr);
    assert.equal(result.stderr.includes('192.0.2.1:3001/healthz'), live === expected);
  }
});
