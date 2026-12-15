import { createRoot } from "react-dom/client";
import SupportPage from "@/components/SupportPage";
import { LanguageProvider } from "@/lib/i18n/context";
import type { Dict } from "@/lib/i18n/dictionary";

function mount(container: HTMLElement) {
  const lang = document.documentElement.lang === "ru" ? "ru" : "en";
  const encoded = document.getElementById("rust-ui-messages")?.textContent;
  const github = container.dataset.githubUrl, discord = container.dataset.discordUrl;
  if (!encoded || !github || !discord) return;
  const messages: Dict = JSON.parse(encoded);
  createRoot(container).render(
    <LanguageProvider initialLang={lang} messages={messages}>
      <SupportPage isAdmin={container.dataset.supportEditor === "true"} projectLinks={{ github, discord }} />
    </LanguageProvider>
  );
}

const container = document.getElementById("rust-support-client");
if (container) {
  if (container.dataset.afterRustShell === "true" && document.documentElement.dataset.rustUiReady !== "true") {
    document.addEventListener("tarkov-rust-shell-ready", () => mount(container), { once: true });
  } else {
    mount(container);
  }
}
