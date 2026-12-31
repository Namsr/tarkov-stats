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
                    <a href=SETUP class="app-primary">{lang.t("desktopApp.downloadButton")}<span aria-hidden="true">" ↓"</span></a>
                    <a href=REPOSITORY class="app-secondary">"GitHub"<span aria-hidden="true">" ↗"</span></a>
                </div>
            </section>
        </main>
    }
}
