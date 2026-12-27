type CachedJson = { body: unknown; status: number; retryAfter: number; stale: boolean; generatedAt: number };
type NetworkInformation = { saveData?: boolean; effectiveType?: string };

/** Bounds the session cache so a long slider/metric session cannot grow it
 *  without limit. Mirrors `client-profile-request.ts`. Entries are insert-only,
 *  so evicting the oldest key is enough. */
const RESPONSE_MAX = 64;
const responses = new Map<string, Promise<CachedJson>>();

function cacheResponse(url: string, value: Promise<CachedJson>): void {
  if (responses.size >= RESPONSE_MAX && !responses.has(url)) {
    responses.delete(responses.keys().next().value as string);
  }
  responses.set(url, value);
}

async function rememberSuccessfulResponse(url: string, incoming: CachedJson): Promise<CachedJson> {
  const previous = await responses.get(url)?.catch(() => null);
  // A manual request or prefetch can arrive after a newer background response.
  // Return the newer answer to the caller too, so its .then cannot regress UI.
  if (previous && previous.generatedAt > incoming.generatedAt) return previous;
  cacheResponse(url, Promise.resolve(incoming));
  return incoming;
}

interface AverageInFlight {
  promise: Promise<CachedJson>;
  controller: AbortController;
  /** Active demand consumers. Aborting the last one aborts the network. */
  consumers: number;
  /** True while this entry is a best-effort prefetch with no demand owner. */
  prefetch: boolean;
}

const inFlight = new Map<string, AverageInFlight>();
const pendingPrefetches: string[] = [];
let activePrefetches = 0;
let idleScheduled = false;
let idleHandle: number | ReturnType<typeof setTimeout> | null = null;

// A PvE cohort can fail before the worker starts, waiting on the profile source.
// Bound this one route in both the first load and the post-success observer;
// statistics publications and other endpoints keep their existing policies.
const COHORT_RETRIES = 2;
const MAX_TIMER_SECONDS = Math.floor(2_147_483_647 / 1000);
function isPveCohort(url: string): boolean {
  const prefix = "/api/average/cohort?";
  return url.startsWith(prefix) && new URLSearchParams(url.slice(prefix.length)).get("mode") === "pve";
}

function unavailableDelay(header: string | null): number {
  if (!header) return 5;
  if (/^\d+$/.test(header)) return Math.max(1, Number(header));
  const when = /[a-z]/i.test(header) ? Date.parse(header) : NaN;
  return Number.isFinite(when) ? Math.max(1, Math.ceil((when - Date.now()) / 1000)) : 5;
}

function fetchJson(url: string, signal?: AbortSignal, refresh = false): Promise<CachedJson> {
  return fetch(url, { cache: refresh ? "no-store" : "default", ...(signal ? { signal } : {}) }).then(async (response) => {
    const cohortUnavailable = response.status === 503 && isPveCohort(url);
    let body: unknown;
    try {
      body = await response.json() as unknown;
    } catch (error) {
      if (error instanceof Error && error.name === "AbortError") throw error;
      // Proxies may send HTML or an empty 503. The status and backoff still apply.
      if (!cohortUnavailable) throw new Error(`Average request failed (${response.status})`);
    }
    const generatedAt = Number(response.headers.get("x-statistics-generated-at") ?? response.headers.get("x-average-generated-at"));
    const result = {
      body,
      status: response.status,
      retryAfter: cohortUnavailable ? unavailableDelay(response.headers.get("retry-after")) : Math.max(1, Math.min(15, Number(response.headers.get("retry-after")) || 5)),
      // An aged daily publication does not imply an HTTP-triggered refresh.
      // Only active response revalidation needs the short polling interval.
      stale: response.headers.get("x-statistics-stale") === "1",
      generatedAt: Number.isFinite(generatedAt) && generatedAt >= 0 ? generatedAt : 0,
    };
    return result;
  });
}

type Observer = { detach: () => void; onUnavailable?: () => void; callback: (body: unknown) => void; signal: AbortSignal };
type Refresh = { failures: number; observers: Set<Observer>; timer?: ReturnType<typeof setTimeout>; controller?: AbortController };
const refreshes = new Map<string, Refresh>();

function observeResponse<T>(url: string, response: CachedJson,
  options: { signal?: AbortSignal; onUpdate?: (body: T) => void; onUnavailable?: () => void }): void {
  if (!options.onUpdate || !options.signal || options.signal.aborted) return;
  const bounded = isPveCohort(url);
  let refresh = refreshes.get(url);
  if (!refresh) {
    refresh = { observers: new Set(), failures: 0 };
    refreshes.set(url, refresh);
  }
  const target = refresh;
  const detach = () => {
    observer.signal.removeEventListener("abort", detach);
    target.observers.delete(observer);
    if (target.observers.size === 0) {
      if (target.timer) clearTimeout(target.timer);
      target.controller?.abort();
      if (refreshes.get(url) === target) refreshes.delete(url);
    }
  };
  const observer: Observer = { callback: options.onUpdate as (body: unknown) => void, signal: options.signal, onUnavailable: options.onUnavailable, detach };
  target.observers.add(observer);
  options.signal.addEventListener("abort", detach, { once: true });
  const schedule = (result: CachedJson) => {
    if (!target.observers.size || target.timer || target.controller) return;
    target.timer = setTimeout(async () => {
      target.timer = undefined;
      if (!target.observers.size) return;
      // Hidden tabs do not spend the worker budget refreshing invisible charts.
      if (typeof document !== "undefined" && document.visibilityState === "hidden") {
        schedule(result);
        return;
      }
      const controller = new AbortController();
      target.controller = controller;
      let next = result;
      let failed = false;
      try {
        const fetched = await fetchJson(url, controller.signal, true);
        if (fetched.status >= 200 && fetched.status < 300 && !controller.signal.aborted) {
          target.failures = 0;
          next = await rememberSuccessfulResponse(url, fetched);
          for (const listener of target.observers) {
            if (listener.signal.aborted) continue;
            try { listener.callback(next.body); } catch { /* The view validates its own response. */ }
          }
        } else {
          failed = true;
          next = { ...result, stale: true, retryAfter: fetched.retryAfter };
        }
      } catch {
        failed = true;
        next = { ...result, stale: true };
      } finally {
        if (target.controller === controller) target.controller = undefined;
        if (refreshes.get(url) === target) {
          if (bounded && failed && (++target.failures > COHORT_RETRIES || next.retryAfter > MAX_TIMER_SECONDS)) {
            // Keep the last good data. A new demand (e.g. a manual retry) can
            // subscribe again without inheriting an exhausted observer loop.
            refreshes.delete(url);
            for (const listener of target.observers) {
              listener.detach();
              if (!listener.signal.aborted) {
                try { listener.onUnavailable?.(); } catch { /* Other observers still need notification. */ }
              }
            }
          } else {
            schedule(next);
          }
        }
      }
    }, result.stale ? result.retryAfter * 1000 : 60_000);
  };
  schedule(response);
}

function raceWithAbort<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T> {
  if (!signal) return promise;
  if (signal.aborted) return Promise.reject(new DOMException("Aborted", "AbortError"));
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(new DOMException("Aborted", "AbortError"));
    signal.addEventListener("abort", onAbort, { once: true });
    promise.then(
      (value) => {
        signal.removeEventListener("abort", onAbort);
        resolve(value);
      },
      (error) => {
        signal.removeEventListener("abort", onAbort);
        reject(error);
      },
    );
  });
}

/**
 * Attach a consumer to a shared network request keyed by URL.
 * Aborting one consumer rejects only that consumer; the shared fetch is
 * aborted only when the last demand consumer leaves (prefetch-only entries
 * are owned by the prefetch queue instead).
 */
function attachToShared(entry: AverageInFlight, signal?: AbortSignal): Promise<CachedJson> {
  if (!signal) {
    entry.consumers += 1;
    return entry.promise.then(
      (value) => {
        entry.consumers = Math.max(0, entry.consumers - 1);
        return value;
      },
      (error) => {
        entry.consumers = Math.max(0, entry.consumers - 1);
        throw error;
      },
    );
  }
  if (signal.aborted) return Promise.reject(new DOMException("Aborted", "AbortError"));
  entry.consumers += 1;
  return new Promise<CachedJson>((resolve, reject) => {
    let settled = false;
    const onAbort = () => {
      if (settled) return;
      settled = true;
      entry.consumers = Math.max(0, entry.consumers - 1);
      if (entry.consumers === 0 && !entry.prefetch) {
        try {
          entry.controller.abort();
        } catch {
          // Ignore abort errors during navigation.
        }
      }
      reject(new DOMException("Aborted", "AbortError"));
    };
    signal.addEventListener("abort", onAbort, { once: true });
    entry.promise.then(
      (value) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener("abort", onAbort);
        entry.consumers = Math.max(0, entry.consumers - 1);
        resolve(value);
      },
      (error) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener("abort", onAbort);
        entry.consumers = Math.max(0, entry.consumers - 1);
        reject(error);
      },
    );
  });
}

function aborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw new DOMException("Aborted", "AbortError");
}

function wait(ms: number, signal?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      window.clearTimeout(timer);
      reject(new DOMException("Aborted", "AbortError"));
    };
    // `{ once: true }` only detaches the listener if it fires, so the timer
    // winning the race has to remove it explicitly.
    const timer = window.setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function throwForStatus(response: CachedJson): never {
  const message = typeof response.body === "object" && response.body && "error" in response.body
    ? String((response.body as { error: unknown }).error)
    : `Average request failed (${response.status})`;
  throw new Error(message);
}

export async function loadAverageJson<T>(
  url: string,
  options: { signal?: AbortSignal; retryUnavailable?: boolean; maxUnavailableRetries?: number; onUpdate?: (body: T) => void; onUnavailable?: () => void; forceRefresh?: boolean } = {},
): Promise<T> {
  const signal = options.signal;
  let unavailableRetries = 0;
  const maxUnavailableRetries = Math.min(options.maxUnavailableRetries ?? Infinity, isPveCohort(url) ? COHORT_RETRIES : Infinity);
  for (;;) {
    aborted(signal);
    const settled = options.forceRefresh ? undefined : responses.get(url);
    if (settled) {
      let response: CachedJson;
      try {
        response = await raceWithAbort(settled, signal);
      } catch (error) {
        if (signal?.aborted) throw error;
        if (responses.get(url) === settled) responses.delete(url);
        continue;
      }
      aborted(signal);
      if (response.status >= 200 && response.status < 300) {
        observeResponse(url, response, options);
        return response.body as T;
      }
      if (response.status === 503 && options.retryUnavailable && response.retryAfter <= MAX_TIMER_SECONDS && unavailableRetries++ < maxUnavailableRetries) {
        await wait(response.retryAfter * 1_000, signal);
        continue;
      }
      throwForStatus(response);
    }

    let entry = inFlight.get(url);
    if (!entry) {
      const controller = new AbortController();
      const fresh: AverageInFlight = {
        promise: null as unknown as Promise<CachedJson>,
        controller,
        consumers: 0,
        prefetch: false,
      };
      const network = fetchJson(url, controller.signal, options.forceRefresh).then((result) => {
        if (result.status >= 200 && result.status < 300) {
          return rememberSuccessfulResponse(url, result);
        }
        return result;
      });
      fresh.promise = network.finally(() => {
        if (inFlight.get(url) === fresh) inFlight.delete(url);
      });
      // Avoid unhandled rejection when the shared fetch fails before anyone attaches.
      fresh.promise.catch(() => undefined);
      inFlight.set(url, fresh);
      entry = fresh;
    } else if (entry.prefetch) {
      // A demand request takes over a best-effort prefetch so a later
      // cancelAveragePrefetches() no longer aborts it.
      entry.prefetch = false;
    }

    let response: CachedJson;
    try {
      response = await attachToShared(entry, signal);
    } catch (error) {
      if (signal?.aborted) throw error;
      // The shared network was aborted underneath us while our signal is
      // still alive (last consumer left or test reset): retry with a fresh fetch.
      if (entry.controller.signal.aborted) continue;
      throw error;
    }
    aborted(signal);
    if (response.status >= 200 && response.status < 300) {
      observeResponse(url, response, options);
      return response.body as T;
    }
    if (response.status === 503 && options.retryUnavailable && response.retryAfter <= MAX_TIMER_SECONDS && unavailableRetries++ < maxUnavailableRetries) {
      await wait(response.retryAfter * 1_000, signal);
      continue;
    }
    throwForStatus(response);
  }
}

function permitsPrefetch(): boolean {
  if (typeof navigator === "undefined") return false;
  const connection = (navigator as Navigator & { connection?: NetworkInformation }).connection;
  return connection?.saveData !== true && !["slow-2g", "2g"].includes(connection?.effectiveType ?? "");
}

function drainPrefetchQueue(): void {
  while (activePrefetches < 2 && pendingPrefetches.length > 0) {
    const url = pendingPrefetches.shift()!;
    if (responses.has(url) || inFlight.has(url)) continue;
    const controller = new AbortController();
    const entry: AverageInFlight = {
      promise: null as unknown as Promise<CachedJson>,
      controller,
      consumers: 0,
      prefetch: true,
    };
    const network = fetchJson(url, controller.signal).then((result) => {
      if (!controller.signal.aborted && result.status >= 200 && result.status < 300) {
        return rememberSuccessfulResponse(url, result);
      }
      return result;
    });
    entry.promise = network.finally(() => {
      if (inFlight.get(url) === entry) inFlight.delete(url);
      activePrefetches = Math.max(0, activePrefetches - 1);
      drainPrefetchQueue();
    });
    // Best-effort: a failed prefetch must not surface as an unhandled rejection.
    // Demand consumers that later take over still observe the rejection via attach.
    entry.promise.catch(() => undefined);
    inFlight.set(url, entry);
    activePrefetches += 1;
  }
}

export function scheduleAveragePrefetch(urls: readonly string[]): void {
  if (!permitsPrefetch()) return;
  for (const url of urls) {
    if (!responses.has(url) && !inFlight.has(url) && !pendingPrefetches.includes(url)) {
      pendingPrefetches.push(url);
    }
  }
  if (idleScheduled) return;
  idleScheduled = true;
  const start = () => {
    idleScheduled = false;
    idleHandle = null;
    drainPrefetchQueue();
  };
  if ("requestIdleCallback" in window) {
    const requestIdle = (window as Window & {
      requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number;
    }).requestIdleCallback;
    if (typeof requestIdle === "function") {
      idleHandle = requestIdle.call(window, start, { timeout: 2_000 });
    } else {
      idleHandle = globalThis.setTimeout(start, 250);
    }
  } else {
    idleHandle = globalThis.setTimeout(start, 250);
  }
}

/**
 * Cancel best-effort average prefetches.
 *
 * Prefetch is best-effort: entries already taken over by a demand
 * `loadAverageJson` call (`prefetch === false`) are never aborted here, so an
 * `AveragePageHeader` unmount cannot cancel a fetch that `ArenaAverage` (or
 * the average page) is already awaiting. When `urls` is provided only those
 * keys are cancelled; otherwise every prefetch-only entry is cancelled.
 */
export function cancelAveragePrefetches(urls?: readonly string[]): void {
  const targets = urls === undefined ? null : new Set(urls);
  if (targets === null) {
    pendingPrefetches.splice(0);
  } else {
    for (let index = pendingPrefetches.length - 1; index >= 0; index -= 1) {
      if (targets.has(pendingPrefetches[index])) pendingPrefetches.splice(index, 1);
    }
  }
  if (pendingPrefetches.length === 0 && idleScheduled) {
    idleScheduled = false;
    if (idleHandle !== null) {
      try {
        const w = typeof window !== "undefined"
          ? (window as Window & { cancelIdleCallback?: (h: number) => void })
          : undefined;
        if (w && typeof w.cancelIdleCallback === "function" && typeof idleHandle === "number") {
          w.cancelIdleCallback(idleHandle);
        } else {
          clearTimeout(idleHandle as ReturnType<typeof setTimeout>);
        }
      } catch {
        // Ignore cleanup errors during navigation.
      }
      idleHandle = null;
    }
  }
  for (const [url, entry] of Array.from(inFlight)) {
    if (!entry.prefetch) continue;
    if (targets !== null && !targets.has(url)) continue;
    try {
      entry.controller.abort();
    } catch {
      // Ignore abort errors during navigation.
    }
    if (inFlight.get(url) === entry) inFlight.delete(url);
  }
}

export function resetAverageResponseCacheForTests(): void {
  for (const refresh of refreshes.values()) {
    if (refresh.timer) clearTimeout(refresh.timer);
    refresh.controller?.abort();
  }
  refreshes.clear();
  try {
    cancelAveragePrefetches();
  } catch {
    // Ignore cleanup errors in test fixtures without full window surface.
  }
  for (const [, entry] of Array.from(inFlight)) {
    try {
      entry.controller.abort();
    } catch {
      // Ignore abort errors in test fixtures.
    }
  }
  responses.clear();
  inFlight.clear();
  pendingPrefetches.splice(0);
  activePrefetches = 0;
  idleScheduled = false;
  idleHandle = null;
}
