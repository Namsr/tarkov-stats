use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn settings() -> Settings {
    Settings {
        site_key: "synthetic-widget-key-0000".to_owned(),
        signing: hmac::Key::new(hmac::HMAC_SHA256, &[7; 32]),
        upstream: hmac::Key::new(hmac::HMAC_SHA256, &[9; 32]),
        hosts: HOSTS[..2].iter().map(|s| s.to_string()).collect(),
        bind: "127.0.0.1:0".parse().unwrap(),
    }
}

fn proof() -> String {
    URL_SAFE_NO_PAD.encode(
        hmac::sign(
            &settings().upstream,
            b"tarkovstats-profile-admission-proxy-v1",
        )
        .as_ref(),
    )
}

struct Fixture {
    base: String,
    client: reqwest::Client,
    calls: Arc<AtomicUsize>,
    redirect_count: Arc<AtomicUsize>,
}

impl Fixture {
    async fn start() -> Self {
        use axum::{
            Router,
            routing::{get, post},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let redirect_count = Arc::new(AtomicUsize::new(0));
        let received = calls.clone();
        let followed = redirect_count.clone();
        let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let verify_url =
            Url::parse(&format!("http://{}/verify", provider.local_addr().unwrap())).unwrap();
        let mock = Router::new()
            .route(
                "/verify",
                post(move |body: String| {
                    let received = received.clone();
                    async move {
                        received.fetch_add(1, Ordering::Relaxed);
                        let fields: HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes())
                            .into_owned()
                            .collect();
                        assert_eq!(
                            fields.get("secret").map(String::as_str),
                            Some("synthetic-secret")
                        );
                        let token = fields.get("response").map(String::as_str);
                        if token == Some("delay") {
                            tokio::time::sleep(Duration::from_millis(3650)).await;
                        }
                        if token == Some("malformed") {
                            return (StatusCode::OK, "{").into_response();
                        }
                        if token == Some("unavailable") {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        if token == Some("redirect") {
                            return (StatusCode::FOUND, [("location", "/unexpected")])
                                .into_response();
                        }
                        if token == Some("huge") {
                            return (StatusCode::OK, "0".repeat(17000)).into_response();
                        }
                        axum::Json(serde_json::json!({
                        "success": !matches!(token, Some("denied")|None),
                        "hostname":if token==Some("other-host"){HOSTS[1]}else{HOSTS[0]},
                        "action":if token==Some("other-action"){"not-the-profile-check"}else{ACTION}
                    })).into_response()
                    }
                }),
            )
            .route(
                "/unexpected",
                get(move || {
                    let followed = followed.clone();
                    async move {
                        followed.fetch_add(1, Ordering::Relaxed);
                    }
                }),
            );
        tokio::spawn(async move { axum::serve(provider, mock).await.unwrap() });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let application = app(settings(), "synthetic-secret".into(), verify_url).unwrap();
        tokio::spawn(listen(listener, application, std::future::pending()));
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            base,
            client,
            calls,
            redirect_count,
        }
    }

    fn proxied(&self, method: Method, path: &str, host: &str, ip: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("host", host)
            .header("x-profile-client-ip", ip)
            .header("x-profile-proxy-auth", proof())
    }

    fn admit(&self, host: &str, ip: &str, uri: &str) -> reqwest::RequestBuilder {
        self.proxied(Method::GET, "/internal/profile-admission", host, ip)
            .header("x-forwarded-uri", uri)
    }

    fn verify(&self, host: &str, ip: &str, body: &str) -> reqwest::RequestBuilder {
        self.proxied(Method::POST, CHALLENGE, host, ip)
            .header("origin", format!("https://{host}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body.to_owned())
    }
}

#[tokio::test]
async fn headers_target_and_readiness() {
    let f = Fixture::start().await;
    assert_eq!(
        f.client
            .get(format!("{}/__health", f.base))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let ip = "192.0.2.1";
    assert_eq!(
        f.client
            .get(format!("{}/internal/profile-admission", f.base))
            .header("host", HOSTS[0])
            .header("x-profile-client-ip", ip)
            .header("x-forwarded-uri", "/player/regular/1")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        f.admit(HOSTS[0], ip, "/player/regular/1")
            .header("x-profile-proxy-auth", proof())
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        f.admit(HOSTS[0], ip, "/player/regular/1")
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        f.admit("unknown.example", ip, "/player/regular/1")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        f.admit(HOSTS[0], "invalid-ip", "/player/regular/1")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        f.admit(HOSTS[0], ip, "/outside")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let html = f
        .proxied(
            Method::GET,
            "/__profile-check?return=%2Fplayer%2Fregular%2F1%3F_rsc%3Ddemo%26x%3Dfixture",
            HOSTS[0],
            ip,
        )
        .header("accept-language", "ru-RU")
        .send()
        .await
        .unwrap();
    assert_eq!(html.status(), 200);
    assert_eq!(html.headers()["cache-control"], "private, no-store");
    let csp = html.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    let nonce = csp
        .split_once("'nonce-")
        .unwrap()
        .1
        .split('\'')
        .next()
        .unwrap();
    let body = html.text().await.unwrap();
    assert!(body.contains("Проверка браузера"));
    assert!(body.contains(&format!("nonce=\"{nonce}\"")));
    assert!(body.contains("value=\"/player/regular/1?x=fixture\""));
    assert!(!body.contains("_rsc"));
    assert_eq!(f.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn budgets_keep_html_api_and_react_navigation_distinct() {
    let f = Fixture::start().await;
    let ip = "192.0.2.10";
    for _ in 0..20 {
        assert_eq!(
            f.admit(HOSTS[2], ip, "/player/regular/1")
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
    }
    let limited = f
        .admit(HOSTS[2], ip, "/player/regular/1")
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);
    assert_eq!(limited.headers()["retry-after"], "10");
    for i in 1..50 {
        assert_eq!(
            f.admit(HOSTS[0], &format!("198.51.100.{i}"), "/player/regular/1")
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
    }
    let page = f
        .admit(HOSTS[0], "198.51.100.50", "/player/regular/1")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 302);
    let rsc = f
        .admit(HOSTS[0], "198.51.100.55", "/player/regular/1")
        .header("rsc", "0")
        .header("rsc", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(rsc.status(), 429);
    assert!(!rsc.headers().contains_key("content-security-policy"));
    assert_eq!(
        page.headers()["location"],
        "/__profile-check?return=%2Fplayer%2Fregular%2F1"
    );
    assert_eq!(
        f.admit(HOSTS[0], "198.51.100.51", "/player/regular/1")
            .header("rsc", "1")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(
        f.admit(HOSTS[2], "198.51.100.51", "/player/regular/1")
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    for i in 1..=100 {
        assert_eq!(
            f.admit(HOSTS[0], &format!("203.0.113.{i}"), "/api/player/profile")
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
    }
    assert_eq!(
        f.admit(HOSTS[0], "203.0.113.101", "/api/player/profile")
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
}

#[tokio::test]
async fn provider_errors_fail_closed_and_verified_cookie_is_host_bound() {
    let f = Fixture::start().await;
    let body = |response| format!("return=%2Fplayer%2Fregular%2F1&token={response}");
    for (i, (token, status)) in [
        ("other-host", 403),
        ("other-action", 403),
        ("denied", 403),
        ("delay", 503),
        ("malformed", 503),
        ("unavailable", 503),
        ("redirect", 503),
        ("huge", 503),
    ]
    .into_iter()
    .enumerate()
    {
        let result = f
            .verify(HOSTS[0], &format!("192.0.2.{}", i + 1), &body(token))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), status, "{token}");
        assert!(!result.headers().contains_key("set-cookie"));
    }
    assert_eq!(f.redirect_count.load(Ordering::Relaxed), 0);
    let ip = "203.0.113.150";
    assert_eq!(
        f.verify(
            HOSTS[0],
            ip,
            "return=%2Fplayer%2Fregular%2F1&token=&token=accepted"
        )
        .send()
        .await
        .unwrap()
        .status(),
        400
    );
    assert_eq!(
        f.verify(HOSTS[2], ip, &body("accepted"))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let accepted = f
        .verify(HOSTS[0], ip, &body("accepted"))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), 303);
    let cookie = accepted.headers()["set-cookie"].to_str().unwrap();
    let (value, attrs) = cookie.split_once(';').unwrap();
    assert_eq!(attrs, " Path=/; Secure; HttpOnly; SameSite=Lax");
    assert_eq!(accepted.headers()["location"], "/player/regular/1");
    for (host, address, status) in [
        (HOSTS[0], ip, 303),
        (HOSTS[1], ip, 200),
        (HOSTS[0], "203.0.113.151", 200),
    ] {
        assert_eq!(
            f.proxied(
                Method::GET,
                "/__profile-check?return=%2Fplayer%2Fregular%2F1",
                host,
                address
            )
            .header("cookie", value)
            .send()
            .await
            .unwrap()
            .status(),
            status
        );
    }
    let token_count = f.calls.load(Ordering::Relaxed);
    for _ in 0..5 {
        assert_eq!(
            f.verify(HOSTS[0], "203.0.113.160", &body("denied"))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        f.verify(HOSTS[0], "203.0.113.160", &body("denied"))
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    assert_eq!(f.calls.load(Ordering::Relaxed), token_count + 5);
}

#[test]
fn existing_hmac_cookie_fixture_and_window_expiry() {
    let ip = "192.0.2.9";
    let expiry = "2147483647";
    // Generated with the old JS HMAC-SHA256 implementation and synthetic key [7;32].
    let replay = "aBR0v-OhxADYGKo0Ave9Fao1d6BkuJlQFXht0C_0sl4";
    let mut headers = HeaderMap::new();
    headers.insert(
        "cookie",
        format!("{COOKIE}={expiry}.{replay}").parse().unwrap(),
    );
    assert!(pass(&settings().signing, &headers, HOSTS[0], ip));
    assert!(!pass(&settings().signing, &headers, HOSTS[0], "192.0.2.8"));
    let now = Instant::now();
    let mut window = Window::default();
    window.register(now, 1);
    assert!(window.active(now));
    assert!(!window.active(now + Duration::from_secs(60)));

    let mut buckets = Buckets::default();
    let ip = ip.parse().unwrap();
    assert!(buckets.take(ip, now, 3.0, 1.0));
    assert!(!buckets.take(ip, now + Duration::from_millis(330), 3.0, 1.0));
    assert!(buckets.take(ip, now + Duration::from_millis(340), 3.0, 1.0));
}

#[tokio::test]
async fn overload_and_size_budget_do_not_contact_more_verifiers() {
    let f = Fixture::start().await;
    let large = format!("token={}&return=%2Fplayer", "A".repeat(8192));
    assert_eq!(
        f.verify(HOSTS[0], "192.0.2.200", &large)
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    let requests: Vec<_> = (1..=5)
        .map(|i| {
            let request = f.verify(
                HOSTS[0],
                &format!("198.51.100.{i}"),
                "return=%2Fplayer%2Fregular%2F1&token=delay",
            );
            tokio::spawn(async move {
                let response = request.send().await.unwrap();
                assert!(!response.headers().contains_key("set-cookie"));
                response.status().as_u16()
            })
        })
        .collect();
    let mut statuses = Vec::new();
    for request in requests {
        statuses.push(request.await.unwrap());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [429, 503, 503, 503, 503]);
    assert_eq!(f.calls.load(Ordering::Relaxed), 4);
}
