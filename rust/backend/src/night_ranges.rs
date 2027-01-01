//! Bounded transport for the isolated night job and promoted UNTAR profiles.
use flate2::read::MultiGzDecoder;
use reqwest::{Client, Response, StatusCode, header::*};
use std::{fs, io::Read, path::PathBuf, time::Duration};

const STEP: usize = 12 * 1024;
const MAX: usize = 128 * 1024 * 1024;
const ORIGIN: &str = "https://players.tarkov.dev/";
type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn enabled() -> bool {
    std::env::var_os("TARKOVSTATS_NIGHT_RANGES").is_some()
        && std::env::var("TARKOVSTATS_NIGHT_SCOPE").as_deref() == Ok("offseason")
}

// The standalone collector and promoted web server share the same upstream.
pub(crate) fn untar(url: &str) -> bool {
    url.starts_with("https://players.tarkov.dev/pvp-season/")
        && std::env::var("TARKOVSTATS_UNTAR_RANGES").as_deref() == Ok("true")
        && std::env::var("SEASONAL_CYCLE_ID").as_deref() == Ok("untar-control-s2")
}

fn validate(
    range: &str,
    offset: usize,
    total: Option<usize>,
    limit: usize,
) -> Result<(usize, usize)> {
    let (_, n) = range.split_once('/').ok_or("missing range total")?;
    let n: usize = n.parse().map_err(|_| "invalid range total")?;
    if n > limit || n <= offset || total.is_some_and(|t| t != n) {
        return Err("invalid or changed source size");
    }
    let end = (offset + STEP).min(n);
    if range != format!("bytes {offset}-{}/{n}", end - 1) {
        return Err("non-contiguous range");
    }
    Ok((end, n))
}

fn decode(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    MultiGzDecoder::new(data)
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| "corrupt gzip source")?;
    if out.is_empty() || out.len() > limit {
        return Err("invalid decoded source size");
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WireCoding {
    Gzip,
    Identity,
}

fn wire_coding(h: &HeaderMap, profile: bool) -> Result<WireCoding> {
    let mut values = h.get_all(CONTENT_ENCODING).iter();
    let value = values.next().map(|v| v.as_bytes());
    if values.next().is_some() {
        return Err("multiple content encodings");
    }
    match value {
        Some(v) if v.eq_ignore_ascii_case(b"gzip") => Ok(WireCoding::Gzip),
        None if profile => Ok(WireCoding::Identity),
        Some(v) if profile && v.eq_ignore_ascii_case(b"identity") => Ok(WireCoding::Identity),
        _ => Err("unsupported content encoding"),
    }
}

fn assemble(bytes: Vec<u8>, limit: usize, coding: WireCoding) -> Result<Vec<u8>> {
    match coding {
        WireCoding::Gzip => decode(&bytes, limit),
        WireCoding::Identity if !bytes.is_empty() && bytes.len() <= limit => Ok(bytes),
        WireCoding::Identity => Err("invalid identity source size"),
    }
}

pub(crate) fn profile_bytes(headers: &HeaderMap, bytes: Vec<u8>, limit: usize) -> Result<Vec<u8>> {
    assemble(bytes, limit, wire_coding(headers, true)?)
}

fn response(status: StatusCode, headers: &HeaderMap, data: Vec<u8>) -> Result<Response> {
    let mut builder = axum::http::Response::builder().status(status);
    for key in [ETAG, LAST_MODIFIED] {
        if let Some(value) = headers.get(&key) {
            builder = builder.header(key, value);
        }
    }
    builder
        .body(data)
        .map(Response::from)
        .map_err(|_| "invalid source metadata")
}

// A CDN may ignore Range and send one complete object. Never combine that
// response with earlier parts or accept it in place of a validated feed.
async fn whole_profile(mut r: Response, limit: usize) -> Result<Response> {
    if r.headers().contains_key(CONTENT_RANGE) {
        return Err("ambiguous profile response");
    }
    let coding = wire_coding(r.headers(), true)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = r.chunk().await.map_err(|_| "interrupted profile")? {
        if chunk.len() > limit - bytes.len() {
            return Err("oversized profile");
        }
        bytes.extend_from_slice(&chunk);
    }
    response(StatusCode::OK, r.headers(), assemble(bytes, limit, coding)?)
}

pub(crate) async fn download(request: reqwest::RequestBuilder, profile: bool) -> Result<Response> {
    let request = request.build().map_err(|_| "invalid request")?;
    let url = request.url();
    if !url.as_str().starts_with(ORIGIN) {
        return Err("unexpected origin");
    }
    let client = range_client()?;
    let limit = if profile { 8 * 1024 * 1024 } else { MAX };
    download_parts(&client, &request, profile, false, limit).await
}

fn range_client() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .http1_only()
        .pool_max_idle_per_host(0)
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("tarkovstats.ru")
        .build()
        .map_err(|_| "client unavailable")
}

// The reference writer calls only the four fixed static documents. Reuse
// segment/validator/decompression checks, not the player-feed origin policy.
pub(crate) async fn catalog_document(
    source: &crate::tracked_pve_http::Source,
    resource: &str,
    limit: usize,
) -> Result<serde_json::Value> {
    if !matches!(resource, "tasks" | "tasks_en" | "tasks_ru" | "season") {
        return Err("invalid reference resource");
    }
    let url = source.seasonal_profile_url(
        url::Url::parse(&format!("https://json.tarkov.dev/pvp-season/{resource}"))
            .map_err(|_| "invalid catalog URL")?,
    );
    let request = source
        .client
        .get(url)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, "tarkovstats.ru")
        .header(CACHE_CONTROL, "no-cache")
        .build()
        .map_err(|_| "invalid reference request")?;
    // A normal complete download is one request on healthy networks. The VPS
    // can interrupt large bodies; retry those with strongly validated ranges.
    if let Ok(r) = source
        .client
        .execute(request.try_clone().ok_or("invalid reference request")?)
        .await
    {
        if r.status() == StatusCode::OK {
            if let Ok(r) = whole_profile(r, limit).await
                && let Ok(b) = r.bytes().await
                && let Ok(value) = serde_json::from_slice(&b)
            {
                return Ok(value);
            }
        } else if r.status() != StatusCode::PARTIAL_CONTENT {
            return Err("reference HTTP unavailable");
        }
    }
    // Match the proven VPS transport: fresh HTTP/1 connections per segment.
    // The strictly loopback debug fixture uses its existing no-proxy client.
    let client = if request.url().scheme() == "https" {
        range_client()?
    } else {
        source.client.clone()
    };
    let r = download_parts(&client, &request, false, true, limit).await?;
    if r.status() != StatusCode::OK {
        return Err("unexpected reference status");
    }
    serde_json::from_slice(&r.bytes().await.map_err(|_| "incomplete reference body")?)
        .map_err(|_| "invalid reference JSON")
}

async fn download_parts(
    client: &Client,
    request: &reqwest::Request,
    profile: bool,
    catalog: bool,
    limit: usize,
) -> Result<Response> {
    let url = request.url();
    let mut bytes = Vec::new();
    let mut total = None;
    let mut headers = HeaderMap::new();
    let mut retries = 0;
    let mut coding = None;
    'parts: loop {
        let start = bytes.len();
        let mut part = client
            .get(url.clone())
            .header(ACCEPT_ENCODING, "gzip")
            .header(
                RANGE,
                format!(
                    "bytes={start}-{}",
                    (start + STEP).min(total.unwrap_or(limit)) - 1
                ),
            );
        for key in [
            ACCEPT,
            USER_AGENT,
            CACHE_CONTROL,
            IF_NONE_MATCH,
            IF_MODIFIED_SINCE,
        ] {
            if (start == 0 || key == ACCEPT || key == USER_AGENT || key == CACHE_CONTROL)
                && let Some(v) = request.headers().get(&key)
            {
                part = part.header(key, v);
            }
        }
        if start > 0 {
            part = part.header(IF_MATCH, &headers[ETAG]);
        }
        let begin = tokio::time::Instant::now();
        let sent = part.send().await;
        if !profile && !catalog {
            tokio::time::sleep_until(begin + Duration::from_millis(500)).await;
        }
        let mut r = match sent {
            Ok(r)
                if !profile
                    && retries < 2
                    && r.status().is_server_error()
                    && !r.headers().contains_key(RETRY_AFTER) =>
            {
                retries += 1;
                tokio::time::sleep(Duration::from_secs(retries)).await;
                continue;
            }
            Ok(r) => r,
            Err(_) if !profile && retries < 2 => {
                retries += 1;
                tokio::time::sleep(Duration::from_secs(retries)).await;
                continue;
            }
            Err(_) => return Err("range request failed"),
        };
        if start == 0
            && (r.status() == StatusCode::NOT_MODIFIED
                || (profile && r.status() == StatusCode::NOT_FOUND))
        {
            return Ok(r);
        }
        if start == 0
            && (catalog || (profile && untar(url.as_str())))
            && r.status() == StatusCode::OK
        {
            return whole_profile(r, limit).await;
        }
        if r.status() != StatusCode::PARTIAL_CONTENT {
            return Err("expected partial response");
        }
        let current = wire_coding(r.headers(), profile || catalog)?;
        if coding.is_some_and(|previous| previous != current) {
            return Err("changed content encoding");
        }
        coding = Some(current);
        let h = r.headers();
        let tag = h
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing entity tag")?;
        if tag.len() < 3
            || !tag.starts_with('"')
            || !tag.ends_with('"')
            || (start > 0 && headers[ETAG] != tag)
        {
            return Err("weak or changed entity tag");
        }
        let range = h
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing content range")?;
        let (end, n) = validate(range, start, total, limit)?;
        if start == 0 {
            headers = h.clone();
            total = Some(n);
        }
        while bytes.len() < end {
            let chunk = match r.chunk().await {
                Ok(Some(chunk)) => chunk,
                _ if !profile && retries < 2 => {
                    bytes.truncate(start);
                    retries += 1;
                    tokio::time::sleep(Duration::from_secs(retries)).await;
                    continue 'parts;
                }
                _ => return Err("interrupted range"),
            };
            if bytes.len() + chunk.len() > end {
                return Err("oversized range");
            }
            bytes.extend_from_slice(&chunk);
        }
        if r.chunk().await.map_err(|_| "interrupted range")?.is_some() {
            return Err("oversized range");
        }
        if end == n {
            break;
        }
        retries = 0;
    }
    let decoded = assemble(bytes, limit, coding.ok_or("missing source encoding")?)?;
    response(StatusCode::OK, &headers, decoded)
}

fn feed_path(mode: &str) -> Result<PathBuf> {
    if !matches!(mode, "profile" | "pve" | "arena") {
        return Err("invalid feed scope");
    }
    Ok(PathBuf::from(
        std::env::var_os("TARKOVSTATS_NIGHT_RANGES").ok_or("missing staging directory")?,
    )
    .join(mode))
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn stage() -> Result<()> {
    if !enabled() {
        return Err("night transport disabled");
    }
    let client = crate::tarkov_xp_reference::client().map_err(|_| "client unavailable")?;
    for mode in ["arena", "pve", "profile"] {
        let url = format!("{ORIGIN}{mode}/updated.json?v={}", crate::now_ms() / 900000);
        let r = tokio::time::timeout(
            Duration::from_secs(1800),
            download(
                client
                    .get(url)
                    .header(CACHE_CONTROL, "no-cache, no-store, max-age=0"),
                false,
            ),
        )
        .await
        .map_err(|_| "feed staging deadline")??;
        if r.status() != StatusCode::OK {
            return Err("missing feed");
        }
        let tag = r.headers()[ETAG].as_bytes().to_vec();
        let body = r.bytes().await.map_err(|_| "invalid feed")?;
        let _: serde::de::IgnoredAny =
            serde_json::from_slice(&body).map_err(|_| "invalid feed JSON")?;
        let path = feed_path(mode)?;
        fs::write(&path, &body).map_err(|_| "feed write failed")?;
        fs::write(path.with_extension("etag"), tag).map_err(|_| "tag write failed")?;
        eprintln!("validated {mode} feed bytes={}", body.len());
    }
    Ok(())
}

pub(crate) fn feed(endpoint: &str, etag: Option<&str>) -> Result<Option<(std::fs::File, String)>> {
    let mode = endpoint
        .strip_prefix(ORIGIN)
        .and_then(|s| s.strip_suffix("/updated.json"))
        .ok_or("invalid feed URL")?;
    let path = feed_path(mode)?;
    let tag = fs::read_to_string(path.with_extension("etag")).map_err(|_| "missing staged tag")?;
    // stage() produced a strong HTTP validator. Reject damaged sidecars even on a conditional read.
    if tag.len() < 3
        || !tag.starts_with('"')
        || !tag.ends_with('"')
        || tag.parse::<HeaderValue>().is_err()
    {
        return Err("invalid staged tag");
    }
    if etag.is_some_and(|x| x.strip_prefix("W/").unwrap_or(x) == tag) {
        return Ok(None);
    }
    let file = std::fs::File::open(path).map_err(|_| "missing staged feed")?;
    let meta = file.metadata().map_err(|_| "invalid staged feed")?;
    if !meta.is_file() || meta.len() > MAX as u64 {
        return Err("invalid staged feed size");
    }
    Ok(Some((file, tag)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn whole_profile_is_bounded_and_unambiguous() {
        let make = |bytes: Vec<u8>| response(StatusCode::OK, &HeaderMap::new(), bytes).unwrap();
        let result = whole_profile(make(b"{}".to_vec()), 2).await.unwrap();
        assert_eq!(result.bytes().await.unwrap().as_ref(), b"{}");
        assert!(whole_profile(make(b"{}".to_vec()), 1).await.is_err());
        assert!(whole_profile(make(vec![]), 2).await.is_err());
        let mut partial = make(b"{}".to_vec());
        partial
            .headers_mut()
            .insert(CONTENT_RANGE, HeaderValue::from_static("bytes 0-1/4"));
        assert!(whole_profile(partial, 2).await.is_err());
    }
    #[test]
    fn exact_ranges_only() {
        assert_eq!(
            validate("bytes 0-12287/12300", 0, None, MAX),
            Ok((12288, 12300))
        );
        assert_eq!(
            validate("bytes 12288-12299/12300", STEP, Some(12300), MAX),
            Ok((12300, 12300))
        );
        for s in [
            "bytes 0-12299/12300",
            "bytes 12288-12299/12301",
            "bytes 12288-12298/12300",
            "bytes */12300",
        ] {
            assert!(validate(s, STEP, Some(12300), MAX).is_err());
        }
        assert!(validate("bytes 0-1/2", 0, None, 1).is_err());
    }
    #[test]
    fn valid_identity_profiles_do_not_require_gzip_and_feeds_stay_strict() {
        let mut h = HeaderMap::new();
        assert_eq!(wire_coding(&h, true), Ok(WireCoding::Identity));
        assert!(wire_coding(&h, false).is_err());
        let json = br#"{"aid":12}"#;
        assert_eq!(
            assemble(json.to_vec(), json.len(), WireCoding::Identity).unwrap(),
            json
        );
        assert!(assemble(json.to_vec(), json.len() - 1, WireCoding::Identity).is_err());
        assert!(assemble(vec![], 10, WireCoding::Identity).is_err());
        h.insert(CONTENT_ENCODING, HeaderValue::from_static("identity"));
        assert_eq!(wire_coding(&h, true), Ok(WireCoding::Identity));
        h.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(wire_coding(&h, false), Ok(WireCoding::Gzip));
        h.append(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert!(wire_coding(&h, true).is_err());
        h.insert(CONTENT_ENCODING, HeaderValue::from_static("br"));
        assert!(wire_coding(&h, true).is_err());
    }
    #[test]
    fn reject_corrupt_and_oversize() {
        use std::io::Write;
        let mut w = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        w.write_all(b"{}").unwrap();
        let mut raw = w.finish().unwrap();
        assert_eq!(decode(&raw, 2).unwrap(), b"{}");
        assert!(decode(&raw, 1).is_err());
        raw.pop();
        assert!(decode(&raw, 2).is_err());
    }
}
