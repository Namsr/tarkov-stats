use super::{DAY, Query};
use crate::{arena, config};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    time::Duration,
};
use url::Url;

const MAX_BODY: usize = 8 * 1024 * 1024;
const URL: &str = "https://api.cloudflare.com/client/v4/graphql";
const GRAPHQL: &str = include_str!("traffic.graphql");
pub(super) struct Client {
    account: Option<String>,
    token: Option<String>,
    http: Option<reqwest::Client>,
    endpoint: Url,
}
impl Client {
    pub fn new() -> Self {
        let account = env::var("CLOUDFLARE_ACCOUNT_ID")
            .ok()
            .filter(|s| !s.is_empty());
        let token = env::var("CLOUDFLARE_ANALYTICS_API_TOKEN")
            .ok()
            .filter(|s| !s.is_empty());
        let endpoint = test_url().unwrap_or_else(|| Url::parse(URL).expect("fixed provider URL"));
        let http = if account.is_some() && token.is_some() {
            reqwest::Client::builder()
                .https_only(endpoint.scheme() == "https")
                .timeout(Duration::from_secs(10))
                .connect_timeout(Duration::from_secs(4))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .ok()
        } else {
            None
        };
        Self {
            account,
            token,
            http,
            endpoint,
        }
    }

    pub async fn read(&self, query: Query, from: i64, to: i64) -> Value {
        let (Some(account), Some(token)) = (&self.account, &self.token) else {
            return empty(from, to, Some("not_configured"));
        };
        match self.fetch(account, token, from, to).await {
            Ok(value) => parse(&value, query, from, to),
            Err(reason) => empty(from, to, Some(reason)),
        }
    }

    async fn fetch(
        &self,
        account: &str,
        token: &str,
        from: i64,
        to: i64,
    ) -> Result<Value, &'static str> {
        const ERROR: &str = "upstream_error";
        let http = self.http.as_ref().ok_or(ERROR)?;
        let mut response = http.post(self.endpoint.clone()).bearer_auth(token)
            .header("content-type","application/json").header("accept","application/json")
            .body(json!({"query":GRAPHQL,"variables":{"accountTag":account,"filter":{"AND":[
                {"datetime_geq":iso(from),"datetime_leq":iso(to),"bot":0},
                {"OR":[{"requestHost":"tarkovstats.ru"},{"requestHost":"www.tarkovstats.ru"},
                       {"requestHost":"tarkovstats.online"},{"requestHost":"www.tarkovstats.online"}]}
            ]}}}).to_string()).send().await.map_err(|_|ERROR)?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > MAX_BODY as u64)
        {
            return Err(ERROR);
        }
        let mut body = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(|_| ERROR)? {
            if body.len().saturating_add(bytes.len()) > MAX_BODY {
                return Err(ERROR);
            }
            body.extend_from_slice(&bytes);
        }
        let root: Value = serde_json::from_slice(&body).map_err(|_| ERROR)?;
        if root["errors"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            return Err(ERROR);
        }
        let data = root
            .pointer("/data/viewer/accounts/0")
            .and_then(Value::as_object)
            .ok_or("invalid_response")?;
        if data.values().any(|group| {
            !group.is_null()
                && !group
                    .as_array()
                    .is_some_and(|rows| rows.iter().all(Value::is_object))
        }) {
            return Err(ERROR);
        }
        Ok(Value::Object(data.clone()))
    }
}

fn test_url() -> Option<Url> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let url = Url::parse(&env::var("RUST_TEST_TRAFFIC_FIXTURE_URL").ok()?).ok()?;
    (url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}
fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("system time in supported range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub(super) fn empty(from: i64, to: i64, reason: Option<&'static str>) -> Value {
    let mut output = json!({"available":reason.is_none(),"from":iso(from),"to":iso(to),
        "pageviews":0,"visits":0,"sampled":to-from>7*DAY,"domains":[],"series":[],"pages":[],
        "referrers":[],"countries":[],"devices":[],"browsers":[]});
    if let Some(reason) = reason {
        output["reason"] = json!(reason);
    }
    output
}
fn numeric(value: &Value) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(arena::number))
        .or_else(|| value.as_bool().map(|b| if b { 1.0 } else { 0.0 }))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}
fn host(raw: &str) -> Option<&'static str> {
    let normalized = arena::normalized_host(raw)?;
    match normalized.as_str() {
        "tarkovstats.ru" => Some("tarkovstats.ru"),
        "tarkovstats.online" => Some("tarkovstats.online"),
        _ => None,
    }
}
fn path(raw: &Value) -> String {
    let value = raw
        .as_str()
        .filter(|value| value.starts_with('/'))
        .unwrap_or("/");
    if value == "/admin" || value.starts_with("/admin/") {
        return "/admin".into();
    }
    if value == "/player" || value.starts_with("/player/") {
        return "/player/:account".into();
    }
    let mut previous_slash = false;
    value
        .split('?')
        .next()
        .unwrap_or("/")
        .chars()
        .filter(|ch| {
            let repeated = previous_slash && *ch == '/';
            previous_slash = *ch == '/';
            !repeated
        })
        .collect()
}
fn accepted(group: &Value, query: Query) -> Option<&'static str> {
    let d = &group["dimensions"];
    let name = host(d["requestHost"].as_str()?)?;
    ((query.domain == "all" || name == query.domain) && path(&d["requestPath"]) != "/admin")
        .then_some(name)
}
fn rows<'a>(account: &'a Value, field: &str) -> std::slice::Iter<'a, Value> {
    account[field]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
}
#[derive(Default, Serialize)]
struct Visits {
    pageviews: f64,
    visits: f64,
}
impl Visits {
    fn add(&mut self, entry: &Value) {
        self.pageviews += numeric(&entry["count"]);
        self.visits += numeric(&entry["sum"]["visits"]);
    }
}
#[derive(Serialize)]
struct Rank {
    key: String,
    #[serde(flatten)]
    counts: Visits,
}
fn ranks(account: &Value, query: Query, name: &str, dim: &str) -> Vec<Rank> {
    let mut totals: HashMap<String, Visits> = HashMap::new();
    for row in rows(account, name) {
        let Some(host) = accepted(row, query) else {
            continue;
        };
        let value = &row["dimensions"][dim];
        let key = match name {
            "domains" => host.into(),
            "pages" => path(value),
            "devices" => match value
                .as_str()
                .map(config::trim)
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "mobile" => "mobile",
                "tablet" => "tablet",
                "desktop" => "desktop",
                _ => "unknown",
            }
            .into(),
            _ => value
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("(unknown)")
                .into(),
        };
        totals.entry(key).or_default().add(row);
    }
    let mut result: Vec<_> = totals
        .into_iter()
        .map(|(key, counts)| Rank { key, counts })
        .collect();
    result.sort_by(|a, b| {
        b.counts
            .pageviews
            .total_cmp(&a.counts.pageviews)
            .then_with(|| a.key.to_lowercase().cmp(&b.key.to_lowercase()))
            .then_with(|| b.key.cmp(&a.key))
    });
    result.truncate(50);
    result
}
fn parse(account: &Value, query: Query, from: i64, to: i64) -> Value {
    let mut out = empty(from, to, None);
    let domains = ranks(account, query, "domains", "requestHost");
    let pageviews: f64 = domains.iter().map(|r| r.counts.pageviews).sum();
    let visits: f64 = domains.iter().map(|r| r.counts.visits).sum();
    out["domains"] = json!(domains);
    out["pageviews"] = json!(pageviews);
    out["visits"] = json!(visits);
    for (name, dim) in [
        ("pages", "requestPath"),
        ("referrers", "refererHost"),
        ("countries", "countryName"),
        ("devices", "deviceType"),
        ("browsers", "userAgentBrowser"),
    ] {
        out[name] = json!(ranks(account, query, name, dim));
    }
    let mut buckets: BTreeMap<&str, BTreeMap<&str, Visits>> = BTreeMap::new();
    for row in rows(account, "series") {
        if let Some(host) = accepted(row, query)
            && let Some(at) = row["dimensions"]["datetimeHour"]
                .as_str()
                .filter(|t| !t.is_empty())
        {
            buckets
                .entry(at)
                .or_default()
                .entry(host)
                .or_default()
                .add(row);
        }
    }
    out["series"] = json!(
        buckets
            .into_iter()
            .map(|(at, domains)| json!({"at":at,"domains":domains}))
            .collect::<Vec<_>>()
    );
    out["sampled"] = json!(
        to - from > 7 * DAY
            || account
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .filter_map(Value::as_array)
                .flatten()
                .any(|row| numeric(&row["avg"]["sampleInterval"]) > 1.0)
    );
    out
}
