import { useMemo, useSyncExternalStore } from "react";

const QUERY_CHANGE = "tarkov-player-query-change";

function subscribe(update: () => void) {
  window.addEventListener("popstate", update);
  window.addEventListener(QUERY_CHANGE, update);
  return () => {
    window.removeEventListener("popstate", update);
    window.removeEventListener(QUERY_CHANGE, update);
  };
}
const search = () => window.location.search;

export function usePathname() {
  return window.location.pathname;
}

export function useSearchParams() {
  const snapshot = useSyncExternalStore(subscribe, search);
  return useMemo(() => new URLSearchParams(snapshot), [snapshot]);
}

function internal(href: string) {
  const next = new URL(href, window.location.href);
  if (next.origin !== window.location.origin) throw new Error("expected a same-origin profile route");
  return next;
}

const router = {
  back: () => window.history.back(),
  push: (href: string) => window.location.assign(internal(href)),
  replace(href: string) {
    const next = internal(href);
    if (next.pathname !== window.location.pathname) {
      window.location.replace(next);
      return;
    }
    // Radar statistic/period are same-document controls. Notify every consumer,
    // leaving the player's data and scroll position intact.
    window.history.replaceState(window.history.state, "", next);
    window.dispatchEvent(new Event(QUERY_CHANGE));
  },
};

export function useRouter() { return router; }
