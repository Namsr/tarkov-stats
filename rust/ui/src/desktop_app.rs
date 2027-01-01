use crate::i18n::Lang;
use leptos::prelude::*;

const VIDEO: &str =
    "https://github.com/user-attachments/assets/3744b08c-524d-4108-893e-a0e6db07776b";
const REPOSITORY: &str = "https://github.com/Namsr/tarkov-stats-app";
const SETUP: &str =
    "https://github.com/Namsr/tarkov-stats-app/releases/latest/download/TarkovStatsSetup.exe";

pub(crate) fn page(lang: Lang) -> impl IntoView {
    let screenshot = |path: &'static str, title: String, caption: String, alt: String| {
        let label = format!("{title} · {}", lang.t("desktopApp.fullSize"));
        view! {<figure class="app-shot">
            <a href=path aria-label=label>
                <img src=path width="1150" height="810" loading="lazy" decoding="async" alt=alt/>
            </a>
            <figcaption><h3>{title}</h3><p>{caption}</p>
                {(path == "/app/media/journal.png").then(|| view! {
                    <a class="app-credits" href="https://github.com/Namsr/tarkov-stats-app/blob/2145a8fc57544776e553e39c4e715f8e808151f6/assets/map-thumbnails/LICENSE.md">
                        {lang.t("desktopApp.mapCredits")}
                    </a>
                })}
            </figcaption>
        </figure>}
    };
    view! {
        <main class="app-landing">
            <header class="app-hero">
                <div class="app-hero__copy">
                    <p class="app-eyebrow">{lang.t("desktopApp.windows")}</p>
                    <h1>"Tarkov Stats App"</h1>
                    <p class="app-lead">{lang.t("desktopApp.intro")}</p>
                    <a class="app-anchor" href="#download">{lang.t("desktopApp.getApp")}<span aria-hidden="true">" ↓"</span></a>
                </div>
                <figure class="app-tour">
                    <video controls playsinline preload="none" width="1200" height="675"
                        poster="/app/media/promo-preview.jpg"
                        aria-label=lang.t("desktopApp.videoLabel")>
                        <source src=VIDEO type="video/mp4"/>
                    </video>
                    <figcaption><span>{lang.t("desktopApp.tourLength")}</span>
                        <a href=VIDEO>{lang.t("desktopApp.openVideo")}<span aria-hidden="true">" ↗"</span></a>
                    </figcaption>
                </figure>
            </header>
            <section class="app-section" aria-labelledby="journal">
                <header class="app-heading"><h2 id="journal">{lang.t("desktopApp.journalTitle")}</h2>
                    <p>{lang.t("desktopApp.journalLead")}</p>
                </header>
                <div class="app-shots">
                    {screenshot("/app/media/journal.png",lang.t("desktopApp.mapsTitle"),
                        lang.t("desktopApp.mapsBody"),
                        lang.t("desktopApp.mapsAlt"))}
                    {screenshot("/app/media/raid-statistics.png",lang.t("desktopApp.combatTitle"),
                        lang.t("desktopApp.combatBody"),
                        lang.t("desktopApp.combatAlt"))}
                </div>
            </section>
            <section class="app-section app-resources" aria-labelledby="resources">
                <header class="app-heading"><h2 id="resources">{lang.t("desktopApp.resourcesTitle")}</h2>
                    <p>{lang.t("desktopApp.resourcesBody")}</p>
                </header>
                <dl class="app-metrics">
                    <div><dt>{lang.t("desktopApp.idleRam")}</dt><dd>"34–45 "<small>{lang.t("desktopApp.mib")}</small></dd></div>
                    <div><dt>{lang.t("desktopApp.activeRam")}</dt><dd>"41–53 "<small>{lang.t("desktopApp.mib")}</small></dd></div>
                    <div><dt>{lang.t("desktopApp.idleCpu")}</dt><dd>{lang.t("desktopApp.cpuValue")}<small>"%"</small></dd></div>
                </dl>
            </section>
            <section class="app-download" id="download" aria-labelledby="get-app">
                <div><p class="app-eyebrow">{lang.t("desktopApp.platform")}</p>
                    <h2 id="get-app">{lang.t("desktopApp.downloadTitle")}</h2>
                    <p>{lang.t("desktopApp.downloadBody")}</p>
                </div>
                <div class="app-actions">
                    <a href=SETUP class="app-primary">
                        <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor"
                            stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                            <path d="M12 3v12m-5-5 5 5 5-5M4 16v3a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-3"/>
                        </svg>
                        {lang.t("desktopApp.downloadButton")}
                    </a>
                    <a href=REPOSITORY class="app-secondary" target="_blank" rel="noopener noreferrer">
                        <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor" aria-hidden="true">
                            <path d="M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12"/>
                        </svg>
                        {lang.t("desktopApp.openGithub")}
                    </a>
                </div>
            </section>
        </main>
    }
}
