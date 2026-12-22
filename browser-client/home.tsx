import { createRoot } from "react-dom/client";
import HomePage from "@/components/HomePage";
import SearchBar from "@/components/SearchBar";
import { FavoritesProvider } from "@/lib/favorites/context";
import { LanguageProvider } from "@/lib/i18n/context";
import type { Dict } from "@/lib/i18n/dictionary";

function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  if (!encoded) return;
  const messages: Dict = JSON.parse(encoded);
  createRoot(container).render(
    <LanguageProvider initialLang={lang} messages={messages}>
      <FavoritesProvider><HomePage /></FavoritesProvider>
    </LanguageProvider>
  );
}

function wireHeaderSearch() {
  const panel = document.getElementById("header-search");
  const target = document.getElementById("rust-header-search");
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  if (!panel || !target || !encoded || target.dataset.wired === "true") return;
  target.dataset.wired = "true";
  const messages: Dict = JSON.parse(encoded);
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  let root: ReturnType<typeof createRoot> | undefined;
  const sync = () => {
    if (panel.matches(":popover-open")) {
      if (!root) {
        root = createRoot(target);
        root.render(<LanguageProvider initialLang={lang} messages={messages}><SearchBar autoFocus /></LanguageProvider>);
      }
    } else if (root) { root.unmount(); root = undefined; }
  };
  panel.addEventListener("toggle", sync);
  sync();
}

if (document.documentElement.dataset.rustUiReady === "true") wireHeaderSearch();
else document.addEventListener("tarkov-rust-shell-ready", wireHeaderSearch, { once: true });

const container = document.getElementById("rust-home-client");
if (container && container.dataset.homeWired !== "true") {
  container.dataset.homeWired = "true";
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
