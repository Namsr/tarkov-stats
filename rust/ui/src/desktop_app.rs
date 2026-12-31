use crate::i18n::Lang;
use leptos::prelude::*;

const VIDEO: &str =
    "https://github.com/user-attachments/assets/3744b08c-524d-4108-893e-a0e6db07776b";
const REPOSITORY: &str = "https://github.com/Namsr/tarkov-stats-app";
const SETUP: &str =
    "https://github.com/Namsr/tarkov-stats-app/releases/latest/download/TarkovStatsSetup.exe";

pub(crate) fn intro(lang: Lang) -> &'static str {
    match lang {
        Lang::En => {
            "A free Windows journal for Escape from Tarkov. See where you survived, how long you stayed and what happened in each raid."
        }
        Lang::Ru => {
            "Бесплатный журнал рейдов Escape from Tarkov для Windows. Смотри, с каких карт ты выбирался живым, сколько времени провёл в рейде и чем он закончился."
        }
    }
}

pub(crate) fn page(lang: Lang) -> impl IntoView {
    let t = |en: &'static str, ru: &'static str| if lang == Lang::Ru { ru } else { en };
    let screenshot = |file: &'static str,
                      title: &'static str,
                      caption: &'static str,
                      alt: &'static str| {
        let path = format!("/app/media/{file}");
        view! {<figure class="app-shot">
            <a href=path.clone() aria-label=format!("{title} · {}", t("View full size", "Открыть в полном размере"))>
                <img src=path width="1150" height="810" loading="lazy" decoding="async" alt=alt/>
            </a>
            <figcaption><h3>{title}</h3><p>{caption}</p></figcaption>
        </figure>}
    };
    view! {
        <main class="app-landing">
            <header class="app-hero">
                <div class="app-hero__copy">
                    <p class="app-eyebrow">{t("Windows 10 / 11 · Beta", "Windows 10 / 11 · Бета")}</p>
                    <h1>"Tarkov Stats App"</h1>
                    <p class="app-lead">{intro(lang)}</p>
                    <a class="app-anchor" href="#download">{t("Get the app", "Скачать приложение")}<span aria-hidden="true">" ↓"</span></a>
                </div>
                <figure class="app-tour">
                    <video controls playsinline preload="none" width="1200" height="675"
                        poster="/app/media/promo-preview.jpg"
                        aria-label=t("Tarkov Stats product tour in English", "Обзор Tarkov Stats на английском")>
                        <source src=VIDEO type="video/mp4"/>
                    </video>
                    <figcaption><span>{t("23-second tour · English", "Обзор за 23 секунды · EN")}</span>
                        <a href=VIDEO>{t("Open video", "Открыть видео")}<span aria-hidden="true">" ↗"</span></a>
                    </figcaption>
                </figure>
            </header>
            <section class="app-section" aria-labelledby="journal">
                <header class="app-heading"><h2 id="journal">{t("Inside the journal", "Что в журнале")}</h2>
                    <p>{t("Actual app screens with demo raids. Open either image for a closer look.", "Настоящие экраны приложения с деморейдами. Нажми на скриншот, чтобы рассмотреть детали.")}</p>
                </header>
                <div class="app-shots">
                    {screenshot("journal.png",t("Maps and raid history","Карты и история рейдов"),
                        t("Filter by day, map, character or mode to compare survival and revisit past raids.", "Выбери день, карту, персонажа или режим, чтобы сравнить выживаемость и найти нужный рейд."),
                        t("English journal showing map survival, a calendar and recent raids", "Английский интерфейс журнала: выживаемость по картам, календарь и история рейдов"))}
                    {screenshot("raid-statistics.png",t("Combat details", "Статистика боя"),
                        t("Review kills, damage and XP when recorded. Optional recognition reads the results screen on your PC.", "Смотри убийства, урон и опыт, если они записаны. Распознавание экрана итогов работает на твоём ПК и включается по желанию."),
                        t("English raid detail window showing combat statistics and XP", "Окно рейда на английском: боевая статистика и полученный опыт"))}
                </div>
            </section>
            <section class="app-section app-resources" aria-labelledby="resources">
                <header class="app-heading"><h2 id="resources">{t("Resource use", "Нагрузка на ПК")}</h2>
                    <p>{t("Measured on Windows 11 with a Ryzen 7 5800X3D and 41 to 10,000 demo raids. Not a limit for live capture or recognition.", "Замер на Windows 11 с Ryzen 7 5800X3D: от 41 до 10 000 деморейдов. При захвате игры и распознавании нагрузка может отличаться.")}</p>
                </header>
                <dl class="app-metrics">
                    <div><dt>{t("Idle RAM","Память в простое")}</dt><dd>"34–45 "<small>{t("MiB","МиБ")}</small></dd></div>
                    <div><dt>{t("RAM after rapid navigation","Память после быстрой навигации")}</dt><dd>"41–53 "<small>{t("MiB","МиБ")}</small></dd></div>
                    <div><dt>{t("Highest sampled idle CPU","Пиковый замер CPU в простое")}</dt><dd>{t("0.033","0,033")}<small>"%"</small></dd></div>
                </dl>
            </section>
            <section class="app-download" id="download" aria-labelledby="get-app">
                <div><p class="app-eyebrow">{t("Windows · 64-bit · EN / RU","Windows · 64 бита · RU / EN")}</p>
                    <h2 id="get-app">{t("Start your raid journal", "Начни свой журнал рейдов")}</h2>
                    <p>{t("Install the app, point it to your Tarkov Logs folder and play a raid. It reads the logs without changing them. Your journal stays on your PC; no account needed.", "Установи приложение, укажи папку Logs и сыграй рейд. Приложение читает логи игры, не меняя их. Журнал остаётся на твоём ПК. Аккаунт не нужен.")}</p>
                </div>
                <div class="app-actions">
                    <a href=SETUP class="app-primary">{t("Download .exe","Скачать .exe")}<span aria-hidden="true">" ↓"</span></a>
                    <a href=REPOSITORY class="app-secondary">"GitHub"<span aria-hidden="true">" ↗"</span></a>
                </div>
            </section>
        </main>
    }
}
