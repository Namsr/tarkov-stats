import { createRoot } from "react-dom/client";
import ProfilePage from "@/components/ProfilePage";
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
      <FavoritesProvider><ProfilePage /></FavoritesProvider>
    </LanguageProvider>
  );
}

const container = document.getElementById("rust-account-client");
if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
