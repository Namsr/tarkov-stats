function destination(href: string) {
  const target = new URL(href, window.location.href);
  if (!href.startsWith("/") || href.startsWith("//") || target.origin !== window.location.origin) {
    throw new Error("the native client only navigates to this site's routes");
  }
  return target.href;
}

// SearchBar uses onSelect on the comparison page. Keep ordinary site navigation
// for any shared actions without importing Next's router or RSC transport.
export function useTrackedRouter() {
  return {
    push: (href: string) => window.location.assign(destination(href)),
    replace: (href: string) => window.location.replace(destination(href)),
  };
}
