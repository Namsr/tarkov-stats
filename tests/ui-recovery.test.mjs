import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";

// Render the actual component with controlled hooks and requests. No network or
// production state is involved. Each render commits its changed effects.
function harness(file, imports = {}) {
  const values = [], callbacks = [], effects = [];
  let cursor = 0, queued = [], stateWrites = 0;
  const same = (left, right) => left && right && left.length === right.length && left.every((v, i) => Object.is(v, right[i]));
  const react = {
    useState(initial) {
      const i = cursor++;
      if (!(i in values)) values[i] = typeof initial === "function" ? initial() : initial;
      return [values[i], next => {
        stateWrites += 1;
        values[i] = typeof next === "function" ? next(values[i]) : next;
      }];
    },
    useRef(initial) {
      const i = cursor++;
      return values[i] ?? (values[i] = { current: initial });
    },
    useCallback(fn, deps) {
      const i = cursor++;
      if (!same(callbacks[i]?.deps, deps)) callbacks[i] = { fn, deps };
      return callbacks[i].fn;
    },
    useEffect(fn, deps) {
      const i = cursor++;
      if (!same(effects[i]?.deps, deps)) queued.push(() => {
        effects[i]?.cleanup?.();
        effects[i] = { deps, setup: fn, cleanup: fn() };
      });
    },
  };
  react.useLayoutEffect = react.useEffect;
  const jsx = (type, props) => ({ type, props });
  const t = key => key;
  const defaults = {
    react, "react/jsx-runtime": { jsx, jsxs: jsx, Fragment: Symbol("Fragment") },
    "next/link": { default: "a" }, "@/lib/i18n/context": { useI18n: () => ({ t, lang: "en" }) },
  };
  const require = name => {
    const dependency = imports[name] ?? defaults[name];
    assert.ok(dependency, `missing fixture import: ${name}`);
    return dependency;
  };
  const componentModule = { exports: {} };
  const compiled = ts.transpileModule(readFileSync(file, "utf8"), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  new Function("require", "module", "exports", compiled)(require, componentModule, componentModule.exports);
  return {
    render(props = {}) {
      cursor = 0;
      const tree = componentModule.exports.default(props);
      for (const node of elements(tree)) if (node.props.ref) node.props.ref.current ??= {};
      const work = queued; queued = [];
      work.forEach(run => run());
      return tree;
    },
    get stateWrites() { return stateWrites; },
    replayEffects() {
      // StrictMode's setup -> cleanup -> setup reuses the same ref/state cells.
      effects.forEach(effect => effect?.cleanup?.());
      effects.forEach(effect => { effect.cleanup = effect.setup(); });
    },
    close() { effects.forEach(effect => effect?.cleanup?.()); },
  };
}

function elements(value) {
  if (Array.isArray(value)) return value.flatMap(elements);
  if (!value || typeof value !== "object" || !value.props) return [];
  return [value, ...elements(value.props.children)];
}
function button(tree, predicate) {
  const node = elements(tree).find(n => n.type === "button" && predicate(n.props));
  assert.ok(node, "expected button");
  return node.props.onClick;
}
const flush = () => new Promise(setImmediate);

test("home leaderboard retains stale rows on HTTP failure, stops busy and recovers on retry", async t => {
  const requests = [];
  t.mock.timers.enable({ apis: ["setTimeout"] });
  t.mock.method(globalThis, "fetch", (url, init) => new Promise((resolve, reject) => {
    requests.push({ url, init, resolve, reject });
    init.signal.addEventListener("abort", () => reject(new DOMException("Aborted", "AbortError")), { once: true });
  }));
  const previous = globalThis.IntersectionObserver;
  globalThis.IntersectionObserver = class { constructor(cb) { this.cb=cb; } observe() { this.cb([{ isIntersecting:true }]); } disconnect() {} };
  const h = harness("components/home/HomeLeaderboard.tsx", {
    "@/lib/seasonal/presentation": { isArchivedSeason: () => false },
    "@/components/SeasonPicker": { SeasonPicker: () => null, useSeasons: () => [] },
  });
  t.after(() => { h.close(); globalThis.IntersectionObserver=previous; });
  h.render(); h.render();
  const response = nickname => Response.json({
    top: [{ aid: 71, nickname, primaryRank: 1, score: 10, stats: { kd: 2, hours: 45 } }],
    meta: { publicationStatus: "ready" },
  });
  assert.equal(requests.length, 1);
  requests[0].resolve(response("old")); await flush();
  let view = h.render();
  button(view, p => p.children === "fav.mode.pve")();
  h.render();
  assert.ok(elements(h.render()).some(n => n.props["aria-busy"] === true));
  requests[1].resolve(new Response("unavailable", { status: 503 })); await flush();
  view = h.render();
  assert.ok(elements(view).some(n => n.props.href === "/player/regular/71"));
  assert.ok(elements(view).some(n => n.props.role === "alert"));
  assert.ok(!elements(view).some(n => n.props["aria-busy"] === true));
  button(view, p => p.children === "leaderboard.retry")();
  h.render();
  assert.ok(elements(h.render()).some(n => n.props["aria-busy"] === true));
  requests[2].resolve(response("new")); await flush();
  view = h.render();
  assert.ok(elements(view).some(n => n.props.href === "/player/pve/71"));
  assert.ok(!elements(view).some(n => n.props.role === "alert"));

  button(view, p => p.children === "fav.mode.arena")();
  h.render(); h.render();
  t.mock.timers.tick(15000); await flush();
  view = h.render();
  assert.ok(elements(view).some(n => n.props.href === "/player/pve/71"));
  assert.ok(elements(view).some(n => n.props.role === "alert"));
  assert.ok(!elements(view).some(n => n.props["aria-busy"] === true));
  assert.equal(requests[3].init.signal.aborted, true);

  button(view, p => p.children === "fav.mode.seasonal")();
  h.render(); h.render();
  requests[4].reject(new Error("network unavailable")); await flush();
  view = h.render();
  assert.ok(elements(view).some(n => n.props.role === "alert"));
  assert.ok(elements(view).some(n => n.props.href === "/player/pve/71"));
  assert.ok(!elements(view).some(n => n.props["aria-busy"] === true));
});

test("Arena bars clear an error from a cached unavailable baseline when the new result arrives", async t => {
  const key = "teamFight", pending = [];
  const fixture = { modes: { [key]: { counters: { matches: 50, wins: 22, losses: 28 }, metrics: { kd_ratio: 2, win_rate: 44 } } } };
  const h = harness("components/ArenaModeBars.tsx", {
    "@/types/arena": { ARENA_MODE_KEYS: [key] },
    "@/components/arena-ui": {
      arenaBarPosition: () => 10, arenaCohortMatchesBaseline: cohort => cohort?.value ?? null,
      arenaMetricBaseline: cohort => cohort?.value ?? null, loadArenaModeBaselines: () => new Promise(resolve => pending.push(resolve)),
    },
  });
  t.after(() => h.close());
  const props = { profile: fixture, selected: key, onSelect: () => {}, aid: 72, statistic: "median" };
  const view = () => h.render(props);
  const mark = value => ({ cohorts: { [key]: value }, unavailable: value ? [] : [key] });
  view(); view(); assert.equal(pending.length, 1);
  pending[0](mark(null)); await flush();
  button(view(), p => p.children === "arena.metric.kd_ratio")();
  view(); pending[1](mark({ value: 7 })); await flush();
  button(view(), p => p.children === "arena.counter.matches")();
  view(); assert.ok(elements(view()).some(n => n.props.children === "arena.radar.error"));
  pending[2](mark({ value: 31 })); await flush();
  assert.ok(!elements(view()).some(n => n.props.children === "arena.radar.error"));
});

test("community helper handles status and skip network rejection and can retry", async t => {
  let failingStatus = true, skipFails = true;
  t.mock.method(globalThis, "fetch", async url => {
    if (url.endsWith("/session") || url.endsWith("/verify")) return Response.json({});
    if (url.includes("/claim?")) return Response.json({ pollingUntil: Date.now()+10000, tasks: [{ id: 1, aid: 73, kind: "profile" }] });
    if (url.endsWith("/status")) {
      if (failingStatus) throw new Error("offline");
      return Response.json({ polling: true, pollingUntil: Date.now()+10000, tasks: [{ id: 1, aid: 73, kind: "profile" }] });
    }
    if (url.endsWith("/skip")) {
      if (skipFails) throw new Error("offline");
      return Response.json({});
    }
    assert.fail(url);
  });
  const old = globalThis.window;
  globalThis.window = { setInterval: () => 1, clearInterval() {}, setTimeout: () => 2, clearTimeout() {} };
  const h = harness("components/CommunityHelper.tsx", {
    "@/types/seasonal": { tarkovDevMode: () => "pvp-season" },
    "@/components/CommunityBanReview": { default: () => null },
  });
  t.after(() => { h.close(); globalThis.window = old; });
  const view = () => h.render({ seasonalEnabled: true, reviewEnabled: false, defaultExpanded: true });
  button(view(), p => p.children === "helper.start")();
  await flush();
  button(view(), p => p.children === "helper.retry")();
  await flush();
  assert.ok(elements(view()).some(n => n.props.role === "alert"), "failed status must be visible");
  failingStatus = false;
  button(view(), p => p.children === "helper.retry")(); await flush();
  assert.ok(!elements(view()).some(n => n.props.role === "alert"));
  button(view(), p => p.children === "helper.skip")(); await flush();
  assert.ok(elements(view()).some(n => n.props.children === "helper.skipFailed"));
  skipFails = false;
  button(view(), p => p.children === "helper.skip")(); await flush();
  assert.ok(!elements(view()).some(n => n.props.role === "alert"));
});

for (const [phase, outcome] of [
  ["claim", "success"], ["claim", "reject"],
  ["poll", "success"], ["poll", "reject"], ["poll", "http-error"],
  ["skip", "success"], ["skip", "reject"], ["skip", "http-error"],
  ["skip-status", "success"], ["skip-status", "reject"],
]) {
  test(`community helper ignores ${phase} ${outcome} after unmount`, async t => {
    const intervals = new Map(), timeouts = new Map();
    let timerId = 0;
    const previousWindow = globalThis.window;
    globalThis.window = {
      setInterval(fn) { intervals.set(++timerId, fn); return timerId; },
      clearInterval(id) { intervals.delete(id); },
      setTimeout(fn) { timeouts.set(++timerId, fn); return timerId; },
      clearTimeout(id) { timeouts.delete(id); },
    };
    const status = () => Response.json({
      polling: true, pollingUntil: Date.now() + 10000,
      tasks: [{ id: 1, aid: 73, kind: "profile" }],
    });
    const requests = [], pending = [];
    const deferredEndpoint = phase === "poll" || phase === "skip-status" ? "status" : phase;
    t.mock.method(globalThis, "fetch", url => {
      const endpoint = new URL(url, "http://local").pathname.split("/").at(-1);
      requests.push(endpoint);
      if (endpoint === deferredEndpoint) return new Promise((resolve, reject) => pending.push({ resolve, reject }));
      if (endpoint === "claim" || endpoint === "status") return Promise.resolve(status());
      assert.ok(["session", "verify", "skip"].includes(endpoint), url);
      return Promise.resolve(Response.json({}));
    });
    const h = harness("components/CommunityHelper.tsx", {
      "@/types/seasonal": { tarkovDevMode: () => "pvp-season" },
      "@/components/CommunityBanReview": { default: () => null },
    });
    t.after(() => { h.close(); globalThis.window = previousWindow; });
    const view = () => h.render({ seasonalEnabled: true, reviewEnabled: false, defaultExpanded: true });
    view();
    h.replayEffects();
    button(view(), p => p.children === "helper.start")();
    await flush();
    if (phase !== "claim") {
      const active = view();
      // The StrictMode replay must have rearmed the ref: a completed claim
      // after replay should render a task and install its polling timers.
      const skip = button(active, p => p.children === "helper.skip");
      assert.equal(intervals.size, 1);
      assert.equal(timeouts.size, 1);
      if (phase === "poll") [...intervals.values()][0]();
      else skip();
      await flush();
    }
    assert.equal(pending.length, 1, "the tested request must have reached its deferred await");
    assert.deepEqual(requests, {
      claim: ["session", "claim"],
      poll: ["session", "claim", "verify", "status"],
      skip: ["session", "claim", "skip"],
      "skip-status": ["session", "claim", "skip", "status"],
    }[phase]);
    h.close();
    assert.equal(intervals.size, 0);
    assert.equal(timeouts.size, 0);
    const before = h.stateWrites;
    if (outcome === "reject") pending[0].reject(new Error("offline"));
    else pending[0].resolve(outcome === "http-error" ? new Response("unavailable", { status: 503 }) : status());
    await flush();
    // Even a setter called with an unchanged value counts as a write. The
    // component must not schedule any post-await state update after cleanup.
    assert.equal(h.stateWrites, before);
    if (phase === "skip" && outcome !== "reject") {
      assert.equal(requests.at(-1), "status", "a settled skip response still attempts its status refresh");
    }
  });
}

test("auth logout keeps the current session UI and permits retry after non-2xx", async t => {
  let fail = true, reloads = 0;
  t.mock.method(globalThis, "fetch", async url => {
    if (url === "/api/auth/me") return Response.json({ user: { name: "Fixture", email: "fixture@example.test" } });
    assert.equal(url, "/api/auth/logout");
    return fail ? new Response("unavailable", { status: 503 }) : Response.json({ ok: true });
  });
  const old = globalThis.window;
  globalThis.window = { location: { reload() { reloads += 1; } } };
  const h = harness("components/AuthButton.tsx", {
    "./HeaderIcon": { default: () => null }, "./LanguageToggle": { default: () => null }, "./ThemeToggle": { default: () => null },
    "next/navigation": { usePathname: () => "/" },
  });
  t.after(() => { h.close(); globalThis.window = old; });
  h.render(); await flush();
  button(h.render(), p => p.children === "auth.logout")(); await flush();
  assert.equal(reloads, 0);
  assert.ok(elements(h.render()).some(n => n.props.role === "alert" && n.props.children === "auth.logoutFailed"));
  fail = false;
  button(h.render(), p => p.children === "auth.logout")(); await flush();
  assert.equal(reloads, 1);
});

test("clearing the default Arena minimum matches survives a shared link or reload", () => {
  const tree = ts.createSourceFile("ArenaAverage.tsx", readFileSync("components/ArenaAverage.tsx", "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const names = ["defaultFilter", "filterKey", "readFilter", "updateUrl"];
  const functions = tree.statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text)).map(node => node.getText(tree));
  assert.equal(functions.length, names.length);
  const code = ts.transpileModule('const FILTER_FIELDS=["minHours","maxHours","minMatches","maxMatches"];const DEFAULT_MIN_MATCHES="10";const ARENA_METRIC_KEYS=[];' + functions.join("\n"), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const window = { location: { search: "", pathname: "/population/arena" }, history: { replaceState(_state, _title, url) { window.location.search = new URL(url, "http://local").search; } } };
  const { readFilter, updateUrl } = new Function("window", code + ";return {readFilter,updateUrl}")(window);
  const filter = readFilter("teamFight");
  assert.equal(filter.minMatches, "10");
  filter.minMatches = "";
  updateUrl("teamFight", filter, "median");
  assert.equal(new URLSearchParams(window.location.search).get("arena_teamFight_minMatches"), "");
  assert.equal(readFilter("teamFight").minMatches, "");
  assert.equal(readFilter("lastHero").minMatches, "10");
});

test("admin freshness clears a failed refresh and ignores late responses after cleanup", async t => {
  const requests = [];
  t.mock.method(globalThis, "fetch", (url, init) => new Promise(resolve => requests.push({ url, init, resolve })));
  const h = harness("components/AdminDataFreshness.tsx");
  t.after(() => h.close());
  const sample = { dataset: "leaderboard", mode: "arena", scope: "blastGang", cycleId: "fixture-arp",
    period: "before-pve", state: "stale", publishedAt: 1, attempt: "incomplete", lastCheckedAt: 2 };
  h.render();
  assert.equal(requests[0].url, "/api/admin/data-freshness");
  assert.equal(requests[0].init.cache, "no-store");
  requests[0].resolve(Response.json({ rows: [sample] })); await flush();
  const view = JSON.stringify(h.render());
  for (const key of ["leaderboard.arenaPeriod.before-pve", "fixture-arp", "admin.dataFreshness.state.stale",
    "admin.dataFreshness.attempt.incomplete"]) assert.ok(view.includes(key), key);
  h.replayEffects();
  requests[1].resolve(new Response(null, { status: 404 })); await flush();
  assert.ok(elements(h.render()).some(n => n.props.role === "status" && n.props.children === "admin.error.load"));
  assert.ok(!elements(h.render()).some(n => n.type === "table"));
  h.replayEffects(); h.close();
  assert.equal(requests[2].init.signal.aborted, true);
  const writes = h.stateWrites;
  requests[2].resolve(Response.json({ rows: [sample] })); await flush();
  assert.equal(h.stateWrites, writes);
});
