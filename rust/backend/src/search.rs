use icu_collator::{Collator, CollatorBorrowed};
use icu_locale_core::Locale;
use rusqlite::OptionalExtension;
use serde::Serialize;

#[derive(Clone, Debug)]
pub struct Match {
    pub aid: i64,
    pub mode: &'static str,
    pub cycle_id: String,
    pub name: String,
    pub updated_at: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Profile {
    pub mode: &'static str,
    #[serde(rename = "cycleId")]
    pub cycle_id: String,
    pub name: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Player {
    pub aid: i64,
    pub name: String,
    pub profiles: Vec<Profile>,
}

fn normalized(value: &str) -> String {
    crate::config::trim(value).to_lowercase()
}

#[cfg(windows)]
fn locale_name() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, length: i32) -> i32;
    }
    let mut name = [0u16; 85];
    // Windows exposes the user's default locale, which ICU uses when no locale is requested.
    let length = unsafe { GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
    if length > 1 {
        String::from_utf16(&name[..(length as usize - 1)]).unwrap_or_else(|_| "en-US".into())
    } else {
        "en-US".into()
    }
}
#[cfg(not(windows))]
fn locale_name() -> String {
    // The Node image may override its system locale at runtime; verify it before activation.
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "en-US".into())
}
fn parse_locale(raw: &str) -> Locale {
    let language = raw.split(['.', '@']).next().unwrap_or("").replace('_', "-");
    let language = if language == "C" || language == "POSIX" {
        "en-US"
    } else {
        &language
    };
    language
        .parse()
        .unwrap_or_else(|_| "en-US".parse().expect("valid locale"))
}

pub fn collator() -> Result<CollatorBorrowed<'static>, String> {
    Collator::try_new(parse_locale(&locale_name()).into(), Default::default())
        .map_err(|e| e.to_string())
}

fn mode_order(mode: &str) -> usize {
    match mode {
        "regular" => 0,
        "pve" => 1,
        "arena" => 2,
        "seasonal" => 3,
        _ => 99,
    }
}

pub fn group(
    matches: Vec<Match>,
    nickname: &str,
    limit: usize,
    collator: &CollatorBorrowed<'_>,
) -> Vec<Player> {
    let query = normalized(nickname);
    let mut groups: Vec<Player> = Vec::new();
    for item in matches {
        let position = groups
            .iter()
            .position(|p| p.aid == item.aid)
            .unwrap_or_else(|| {
                groups.push(Player {
                    aid: item.aid,
                    name: String::new(),
                    profiles: Vec::new(),
                });
                groups.len() - 1
            });
        let player = &mut groups[position];
        if !player
            .profiles
            .iter()
            .any(|p| p.mode == item.mode && p.cycle_id == item.cycle_id)
        {
            player.profiles.push(Profile {
                mode: item.mode,
                cycle_id: item.cycle_id,
                name: item.name,
                updated_at: item.updated_at.filter(|n| n.is_finite()),
            });
        }
    }
    for player in &mut groups {
        player.profiles.sort_by(|a, b| {
            let (a_name, b_name) = (normalized(&a.name), normalized(&b.name));
            (b_name == query)
                .cmp(&(a_name == query))
                .then_with(|| collator.compare(&a_name, &b_name))
                .then_with(|| mode_order(a.mode).cmp(&mode_order(b.mode)))
        });
        player.name = player
            .profiles
            .first()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| player.aid.to_string());
    }
    groups.sort_by(|a, b| {
        let exact = |p: &Player| p.profiles.iter().any(|p| normalized(&p.name) == query);
        exact(b)
            .cmp(&exact(a))
            .then_with(|| collator.compare(&normalized(&a.name), &normalized(&b.name)))
            .then_with(|| a.aid.cmp(&b.aid))
    });
    groups.truncate(limit);
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn production_search_locale_matches_node_collation() {
        for name in ["C", "C.UTF-8", "POSIX", "en_US.UTF-8"] {
            assert_eq!(parse_locale(name).to_string(), "en-US");
        }
        assert_eq!(parse_locale("ru_RU.UTF-8").to_string(), "ru-RU");
        let collator = Collator::try_new(parse_locale("C").into(), Default::default()).unwrap();
        let mut names = [
            "ab0",
            "aba",
            "ab-",
            "ab_",
            "ab\u{1f600}",
            "ab\u{e9}",
            "abe\u{301}",
            "ab\u{42f}",
            "ab\u{10400}",
        ];
        names.sort_by(|a, b| collator.compare(a, b));
        assert_eq!(
            names,
            [
                "ab_",
                "ab-",
                "ab\u{1f600}",
                "ab0",
                "aba",
                "ab\u{e9}",
                "abe\u{301}",
                "ab\u{42f}",
                "ab\u{10400}"
            ]
        );
    }

    #[test]
    fn exact_groups_first_enrichment_keeps_mode_profiles_and_limits() {
        let item = |aid, mode, name: &str| Match {
            aid,
            mode,
            name: name.into(),
            cycle_id: "persistent".into(),
            updated_at: None,
        };
        let entries = vec![
            item(3, "regular", "abc-"),
            item(2, "pve", "Other"),
            item(2, "regular", " ABC "),
            item(1, "regular", "abc"),
            item(1, "regular", "ignored"),
        ];
        let result = group(entries, "abc", 2, &collator().unwrap());
        assert_eq!(result.iter().map(|p| p.aid).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(result[1].profiles.len(), 2);
        assert_eq!(result[1].name, " ABC ");
        assert_eq!(result[0].profiles.len(), 1);
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Mode {
    Regular,
    Pve,
    Arena,
    Seasonal,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
            Self::Arena => "arena",
            Self::Seasonal => "seasonal",
        }
    }
    fn table(self) -> &'static str {
        match self {
            Self::Regular => "player_index",
            Self::Pve => "pve_player_index",
            Self::Arena => "arena_player_index",
            Self::Seasonal => "seasonal_player_index",
        }
    }
}

struct Index<'a> {
    db: &'a rusqlite::Connection,
    mode: Mode,
    cycle: &'a str,
    profile_metadata: bool,
}
impl<'a> Index<'a> {
    fn new(db: &'a rusqlite::Connection, mode: Mode, cycle: &'a str) -> Self {
        let metadata = match mode {
            Mode::Regular => "SELECT profile_updated_at FROM players LIMIT 1",
            Mode::Pve | Mode::Arena => "SELECT profile_updated_at, mode FROM mode_players LIMIT 1",
            Mode::Seasonal => {
                "SELECT profile_updated_at, mode, cycle_id FROM player_profiles LIMIT 1"
            }
        };
        let profile_metadata = db
            .prepare(metadata)
            .and_then(|mut s| {
                s.query_row([], |row| {
                    if let rusqlite::types::ValueRef::Integer(value) = row.get_ref(0)?
                        && !(-9007199254740991..=9007199254740991).contains(&value)
                    {
                        return Err(rusqlite::Error::IntegralValueOutOfRange(0, value));
                    }
                    Ok(())
                })
                .optional()
            })
            .is_ok();
        Self {
            db,
            mode,
            cycle,
            profile_metadata,
        }
    }
    fn base_condition(&self) -> String {
        match self.mode {
            Mode::Regular => "1=1".into(),
            Mode::Pve => "i.mode='pve'".into(),
            Mode::Arena => "i.mode='arena'".into(),
            Mode::Seasonal => "i.cycle_id=?".into(),
        }
    }
    fn base_params(&self) -> Vec<rusqlite::types::Value> {
        match self.mode {
            Mode::Seasonal => vec![self.cycle.to_string().into()],
            _ => vec![],
        }
    }
    fn table(&self, previous: bool) -> String {
        format!(
            "{}{}",
            self.mode.table(),
            if previous { "_previous" } else { "" }
        )
    }
    fn populated(&self, previous: bool) -> bool {
        let sql = format!(
            "SELECT i.nickname_lower FROM {} AS i WHERE {} LIMIT 1",
            self.table(previous),
            self.base_condition()
        );
        self.db
            .query_row(&sql, rusqlite::params_from_iter(self.base_params()), |_| {
                Ok(())
            })
            .is_ok()
    }
    fn ready_empty(&self) -> bool {
        let sql = format!(
            "SELECT i.nickname_lower FROM {} AS i WHERE {} LIMIT 1",
            self.table(false),
            self.base_condition()
        );
        if self
            .db
            .prepare(&sql)
            .and_then(|mut s| {
                s.query_row(rusqlite::params_from_iter(self.base_params()), |_| Ok(()))
                    .optional()
            })
            .is_err()
        {
            return false;
        }
        let meta = format!("{}_meta", self.mode.table());
        let (where_sql, parameters): (&str, Vec<rusqlite::types::Value>) = match self.mode {
            Mode::Seasonal => (
                "cycle_id=? AND key='synced_at'",
                vec![self.cycle.to_string().into()],
            ),
            _ => ("key='synced_at'", vec![]),
        };
        self.db
            .query_row(
                &format!("SELECT value FROM {meta} WHERE {where_sql}"),
                rusqlite::params_from_iter(parameters),
                |_| Ok(()),
            )
            .is_ok()
    }
    fn ready(&self) -> bool {
        self.populated(false) || self.populated(true) || self.ready_empty()
    }
    fn rows(
        &self,
        previous: bool,
        filter: &str,
        suffix: &str,
        values: Vec<rusqlite::types::Value>,
    ) -> rusqlite::Result<Vec<Match>> {
        let join = if !self.profile_metadata {
            "".to_owned()
        } else {
            match self.mode {
            Mode::Regular => " LEFT JOIN players AS p ON p.aid=i.aid".into(),
            Mode::Pve | Mode::Arena => format!(" LEFT JOIN mode_players AS p ON p.aid=i.aid AND p.mode='{}'", self.mode.name()),
            Mode::Seasonal => " LEFT JOIN player_profiles AS p ON p.mode='seasonal' AND p.cycle_id=i.cycle_id AND p.aid=i.aid".into(),
        }
        };
        let select = if self.profile_metadata {
            "p.profile_updated_at"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT i.aid,i.nickname,{select} FROM {} AS i{join} WHERE {} AND {filter} AND NOT EXISTS (SELECT 1 FROM excluded_players tombstone WHERE tombstone.aid=i.aid) {suffix}",
            self.table(previous),
            self.base_condition()
        );
        let mut params = self.base_params();
        params.extend(values);
        let mut statement = self.db.prepare(&sql)?;
        let iter = statement.query_map(rusqlite::params_from_iter(params), |row| {
            let aid: i64 = row.get(0)?;
            if !(-9007199254740991..=9007199254740991).contains(&aid) {
                return Err(rusqlite::Error::IntegralValueOutOfRange(0, aid));
            }
            let updated_at = match row.get_ref(2)? {
                rusqlite::types::ValueRef::Null => None,
                rusqlite::types::ValueRef::Integer(x) => {
                    if !(-9007199254740991..=9007199254740991).contains(&x) {
                        return Err(rusqlite::Error::IntegralValueOutOfRange(2, x));
                    }
                    Some(x as f64)
                }
                rusqlite::types::ValueRef::Real(x) => Some(x),
                rusqlite::types::ValueRef::Text(x) => {
                    std::str::from_utf8(x).ok().and_then(crate::arena::number)
                }
                _ => None,
            }
            .filter(|n: &f64| n.is_finite());
            Ok(Match {
                aid,
                mode: self.mode.name(),
                cycle_id: if matches!(self.mode, Mode::Seasonal) {
                    self.cycle.to_string()
                } else {
                    "persistent".into()
                },
                name: row.get(1)?,
                updated_at,
            })
        })?;
        iter.collect()
    }
    fn read(&self, query: &str, ids: Option<&[i64]>) -> rusqlite::Result<Vec<Match>> {
        if ids.is_some_and(|ids| ids.is_empty()) {
            return Ok(vec![]);
        }
        let mut failure = None;
        for previous in [false, true] {
            if !self.populated(previous)
                && !(!previous && self.ready_empty() && !self.populated(true))
            {
                continue;
            }
            let result = if let Some(ids) = ids {
                let placeholders = vec!["?"; ids.len()].join(",");
                self.rows(
                    previous,
                    &format!("i.aid IN ({placeholders})"),
                    "",
                    ids.iter().copied().map(Into::into).collect(),
                )
            } else {
                let exact = self.rows(
                    previous,
                    "i.nickname_lower=?",
                    "ORDER BY i.aid LIMIT ?",
                    vec![query.to_string().into(), 12.into()],
                );
                exact.and_then(|mut rows| {
                    self.rows(
                        previous,
                        "i.nickname_lower>=? AND i.nickname_lower<?",
                        "ORDER BY i.nickname_lower,i.aid LIMIT ?",
                        vec![
                            query.to_string().into(),
                            format!("{query}\u{ffff}").into(),
                            24.into(),
                        ],
                    )
                    .map(|other| {
                        rows.extend(other);
                        let mut seen = std::collections::HashSet::new();
                        rows.retain(|row| seen.insert(row.aid));
                        rows.truncate(12);
                        rows
                    })
                })
            };
            match result {
                Ok(rows) => return Ok(rows),
                Err(error) => failure = Some(error),
            }
        }
        Err(failure.unwrap_or(rusqlite::Error::QueryReturnedNoRows))
    }
}

pub fn lookup(
    primary: Option<&rusqlite::Connection>,
    seasonal: Option<&rusqlite::Connection>,
    modes: &[Mode],
    cycle: &str,
    nickname: &str,
    collator: &CollatorBorrowed<'_>,
) -> Result<Vec<Player>, u16> {
    let mut matches = Vec::new();
    for mode in modes {
        let db = if matches!(mode, Mode::Seasonal) {
            seasonal
        } else {
            primary
        }
        .ok_or(503u16)?;
        let index = Index::new(db, *mode, cycle);
        if !index.ready() {
            return Err(503);
        }
        matches.extend(
            index
                .read(&nickname.to_ascii_lowercase(), None)
                .map_err(|_| 503u16)?,
        );
    }
    let ids = group(matches, nickname, 12, collator)
        .into_iter()
        .map(|p| p.aid)
        .collect::<Vec<_>>();
    let mut profiles = Vec::new();
    for mode in modes {
        let db = if matches!(mode, Mode::Seasonal) {
            seasonal
        } else {
            primary
        }
        .ok_or(502u16)?;
        let index = Index::new(db, *mode, cycle);
        if index.ready() {
            profiles.extend(
                index
                    .read(&nickname.to_ascii_lowercase(), Some(&ids))
                    .map_err(|_| 502u16)?,
            );
        }
    }
    Ok(group(profiles, nickname, 12, collator))
}

type SearchReply = tokio::sync::oneshot::Sender<Result<Vec<Player>, u16>>;
struct SearchCommand {
    modes: Vec<Mode>,
    cycle: String,
    name: String,
    reply: SearchReply,
}
struct ReaderState {
    primary_path: String,
    seasonal_path: String,
    primary: Option<rusqlite::Connection>,
    seasonal: Option<rusqlite::Connection>,
}
impl ReaderState {
    fn open(path: &str, timeout_ms: u64) -> rusqlite::Result<rusqlite::Connection> {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(std::time::Duration::from_millis(timeout_ms))?;
        Ok(db)
    }
    #[cfg(unix)]
    fn moved(db: &rusqlite::Connection, configured: &str) -> bool {
        use std::os::unix::fs::MetadataExt;
        let mut moved = 1;
        if db
            .file_control(
                rusqlite::DEFAULT_NAME,
                rusqlite::FileControl::HasMoved(&mut moved),
            )
            .is_err()
            || moved != 0
        {
            return true;
        }
        // HAS_MOVED checks the original resolved path. Also detect a changed
        // configured symlink even if the old SQLite file still exists.
        !matches!(
            (std::fs::metadata(configured), db.path().map(std::fs::metadata)),
            (Ok(a), Some(Ok(b))) if (a.dev(), a.ino()) == (b.dev(), b.ino())
        )
    }

    fn run(&mut self, modes: Vec<Mode>, cycle: &str, name: &str) -> Result<Vec<Player>, u16> {
        let primary = modes.iter().any(|mode| !matches!(mode, Mode::Seasonal));
        let seasonal = modes.iter().any(|mode| matches!(mode, Mode::Seasonal));
        // A restored SQLite file may have the same path but a different inode.
        // Never keep a read handle to a replaced file across searches.
        #[cfg(unix)]
        {
            if primary
                && self
                    .primary
                    .as_ref()
                    .is_some_and(|db| Self::moved(db, &self.primary_path))
            {
                self.primary = None;
            }
            if seasonal
                && self
                    .seasonal
                    .as_ref()
                    .is_some_and(|db| Self::moved(db, &self.seasonal_path))
            {
                self.seasonal = None;
            }
        }
        if primary && self.primary.is_none() {
            self.primary = Some(Self::open(&self.primary_path, 5000).map_err(|_| 503u16)?);
        }
        if seasonal && self.seasonal.is_none() {
            self.seasonal = Some(Self::open(&self.seasonal_path, 30000).map_err(|_| 503u16)?);
        }
        let collator = collator().map_err(|_| 503u16)?;
        let result = lookup(
            self.primary.as_ref(),
            self.seasonal.as_ref(),
            &modes,
            cycle,
            name,
            &collator,
        );
        #[cfg(unix)]
        {
            let primary_moved = primary
                && self
                    .primary
                    .as_ref()
                    .is_some_and(|db| Self::moved(db, &self.primary_path));
            let seasonal_moved = seasonal
                && self
                    .seasonal
                    .as_ref()
                    .is_some_and(|db| Self::moved(db, &self.seasonal_path));
            if primary_moved {
                self.primary = None;
            }
            if seasonal_moved {
                self.seasonal = None;
            }
            if primary_moved || seasonal_moved {
                return Err(503);
            }
        }
        result
    }
}
#[derive(Clone)]
struct Reader {
    sender: std::sync::mpsc::SyncSender<SearchCommand>,
}
impl Reader {
    fn start() -> Self {
        let primary = std::env::var("SQLITE_PATH")
            .ok()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "/data/players.db".into());
        let seasonal = std::env::var("PROGRESSION_SQLITE_PATH")
            .ok()
            .filter(|p| !p.is_empty())
            .or_else(|| {
                std::env::var("PROGRESSION_DB_PATH")
                    .ok()
                    .filter(|p| !p.is_empty())
            })
            .unwrap_or_else(|| "/data/progression.db".into());
        Self::start_paths(primary, seasonal)
    }
    fn start_paths(primary_path: String, seasonal_path: String) -> Self {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<SearchCommand>(128);
        std::thread::Builder::new()
            .name("rust-player-search".into())
            .spawn(move || {
                let mut state = ReaderState {
                    primary_path,
                    seasonal_path,
                    primary: None,
                    seasonal: None,
                };
                while let Ok(command) = receiver.recv() {
                    if command.reply.is_closed() {
                        continue;
                    }
                    let _ =
                        command
                            .reply
                            .send(state.run(command.modes, &command.cycle, &command.name));
                }
            })
            .expect("player search reader thread must start");
        Self { sender }
    }
    async fn lookup(
        &self,
        modes: Vec<Mode>,
        cycle: String,
        name: String,
    ) -> Result<Vec<Player>, u16> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.sender
            .try_send(SearchCommand {
                modes,
                cycle,
                name,
                reply,
            })
            .map_err(|_| 503u16)?;
        result.await.unwrap_or(Err(503))
    }
}

struct SearchMatch<'a> {
    mode: Option<&'a str>,
    identity: Option<(i64, &'a str)>,
}

#[derive(Clone)]
pub struct Search {
    storage: crate::storage::Storage,
    reader: Reader,
    config: crate::config::Config,
    trusted_header: String,
    limiter: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<i64>>>>,
}
impl Search {
    pub fn new(storage: crate::storage::Storage, config: crate::config::Config) -> Self {
        let header = std::env::var("TRUSTED_IP_HEADER")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "x-real-ip".into());
        Self {
            storage,
            reader: Reader::start(),
            config,
            trusted_header: crate::config::trim(&header).to_lowercase(),
            limiter: Default::default(),
        }
    }
    fn allow(&self, headers: &axum::http::HeaderMap) -> bool {
        let values = headers.get_all(self.trusted_header.as_str());
        let joined = values
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join(", ");
        let ip = crate::config::trim(&joined);
        let ip = if ip.is_empty() { "unknown" } else { ip };
        Self::allow_ip(&mut self.limiter.lock().unwrap(), ip, crate::now_ms())
    }
    fn allow_ip(
        buckets: &mut std::collections::HashMap<String, Vec<i64>>,
        ip: &str,
        now: i64,
    ) -> bool {
        if buckets.len() > 5000 {
            buckets.retain(|_, times| {
                times.retain(|t| now - *t < 60000);
                !times.is_empty()
            });
        }
        let times = buckets.entry(ip.into()).or_default();
        times.retain(|t| now - *t < 60000);
        if times.len() >= 120 {
            return false;
        }
        times.push(now);
        true
    }
    fn finish(
        &self,
        headers: &axum::http::HeaderMap,
        start: std::time::Instant,
        status: u16,
        outcome: &str,
        matched: Option<SearchMatch<'_>>,
        body: serde_json::Value,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        let elapsed = elapsed.round() as u64;
        let stage = match outcome {
            "success" => None,
            "invalid" | "not_found" => Some("request"),
            "rate_limited" => Some("rate_limit"),
            "unavailable" => Some("dependency"),
            _ => Some("application"),
        };
        let mut event = serde_json::json!({"at":crate::now_ms(),"operation":"player_search","outcome":outcome,"status":status,"total_ms":elapsed});
        if let Some(matched) = matched {
            event["source"] = "index".into();
            if let Some(mode) = matched.mode {
                event["mode"] = mode.into();
            }
            if let Some((aid, nickname)) = matched.identity {
                event["aid"] = aid.into();
                event["nickname"] = nickname.into();
            }
        }
        if let Some(stage) = stage {
            event["failure_stage"] = stage.into();
            event["error_code"] = format!("player_search_{outcome}_{status}").into();
        }
        if let Some(host) = headers
            .get("x-forwarded-host")
            .or_else(|| headers.get("host"))
            .and_then(|x| x.to_str().ok())
            .and_then(crate::arena::normalized_host)
        {
            event["host"] = host.into();
        }
        self.storage.event(event.clone());
        if elapsed >= 1000 || crate::arena::sampled() {
            let mut log = event;
            if let Some(object) = log.as_object_mut() {
                object.remove("nickname");
                object.remove("aid");
                object.remove("host");
                if elapsed < 1000 {
                    object.remove("at");
                }
            }
            log["event"] = "request_timing_v1".into();
            log["entry"] = "api".into();
            if elapsed >= 1000 {
                log["slow"] = true.into();
                log["pid"] = std::process::id().into();
            }
            crate::log_json(&log);
        }
        let mut response = (
            axum::http::StatusCode::from_u16(status).expect("valid status"),
            axum::Json(body),
        )
            .into_response();
        response.headers_mut().insert(
            "cache-control",
            axum::http::HeaderValue::from_static("no-store"),
        );
        response
    }
}

pub async fn get(
    axum::extract::State(state): axum::extract::State<Search>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    use serde_json::json;
    let start = std::time::Instant::now();
    if !state.allow(&headers) {
        return state.finish(
            &headers,
            start,
            429,
            "rate_limited",
            None,
            json!({"error":"Rate limit exceeded"}),
        );
    }
    let mut names = Vec::new();
    let mut modes = Vec::new();
    let mut cycles = Vec::new();
    for (key, value) in url::form_urlencoded::parse(raw.as_deref().unwrap_or("").as_bytes()) {
        if key == "name" {
            names.push(value.into_owned());
        } else if key == "mode" {
            modes.push(value.into_owned());
        } else if key == "cycle" {
            cycles.push(value.into_owned());
        }
    }
    let name = names.first().map(|s| crate::config::trim(s)).unwrap_or("");
    let mode = modes.first().map(String::as_str).unwrap_or("all");
    if names.len() != 1
        || modes.len() > 1
        || (mode == "seasonal" && cycles.len() > 1)
        || name.is_empty()
        || name.len() > 15
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        || !["regular", "pve", "arena", "seasonal", "all"].contains(&mode)
    {
        return state.finish(&headers,start,400,"invalid",None,json!({"error":"Invalid nickname. Use alphanumeric characters, dashes, or underscores (1-15 chars)."}));
    }
    let cycle = cycles
        .pop()
        .filter(|_| mode == "seasonal")
        .or_else(|| state.config.cycle.clone())
        .unwrap_or_default();
    let seasonal_ready = state.config.readable(&cycle, crate::now_ms());
    let requested = match mode {
        "regular" => vec![Mode::Regular],
        "pve" => vec![Mode::Pve],
        "arena" => vec![Mode::Arena],
        "seasonal" if seasonal_ready => vec![Mode::Seasonal],
        "seasonal" => {
            return state.finish(
                &headers,
                start,
                503,
                "unavailable",
                None,
                json!({"error":"Player nickname index is not ready"}),
            );
        }
        _ => {
            let mut v = vec![Mode::Regular, Mode::Pve, Mode::Arena];
            if seasonal_ready {
                v.push(Mode::Seasonal);
            }
            v
        }
    };
    match state.reader.lookup(requested, cycle, name.into()).await {
        Ok(players) => {
            let exact = players
                .iter()
                .find(|p| {
                    p.profiles
                        .iter()
                        .any(|v| normalized(&v.name) == name.to_ascii_lowercase())
                })
                .map(|p| (p.aid, p.name.as_str()));
            let outcome = if players.is_empty() {
                "not_found"
            } else {
                "success"
            };
            let body = serde_json::to_value(&players).expect("finite serializable search result");
            state.finish(
                &headers,
                start,
                200,
                outcome,
                Some(SearchMatch {
                    mode: (mode != "all").then_some(mode),
                    identity: exact,
                }),
                body,
            )
        }
        Err(502) => state.finish(
            &headers,
            start,
            502,
            "error",
            None,
            json!({"error":"Failed to search players"}),
        ),
        Err(_) => state.finish(
            &headers,
            start,
            503,
            "unavailable",
            None,
            json!({"error":"Player nickname index is not ready"}),
        ),
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;
    use rusqlite::Connection;
    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE player_index_previous(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE player_index_meta(key TEXT,value TEXT); CREATE TABLE pve_player_index(mode TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT); CREATE TABLE pve_player_index_previous(mode TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT); CREATE TABLE pve_player_index_meta(key TEXT,value TEXT); CREATE TABLE players(aid INTEGER,profile_updated_at INTEGER); CREATE TABLE mode_players(mode TEXT,aid INTEGER,profile_updated_at INTEGER);").unwrap();
        db
    }
    #[test]
    fn readiness_fallback_tombstones_and_cross_mode_enrichment() {
        let db = fixture();
        assert!(!Index::new(&db, Mode::Regular, "").ready());
        db.execute_batch("INSERT INTO player_index_previous VALUES(1,'ABC','abc'),(2,'abc-','abc-'),(3,'abcX','abcx'); INSERT INTO pve_player_index VALUES('pve',1,'Different','different'); INSERT INTO players VALUES(1,12); INSERT INTO mode_players VALUES('pve',1,99); INSERT INTO excluded_players VALUES(2);").unwrap();
        let results = lookup(
            Some(&db),
            None,
            &[Mode::Regular, Mode::Pve],
            "",
            "abc",
            &collator().unwrap(),
        )
        .unwrap();
        assert_eq!(
            results.iter().map(|p| p.aid).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(results[0].profiles.len(), 2);
        assert_eq!(results[0].profiles[0].updated_at, Some(12.0));
        assert_eq!(results[0].profiles[1].updated_at, Some(99.0));
        assert_eq!(results[0].profiles[1].name, "Different");
        db.execute_batch("DELETE FROM player_index_previous; INSERT INTO player_index_meta VALUES('synced_at','1');").unwrap();
        assert!(Index::new(&db, Mode::Regular, "").ready());
        assert!(
            Index::new(&db, Mode::Regular, "")
                .read("abc", None)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn a_bad_populated_index_is_unavailable_and_unsafe_integers_fail_closed() {
        let db = fixture();
        db.execute_batch("INSERT INTO player_index VALUES(9007199254740993,'abc','abc');")
            .unwrap();
        assert_eq!(
            lookup(
                Some(&db),
                None,
                &[Mode::Regular],
                "",
                "abc",
                &collator().unwrap()
            )
            .unwrap_err(),
            503
        );
        db.execute_batch("DROP TABLE player_index; DROP TABLE player_index_previous;")
            .unwrap();
        assert_eq!(
            lookup(
                Some(&db),
                None,
                &[Mode::Regular],
                "",
                "abc",
                &collator().unwrap()
            )
            .unwrap_err(),
            503
        );
    }
    #[test]
    fn limiter_denials_do_not_extend_the_window_or_block_another_ip() {
        let mut buckets = std::collections::HashMap::new();
        for _ in 0..120 {
            assert!(Search::allow_ip(&mut buckets, "first", 1000));
        }
        assert!(!Search::allow_ip(&mut buckets, "first", 60999));
        assert!(Search::allow_ip(&mut buckets, "second", 60999));
        assert!(Search::allow_ip(&mut buckets, "first", 61000));
        assert_eq!(buckets["first"].len(), 1);
    }
    #[test]
    fn read_only_connections_use_the_ts_busy_timeouts() {
        let path = std::env::temp_dir().join(format!(
            "search-timeouts-{}-{}.db",
            std::process::id(),
            crate::now_ms()
        ));
        let db = Connection::open(&path).unwrap();
        drop(db);
        let primary = ReaderState::open(path.to_str().unwrap(), 5000).unwrap();
        let seasonal = ReaderState::open(path.to_str().unwrap(), 30000).unwrap();
        assert_eq!(
            primary
                .pragma_query_value(None, "busy_timeout", |r| r.get::<_, i64>(0))
                .unwrap(),
            5000
        );
        assert_eq!(
            seasonal
                .pragma_query_value(None, "busy_timeout", |r| r.get::<_, i64>(0))
                .unwrap(),
            30000
        );
        assert!(
            primary
                .execute("CREATE TABLE must_not_exist(x)", [])
                .is_err()
        );
        drop(primary);
        drop(seasonal);
        std::fs::remove_file(path).unwrap();
    }
    #[tokio::test]
    async fn sqlite_locks_wait_for_release_and_never_block_other_storage_commands() {
        use std::time::Duration;
        let path = std::env::temp_dir().join(format!(
            "search-lock-{}-{}.db",
            std::process::id(),
            crate::now_ms()
        ));
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE excluded_players(aid INTEGER); CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE player_index_previous(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE player_index_meta(key TEXT,value TEXT); INSERT INTO player_index VALUES(1,'abc','abc');").unwrap();
        let reader =
            Reader::start_paths(path.to_string_lossy().into(), path.to_string_lossy().into());
        let storage = crate::storage::Storage::start();
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let short_reader = reader.clone();
        let waiting = tokio::spawn(async move {
            short_reader
                .lookup(vec![Mode::Regular], String::new(), "abc".into())
                .await
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!waiting.is_finished());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), storage.read("unrelated".into()))
                .await
                .is_ok()
        );
        db.execute_batch("COMMIT").unwrap();
        let rows = tokio::time::timeout(Duration::from_secs(3), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(rows[0].aid, 1);
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = std::time::Instant::now();
        let failed = tokio::time::timeout(
            Duration::from_secs(30),
            reader.lookup(vec![Mode::Regular], String::new(), "abc".into()),
        )
        .await
        .expect("locked read must remain bounded");
        assert_eq!(failed.unwrap_err(), 503);
        assert!(started.elapsed() >= Duration::from_secs(5));
        db.execute_batch("ROLLBACK").unwrap();
        drop(reader);
        drop(db);
        for _ in 0..100 {
            if std::fs::remove_file(&path).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!path.exists(), "reader must release its SQLite handle");
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn search_reader_observes_replaced_primary_and_seasonal_files() {
        let root = std::env::temp_dir().join(format!(
            "search-swap-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir(&root).unwrap();
        let primary = root.join("players.db");
        let seasonal = root.join("seasonal.db");
        for (path, name, aid) in [
            (&primary, "before", 1),
            (&root.join("players.new"), "after", 2),
        ] {
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE player_index(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE player_index_previous(aid INTEGER PRIMARY KEY,nickname TEXT,nickname_lower TEXT); CREATE TABLE player_index_meta(key TEXT,value TEXT);").unwrap();
            db.execute(
                "INSERT INTO player_index VALUES(?1,?2,?2)",
                rusqlite::params![aid, name],
            )
            .unwrap();
        }
        for (path, name, aid) in [
            (&seasonal, "seasonbefore", 3),
            (&root.join("seasonal.new"), "seasonafter", 4),
        ] {
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE excluded_players(aid INTEGER PRIMARY KEY); CREATE TABLE seasonal_player_index(cycle_id TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT); CREATE TABLE seasonal_player_index_previous(cycle_id TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT); CREATE TABLE seasonal_player_index_meta(cycle_id TEXT,key TEXT,value TEXT);").unwrap();
            db.execute(
                "INSERT INTO seasonal_player_index VALUES('s1',?1,?2,?2)",
                rusqlite::params![aid, name],
            )
            .unwrap();
        }
        let reader = Reader::start_paths(
            primary.to_string_lossy().into(),
            seasonal.to_string_lossy().into(),
        );
        let search = |mode: Mode, name: &str| reader.lookup(vec![mode], "s1".into(), name.into());
        assert_eq!(search(Mode::Regular, "before").await.unwrap()[0].aid, 1);
        assert_eq!(
            search(Mode::Seasonal, "seasonbefore").await.unwrap()[0].aid,
            3
        );
        std::fs::rename(root.join("players.new"), &primary).unwrap();
        std::fs::rename(root.join("seasonal.new"), &seasonal).unwrap();
        assert_eq!(search(Mode::Regular, "after").await.unwrap()[0].aid, 2);
        assert_eq!(
            search(Mode::Seasonal, "seasonafter").await.unwrap()[0].aid,
            4
        );
        assert!(search(Mode::Regular, "before").await.unwrap().is_empty());
        assert!(
            search(Mode::Seasonal, "seasonbefore")
                .await
                .unwrap()
                .is_empty()
        );
        drop(reader);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn search_reader_detects_switched_configured_symlink() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "search-symlink-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        std::fs::create_dir(&root).unwrap();
        let a = root.join("a.db");
        let b = root.join("b.db");
        let link = root.join("players.db");
        for (path, value) in [(&a, 1), (&b, 2)] {
            let db = Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE marker(value INTEGER)")
                .unwrap();
            db.execute("INSERT INTO marker VALUES(?1)", [value])
                .unwrap();
        }
        symlink(&a, &link).unwrap();
        let configured = link.to_str().unwrap();
        let old = ReaderState::open(configured, 250).unwrap();
        assert!(!ReaderState::moved(&old, configured));
        std::fs::remove_file(&link).unwrap();
        symlink(&b, &link).unwrap();
        assert!(ReaderState::moved(&old, configured));
        let current = ReaderState::open(configured, 250).unwrap();
        assert!(!ReaderState::moved(&current, configured));
        assert_eq!(
            current
                .query_row("SELECT value FROM marker", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        drop((old, current));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn seasonal_cycle_isolation_and_excluded_players() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE excluded_players(aid INTEGER); CREATE TABLE seasonal_player_index(cycle_id TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT); CREATE TABLE seasonal_player_index_previous(cycle_id TEXT,aid INTEGER,nickname TEXT,nickname_lower TEXT); CREATE TABLE seasonal_player_index_meta(cycle_id TEXT,key TEXT,value TEXT); INSERT INTO seasonal_player_index VALUES('other',1,'abc','abc'),('wanted',2,'abc','abc'),('wanted',3,'abc','abc'); INSERT INTO excluded_players VALUES(3);").unwrap();
        let results = lookup(
            None,
            Some(&db),
            &[Mode::Seasonal],
            "wanted",
            "abc",
            &collator().unwrap(),
        )
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].aid, 2);
        assert_eq!(results[0].profiles[0].cycle_id, "wanted");
    }
}
