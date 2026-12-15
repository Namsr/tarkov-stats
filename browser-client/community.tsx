import { createRoot } from "react-dom/client";
import CommunityHelper from "@/components/CommunityHelper";
import { LanguageProvider } from "@/lib/i18n/context";
import { messagesFor } from "@/lib/i18n/dictionary";

const container = document.getElementById("rust-community-client");
function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const seasonalEnabled = container.dataset.seasonalHelper === "true";
  const reviewEnabled = container.dataset.communityReview === "true";
  if (seasonalEnabled || reviewEnabled) {
    createRoot(container).render(
      <LanguageProvider initialLang={lang} messages={messagesFor(lang)}>
        <CommunityHelper seasonalEnabled={seasonalEnabled} reviewEnabled={reviewEnabled} defaultExpanded />
      </LanguageProvider>,
    );
  }
}

if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
