use crate::{data::ArenaInitial, i18n::Lang, shell::SiteShell, view::ArenaDashboard};
use leptos::prelude::*;

// Leptos queues its island loader with requestIdleCallback and no timeout.
// Background or busy pages can otherwise keep the server HTML forever without
// starting the browser widgets. Bound only the bootstrap's next idle request;
// immediately restore the browser scheduler for all later page tasks.
#[cfg(feature = "ssr")]
const BOUND_ISLAND_IDLE: &str = r#"
{
    const schedule = window.requestIdleCallback;
    if (typeof schedule === "function") {
        const bounded = (callback, options) => {
            window.requestIdleCallback = schedule;
            return schedule.call(window, callback, { ...options, timeout: options?.timeout ?? 500 });
        };
        window.requestIdleCallback = bounded;
        document.addEventListener("DOMContentLoaded", () => {
            if (window.requestIdleCallback === bounded) window.requestIdleCallback = schedule;
        }, { once: true });
    }
}
"#;

#[island]
pub fn ArenaApp(initial: ArenaInitial, lang: Lang) -> impl IntoView {
    let language = RwSignal::new(lang);
    let query = initial.state.params.query();
    let return_to = if query.is_empty() {
        "/population/arena".into()
    } else {
        format!("/population/arena?{query}")
    };
    view! {<SiteShell lang=language return_to><ArenaDashboard initial lang=language/></SiteShell>}
}

#[island]
pub fn AboutApp(
    lang: Lang,
    return_to: String,
    contact: String,
    contact_label: String,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {<SiteShell lang=language return_to><crate::about::About lang=language contact contact_label/></SiteShell>}
}

#[cfg(feature = "ssr")]
pub fn document(initial: ArenaInitial, lang: Lang, package: String) -> impl IntoView {
    page_document(lang, package, true, view! { <ArenaApp initial lang/> })
}

pub use crate::community::CommunityFeatures;

// Hydrate only the shared header and footer on mixed React pages. The
// caller's children are opaque to Leptos, so the browser bundle can replace
// its SSR placeholder before the shell's WASM finishes initializing.
#[island]
fn ClientShell(lang: Lang, return_to: String, children: Children) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! { <SiteShell lang=language return_to>{children()}</SiteShell> }
}

#[island]
pub fn CommunityApp(lang: Lang, return_to: String, features: CommunityFeatures) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {<SiteShell lang=language return_to><crate::community::Community lang=language features/></SiteShell>}
}

#[cfg(feature = "ssr")]
pub fn community_document(
    lang: Lang,
    package: String,
    return_to: String,
    features: CommunityFeatures,
) -> impl IntoView {
    page_document(
        lang,
        package,
        false,
        view! { <CommunityApp lang return_to features/> },
    )
}

#[cfg(feature = "ssr")]
#[component]
pub fn LeaderboardApp(lang: Lang, return_to: String, client_path: String) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {
        <ClientShell lang return_to>
            <div id="rust-leaderboard-client">
                <main class="page-frame leaderboard-page" aria-busy="true">
                    <h1 class="page-title mt-7">{move || language.get().t("leaderboard.title")}</h1>
                    <p role="status">{move || language.get().t("common.loading")}</p>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </ClientShell>
    }
}

#[cfg(feature = "ssr")]
pub fn leaderboard_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
) -> impl IntoView {
    page_document(
        lang,
        package,
        false,
        view! { <LeaderboardApp lang return_to client_path/> },
    )
}

#[cfg(feature = "ssr")]
pub fn about_document(
    lang: Lang,
    package: String,
    return_to: String,
    contact: String,
) -> impl IntoView {
    // Send only the localized label, never the address from the legacy dictionary.
    let contact_label = lang
        .t("about.contact.email")
        .split_once(':')
        .map_or_else(String::new, |(label, _)| label.into());
    page_document(
        lang,
        package,
        false,
        view! { <AboutApp lang return_to contact contact_label/> },
    )
}

#[cfg(feature = "ssr")]
#[component]
pub fn CompareApp(
    lang: Lang,
    return_to: String,
    client_path: String,
    seasonal_cycle: Option<String>,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {
        <ClientShell lang return_to>
            <div id="rust-compare-client"
                data-seasonal-cycle-id=seasonal_cycle.unwrap_or_default()>
                <main class="page-frame comparison-page" aria-busy="true">
                    <h1 class="page-title">{move || language.get().t("compare.pageTitle")}</h1>
                    <p role="status">{move || language.get().t("common.loading")}</p>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </ClientShell>
    }
}

#[cfg(feature = "ssr")]
pub fn compare_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
    style_path: String,
    seasonal_cycle: Option<String>,
) -> impl IntoView {
    page_document_plus_style(
        lang,
        package,
        false,
        Some(style_path),
        view! { <CompareApp lang return_to client_path seasonal_cycle/> },
    )
}

#[cfg(feature = "ssr")]
#[component]
pub fn HomeApp(
    lang: Lang,
    return_to: String,
    client_path: String,
    assets: String,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    let responsive = [480, 768, 1280, 1920]
        .map(|width| format!("{assets}/hero-{width}.webp {width}w"))
        .join(", ");
    let fallback = format!("{assets}/hero-1280.webp");
    view! {
        <ClientShell lang return_to>
            <div id="rust-home-client">
                <main class="home-page" aria-busy="true">
                    <section class="home-search-hero" id="search">
                        <div class="home-hero-art" aria-hidden="true">
                            <img src=fallback srcset=responsive sizes="(max-width: 760px) 100vw, 70vw"
                                style="position:absolute;inset:0;width:100%;height:100%" fetchpriority="high" alt=""/>
                        </div>
                        <div class="home-wrap home-hero-inner">
                            <h1>{move || language.get().t("home.title")}<br/>{move || language.get().t("home.game")}</h1>
                            <p role="status">{move || language.get().t("common.loading")}</p>
                        </div>
                    </section>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </ClientShell>
    }
}

#[cfg(feature = "ssr")]
pub fn home_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
    style: String,
    assets: String,
) -> impl IntoView {
    page_document_plus_style(
        lang,
        package,
        false,
        Some(style),
        view! {
            <HomeApp lang return_to client_path assets/>
        },
    )
}

#[cfg(feature = "ssr")]
#[component]
pub fn PlayerApp(
    lang: Lang,
    return_to: String,
    client_path: String,
    initial: String,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    let public: serde_json::Value = serde_json::from_str(&initial).unwrap_or_default();
    let aid = public["aid"].as_str().unwrap_or("");
    let unavailable = public["mode"] == "seasonal" && public["cycleId"].is_null();
    let nickname = public["initialOverview"]["nickname"]
        .as_str()
        .filter(|name| !name.is_empty());
    let title = nickname
        .map(str::to_owned)
        .unwrap_or_else(|| format!("#{aid}"));
    let metric_data = public["initialOverview"].as_object().cloned();
    let labels = [
        ("player.pmcKd", "pmcKdRatio", ""),
        ("player.survivalRate", "pmcSurvivalRate", "%"),
        ("player.pmcRaids", "pmcRaids", ""),
        ("metric.hours", "hoursPlayed", ""),
    ];
    view! {
        <ClientShell lang return_to>
            <div id="rust-player-client">
                <main class=if unavailable {"page-frame"} else {"page-frame profile-page"} aria-busy=(!unavailable).then_some("true")>
                    <h1 class="page-title">{move || if unavailable {language.get().t("seasonal.unavailable")} else {title.clone()}}</h1>
                    {metric_data.map(|metrics| view! {
                        <dl class="profile-metrics">
                            {labels.into_iter().map(|(key, field, suffix)| {
                                let value = metrics.get(field).filter(|v| v.is_number()).map(|v| format!("{v}{suffix}"));
                                view! { <div class="profile-metric"><dt>{move || language.get().t(key)}</dt>
                                    <dd>{move || value.clone().unwrap_or_else(|| language.get().t("common.notAvailable"))}</dd></div> }
                            }).collect_view()}
                        </dl>
                    })}
                    {if unavailable {
                        view! { <a href="/" class="mt-6 inline-block text-[var(--accent)] hover:underline">{lang.t("common.back")}</a> }.into_any()
                    } else {
                        view! { <p role="status">{move || language.get().t("common.loading")}</p> }.into_any()
                    }}
                </main>
            </div>
            <script id="rust-player-initial" type="application/json" inner_html=initial></script>
            {(!unavailable).then(|| view! { <script type="module" src=client_path></script> })}
        </ClientShell>
    }
}

#[cfg(feature = "ssr")]
pub fn player_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
    css: String,
    initial: String,
) -> impl IntoView {
    page_document_plus_style(
        lang,
        package,
        false,
        Some(css),
        view! {
            <PlayerApp lang return_to client_path initial/>
        },
    )
}

#[cfg(feature = "ssr")]
#[component]
pub fn PopulationApp(
    lang: Lang,
    return_to: String,
    client_path: String,
    initial: String,
    label: String,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    let public: serde_json::Value = serde_json::from_str(&initial).unwrap_or_default();
    let unavailable = public["mode"] == "seasonal" && public["cycleId"].is_null();
    view! {
        <ClientShell lang return_to>
            <div id="rust-population-client">
                <main class="page-frame" aria-busy=(!unavailable).then_some("true")>
                    <h1 class="page-title">{move || language.get().t(if unavailable {"seasonal.unavailable"} else {&label})}</h1>
                    {if unavailable {None} else {Some(view! { <p role="status">{move || language.get().t("common.loading")}</p> })}}
                </main>
            </div>
            <script id="rust-population-initial" type="application/json" inner_html=initial></script>
            <script type="module" src=client_path></script>
        </ClientShell>
    }
}

#[cfg(feature = "ssr")]
pub fn population_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
    css: String,
    initial: String,
    label: String,
) -> impl IntoView {
    page_document_plus_style(
        lang,
        package,
        false,
        Some(css),
        view! {
            <PopulationApp lang return_to client_path initial label/>
        },
    )
}

#[island]
pub fn AccountApp(lang: Lang, return_to: String, client_path: String) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {
        <SiteShell lang=language return_to>
            <div id="rust-account-client" data-after-rust-shell="true">
                <main class="page-frame max-w-3xl" aria-busy="true">
                    <h1 class="page-title">{move || language.get().t("profile.title")}</h1>
                    <p role="status">{move || language.get().t("common.loading")}</p>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </SiteShell>
    }
}

#[cfg(feature = "ssr")]
pub fn account_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
) -> impl IntoView {
    page_document(
        lang,
        package,
        false,
        view! {<AccountApp lang return_to client_path/>},
    )
}

#[island]
pub fn SupportApp(
    lang: Lang,
    return_to: String,
    client_path: String,
    github: String,
    discord: String,
    editor: bool,
) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {
        <SiteShell lang=language return_to>
            <div id="rust-support-client" data-after-rust-shell="true"
                data-github-url=github data-discord-url=discord data-support-editor=if editor {"true"} else {"false"}>
                <main class="page-frame project-page" aria-busy="true">
                    <header class="project-page__hero">
                        <p class="page-kicker">{move || language.get().t("support.kicker")}</p>
                        <h1 class="page-title">{move || language.get().t("support.title")}</h1>
                        <p class="project-page__lead">{move || language.get().t("support.intro")}</p>
                    </header>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </SiteShell>
    }
}

#[cfg(feature = "ssr")]
pub fn support_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
    github: String,
    discord: String,
    editor: bool,
) -> impl IntoView {
    page_document(
        lang,
        package,
        false,
        view! {<SupportApp lang return_to client_path github discord editor/>},
    )
}

#[island]
pub fn AdminApp(lang: Lang, return_to: String, client_path: String) -> impl IntoView {
    let language = RwSignal::new(lang);
    view! {
        <SiteShell lang=language return_to>
            <div id="rust-admin-client" data-after-rust-shell="true">
                <main class="page-frame" aria-busy="true">
                    <h1 class="page-title">{move || language.get().t("admin.title")}</h1>
                    <p role="status">{move || language.get().t("common.loading")}</p>
                </main>
            </div>
            <script type="module" src=client_path></script>
        </SiteShell>
    }
}

#[cfg(feature = "ssr")]
pub fn admin_document(
    lang: Lang,
    package: String,
    return_to: String,
    client_path: String,
) -> impl IntoView {
    page_document(
        lang,
        package,
        false,
        view! {<AdminApp lang return_to client_path/>},
    )
}

#[island]
pub fn NotFoundApp(lang: Lang) -> impl IntoView {
    let language = RwSignal::new(lang);
    let return_to = "/".to_owned();
    view! {
        <SiteShell lang=language return_to>
            <main class="page-frame">
                <p class="page-kicker">"404"</p>
                <h1 class="page-title">{move || language.get().t("notFound.title")}</h1>
                <p class="mt-5 max-w-2xl text-[var(--muted)]">{move || language.get().t("notFound.description")}</p>
                <a href="/" class="mt-6 inline-block text-[var(--accent)] hover:underline">{move || language.get().t("common.back")}</a>
            </main>
        </SiteShell>
    }
}

#[cfg(feature = "ssr")]
pub fn not_found_document(lang: Lang, package: String) -> impl IntoView {
    page_document(lang, package, false, view! {<NotFoundApp lang/>})
}

#[cfg(feature = "ssr")]
fn page_document(
    lang: Lang,
    package: String,
    with_legacy_contact: bool,
    body: impl IntoView,
) -> impl IntoView {
    page_document_plus_style(lang, package, with_legacy_contact, None, body)
}

#[cfg(feature = "ssr")]
fn page_document_plus_style(
    lang: Lang,
    package: String,
    with_legacy_contact: bool,
    style: Option<String>,
    body: impl IntoView,
) -> impl IntoView {
    let options = LeptosOptions::builder()
        .output_name("tarkov_ui")
        .site_pkg_dir(package.clone())
        .build();
    view! {
        <!DOCTYPE html>
        <html lang=lang.as_str() class="h-full antialiased">
            <head>
                <meta charset="utf-8"/>
                <meta name="viewport" content="width=device-width, initial-scale=1"/>
                <title>{lang.t("meta.title")}</title>
                <meta name="description" content=lang.t("meta.description")/>
                <link rel="icon" href="/favicon.ico"/>
                <link rel="icon" type="image/svg+xml" sizes="any" href="/icon.svg"/>
                <link rel="stylesheet" href=format!("/{package}/tarkov_ui.css")/>
                {style.map(|href| view! { <link rel="stylesheet" href=href/> })}
                <script type="module" nonce=leptos::nonce::use_nonce()>{BOUND_ISLAND_IDLE}</script>
                <HydrationScripts options islands=true/>
            </head>
            <body class="min-h-full flex flex-col bg-[var(--background)] text-[var(--foreground)]">
                {body}
                <script id="rust-ui-messages" type="application/json" inner_html=crate::i18n::document_messages(lang, with_legacy_contact)></script>
            </body>
        </html>
    }
}
