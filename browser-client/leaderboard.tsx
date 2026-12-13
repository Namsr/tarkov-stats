import { useBrowserQuery } from "./location-query";
import { createRoot } from "react-dom/client";
import LeaderboardPage from "@/components/LeaderboardPage";
import { LanguageProvider } from "@/lib/i18n/context";
import type { Dict } from "@/lib/i18n/dictionary";

function Client() {
  const [searchParams, push] = useBrowserQuery("push");
  return <LeaderboardPage searchParams={searchParams} push={push} />;
}

function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  if (!encoded) return;
  const messages: Dict = JSON.parse(encoded);
  createRoot(container).render(
    <LanguageProvider initialLang={lang} messages={messages}><Client /></LanguageProvider>
  );
}

const container = document.getElementById("rust-leaderboard-client");
if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
