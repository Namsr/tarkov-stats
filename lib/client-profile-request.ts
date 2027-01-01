"use client";

export interface PlayerProfileJsonResponse<T> {
  ok: boolean;
  status: number;
  body: T;
}

// The native Regular route identifies a real profile-cache miss with a 404
// and the requested identity, but no mode error code. A route/proxy 404,
// an error for another profile or an upstream failure is not a cache miss.
export function isUncachedRegularProfile(
  status: number,
  identity: { aid?: number; mode?: string; cycleId?: string } | null | undefined,
  aid: number,
  mode: string,
): boolean {
  return status === 404 && mode === "regular" && Number.isSafeInteger(aid) && aid > 0 &&
    identity?.aid === aid && identity.mode === mode && identity.cycleId === "persistent";
}

interface CachedResponse {
  expiresAt: number;
  response: PlayerProfileJsonResponse<unknown>;
}

interface ProfileInFlight {
  promise: Promise<PlayerProfileJsonResponse<unknown>>;
  controller: AbortController;
  consumers: number;
  requestKey: string;
}

const CACHE_TTL_MS = 5 * 60_000;
const CACHE_MAX = 64;
const responseCache = new Map<string, CachedResponse>();
const inFlight = new Map<string, ProfileInFlight>();

// A successful response supersedes only weaker reads already in flight
// (or older reads of the same class). A later request is unaffected, even
// while an earlier superseded fetch is still draining.
interface PublicationTicket {
  requestClass: number;
  superseded: boolean;
}
const pendingPublications = new Map<string, Set<PublicationTicket>>();
export class PlayerProfileResponseError extends Error {
  constructor() {
    super("Invalid player profile response");
    this.name = "PlayerProfileResponseError";
  }
}

export function playerProfileRequestKey(url: string): string {
  const parsed = new URL(url, "http://local");
  if (parsed.pathname !== "/api/player/profile") return url;
  const mode = parsed.searchParams.get("mode") || "regular";
  // `refresh` and `wait` change how the server answers, not which profile is
  // being asked for, so a «Обновить» result still shares the entry every other
  // consumer of this profile reads.
  parsed.searchParams.delete("refresh");
  parsed.searchParams.delete("wait");
  if (mode !== "seasonal") parsed.searchParams.delete("cycle");
  parsed.searchParams.sort();
  const query = parsed.searchParams.toString();
  return `${parsed.pathname}${query ? `?${query}` : ""}`;
}

export function getCachedPlayerProfileResponse<T>(url: string): PlayerProfileJsonResponse<T> | null {
  const key = playerProfileRequestKey(url);
  const cached = responseCache.get(key);
  if (!cached) return null;
  if (cached.expiresAt <= Date.now()) {
    responseCache.delete(key);
    return null;
  }
  return cached.response as PlayerProfileJsonResponse<T>;
}

function canPublishProfileResponse(response: PlayerProfileJsonResponse<unknown>): boolean {
  // A degraded refresh is useful to the caller, but it is not a successful
  // publication: it must neither replace last-good nor suppress pending reads.
  const body = response.body as {
    capture?: { status?: unknown } | null;
    refreshFailed?: unknown;
  } | null;
  return response.ok && body?.capture?.status !== "refresh_failed" && body?.refreshFailed !== true;
}

function cacheResponse(key: string, response: PlayerProfileJsonResponse<unknown>): void {
  if (responseCache.size >= CACHE_MAX && !responseCache.has(key)) {
    responseCache.delete(responseCache.keys().next().value as string);
  }
  responseCache.set(key, { expiresAt: Date.now() + CACHE_TTL_MS, response });
}

/**
 * Attach a consumer to a shared profile request keyed by URL.
 * Aborting one consumer rejects only that consumer; the shared network is
 * aborted only when the last consumer leaves.
 */
function attachProfile(
  entry: ProfileInFlight,
  signal?: AbortSignal,
): Promise<PlayerProfileJsonResponse<unknown>> {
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
  return new Promise<PlayerProfileJsonResponse<unknown>>((resolve, reject) => {
    let settled = false;
    const onAbort = () => {
      if (settled) return;
      settled = true;
      entry.consumers = Math.max(0, entry.consumers - 1);
      if (entry.consumers === 0) {
        // Drop the entry before aborting. The rejection only reaches the
        // inFlight cleanup in a later microtask, and a destination profile
        // mounting in the same React commit would otherwise attach to this
        // dead request and render "profile unavailable" for stored data.
        if (inFlight.get(entry.requestKey) === entry) inFlight.delete(entry.requestKey);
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

async function parseProfileResponse(
  response: Response,
): Promise<PlayerProfileJsonResponse<unknown>> {
  const text = await response.text();
  if (!text.trim()) throw new PlayerProfileResponseError();
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
    throw new PlayerProfileResponseError();
  }
  return { ok: response.ok, status: response.status, body };
}

export function loadPlayerProfileResponse<T>(
  url: string,
  options: { force?: boolean; request?: typeof fetch; signal?: AbortSignal } = {},
): Promise<PlayerProfileJsonResponse<T>> {
  const key = playerProfileRequestKey(url);
  const signal = options.signal;
  if (signal?.aborted) {
    return Promise.reject(new DOMException("Aborted", "AbortError"));
  }
  if (!options.force) {
    const cached = getCachedPlayerProfileResponse<T>(key);
    if (cached) return Promise.resolve(cached);
  }

  const waits = options.force && new URL(url, "http://local").searchParams.get("wait") === "1";
  const requestKey = options.force ? `${key}\0refresh${waits ? ":wait" : ""}` : key;
  const existing = inFlight.get(requestKey);
  if (existing) {
    return attachProfile(existing, signal) as Promise<PlayerProfileJsonResponse<T>>;
  }

  const controller = new AbortController();
  const doFetch = options.request ?? fetch;
  const fetched = doFetch(url, {
    cache: options.force ? "no-store" : "default",
    signal: controller.signal,
  });
  const pending = pendingPublications.get(key) ?? new Set<PublicationTicket>();
  pendingPublications.set(key, pending);
  const ticket = { requestClass: waits ? 2 : options.force ? 1 : 0, superseded: false };
  pending.add(ticket);
  const network = fetched.then(parseProfileResponse).then((response) => {
    if (canPublishProfileResponse(response) && !controller.signal.aborted && !ticket.superseded) {
      cacheResponse(key, response);
      // Set iteration is insertion order. Equal-class requests started later
      // still get to publish; weaker overlapping reads cannot overwrite this.
      let older = true;
      for (const other of pending) {
        if (other === ticket) older = false;
        else if (other.requestClass < ticket.requestClass ||
          (older && other.requestClass === ticket.requestClass)) {
          other.superseded = true;
        }
      }
    }
    return response;
  });
  const entry: ProfileInFlight = {
    promise: null as unknown as Promise<PlayerProfileJsonResponse<unknown>>,
    controller,
    consumers: 0,
    requestKey,
  };
  entry.promise = network.finally(() => {
    if (inFlight.get(requestKey) === entry) inFlight.delete(requestKey);
    pending.delete(ticket);
    if (pending.size === 0) pendingPublications.delete(key);
  });
  // Avoid unhandled rejection when the shared fetch fails before anyone attaches.
  entry.promise.catch(() => undefined);
  inFlight.set(requestKey, entry);
  return attachProfile(entry, signal) as Promise<PlayerProfileJsonResponse<T>>;
}

export function warmPlayerProfileResponse(url: string, signal?: AbortSignal): void {
  void loadPlayerProfileResponse(url, signal ? { signal } : undefined).catch(() => {
    // The mounted profile owns the visible error state and can retry.
  });
}
