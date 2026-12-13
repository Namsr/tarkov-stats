import { useCallback, useEffect, useMemo, useState } from "react";

export function useBrowserQuery(method: "push" | "replace") {
  const [search, setSearch] = useState(window.location.search);
  useEffect(() => {
    const changed = () => setSearch(window.location.search);
    window.addEventListener("popstate", changed);
    return () => window.removeEventListener("popstate", changed);
  }, []);
  const searchParams = useMemo(() => new URLSearchParams(search), [search]);
  const navigate = useCallback((href: string) => {
    if (method === "push") window.history.pushState(null, "", href);
    else window.history.replaceState(null, "", href);
    setSearch(window.location.search);
  }, [method]);
  return [searchParams, navigate] as const;
}
