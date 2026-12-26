#![forbid(unsafe_code)]
// The public surface is wired in by other modules; not every item is used in every build.
#![allow(dead_code)]

//! Internet radio: M3U catalog, SSRF-safe stream probing, ICY metadata and Radio Browser search.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::config::RadioConfig;

const USER_AGENT: &str = concat!("station-companion-mcp/", env!("CARGO_PKG_VERSION"));
const MAX_REDIRECTS: usize = 3;
const PROBE_PER_URL: Duration = Duration::from_millis(1200);
const PROBE_TOTAL: Duration = Duration::from_millis(3000);
const ICY_TIMEOUT: Duration = Duration::from_millis(1800);
const ICY_MAX_META: usize = 4080;
const MIRROR_TIMEOUT: Duration = Duration::from_millis(1800);
const SEARCH_BUDGET: Duration = Duration::from_millis(3800);
const RELOAD_PERIOD: Duration = Duration::from_secs(20);
const MAX_RELAY_TICKETS: usize = 128;
const RELAY_TICKET_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ACTIVE_RELAY_STREAMS: usize = 16;
const MAX_STREAMS_PER_TICKET: usize = 4;
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_READ_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_OPEN_DEADLINE: Duration = Duration::from_secs(12);
const PLAYLIST_CONTENT_TYPES: [&str; 6] = [
    "audio/x-scpls",
    "audio/mpegurl",
    "audio/x-mpegurl",
    "application/vnd.apple.mpegurl",
    "application/pls+xml",
    "video/x-ms-asf",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadioStation {
    pub id: String,
    pub name: String,
    pub keys: Vec<String>,
    pub group: String,
    pub group_keys: Vec<String>,
    pub child_safe: bool,
    pub allow_lan: bool,
    pub rb_uuid: Option<String>,
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RadioCatalog {
    pub stations: Vec<RadioStation>,
    pub warnings: Vec<String>,
    pub file_count: usize,
    station_index: HashMap<String, usize>,
    id_index: HashMap<String, usize>,
    group_index: HashMap<String, Vec<usize>>,
    group_display: HashMap<String, String>,
}

pub struct RadioCatalogHandle(RwLock<Arc<RadioCatalog>>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadioCandidate {
    pub uuid: String,
    pub name: String,
    pub url: String,
    pub codec: String,
    pub country: String,
    pub clickcount: u64,
    pub bitrate: u32,
}

impl RadioCatalogHandle {
    pub fn new_empty() -> Self {
        Self(RwLock::new(Arc::new(RadioCatalog::default())))
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        Self(RwLock::new(Arc::new(load_catalog_dir(dir))))
    }

    pub fn snapshot(&self) -> Arc<RadioCatalog> {
        Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn replace(&self, next: Arc<RadioCatalog>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = next;
    }
}

// ---------------------------------------------------------------------------
// Normalization
// ---------------------------------------------------------------------------

pub fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn slugify(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn fold_lower(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c == '\u{0451}' { '\u{0435}' } else { c })
        .collect()
}

pub fn normalize_key(s: &str) -> String {
    let cleaned: String = fold_lower(s)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let next = words.get(i + 1).copied();
        match (words[i], next) {
            ("эф", Some("эм")) => {
                out.push("fm");
                i += 2;
            }
            ("сто", Some("один")) => {
                out.extend(["101", "ru"]);
                i += 2;
            }
            ("101", Some("ру")) => {
                out.extend(["101", "ru"]);
                i += 2;
            }
            ("фм", _) => {
                out.push("fm");
                i += 1;
            }
            (word, _) => {
                out.push(word);
                i += 1;
            }
        }
    }
    out.join(" ")
}

// Longer phrases must precede their shorter suffixes.
const SEARCH_REPLACEMENTS: &[(&str, &str)] = &[
    ("драм энд бейс", "drum and bass"),
    ("радио парадайз", "radio paradise"),
    ("дип хаус", "deep house"),
    ("лоу фай", "lofi"),
    ("босса нова", "bossa nova"),
    ("сома фм", "somafm"),
    ("сто один", "101.ru"),
    ("чиллаут", "chillout"),
    ("хаус", "house"),
    ("лофай", "lofi"),
    ("джаз", "jazz"),
    ("рок", "rock"),
    ("классика", "classical"),
    ("эмбиент", "ambient"),
    ("синтвейв", "synthwave"),
    ("блюз", "blues"),
    ("новости", "news"),
    ("разговорное", "talk"),
    ("электроника", "electronic"),
    ("техно", "techno"),
    ("транс", "trance"),
    ("регги", "reggae"),
    ("поп", "pop"),
    ("кантри", "country"),
    ("бибиси", "bbc"),
    ("нпр", "npr"),
];

pub fn expand_search_query(q: &str) -> String {
    let folded = fold_lower(q);
    let words: Vec<&str> = folded
        .split(|c: char| c.is_whitespace() || c == '-')
        .filter(|w| !w.is_empty())
        .collect();
    let mut out: Vec<&str> = Vec::with_capacity(words.len());
    let mut changed = false;
    let mut i = 0;
    while i < words.len() {
        let hit = SEARCH_REPLACEMENTS.iter().find_map(|(from, to)| {
            let pattern: Vec<&str> = from.split(' ').collect();
            words[i..]
                .starts_with(&pattern)
                .then_some((pattern.len(), *to))
        });
        if let Some((used, to)) = hit {
            out.push(to);
            i += used;
            changed = true;
        } else {
            out.push(words[i]);
            i += 1;
        }
    }
    if changed {
        out.join(" ")
    } else {
        q.to_string()
    }
}

const GROUP_SYNONYMS: &[&[&str]] = &[
    &["talk", "разговорное", "новостное", "ток", "эфир"],
    &["news", "новости"],
    &["fm", "music", "музыка", "эфирное"],
    &["kids", "children", "детское", "сказки"],
    &["jazz", "джаз"],
    &["rock", "рок"],
    &["classical", "классика"],
    &["chill", "chillout", "чиллаут"],
    &["ambient", "эмбиент"],
    &["electronic", "электроника"],
];

// ---------------------------------------------------------------------------
// M3U parser and catalog
// ---------------------------------------------------------------------------

fn push_unique(list: &mut Vec<String>, value: String) {
    if !value.is_empty() && !list.contains(&value) {
        list.push(value);
    }
}

fn split_list(value: Option<&String>) -> impl Iterator<Item = &str> {
    value
        .map(String::as_str)
        .unwrap_or("")
        .split([';', '|'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn split_extinf(rest: &str) -> (&str, &str) {
    let mut quoted = false;
    for (pos, c) in rest.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => return (&rest[..pos], rest[pos + 1..].trim()),
            _ => {}
        }
    }
    (rest, "")
}

fn parse_attrs(head: &str) -> HashMap<String, String> {
    let mut attrs = HashMap::new();
    let mut rest = head;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq]
            .split_whitespace()
            .last()
            .unwrap_or("")
            .to_ascii_lowercase();
        let after = &rest[eq + 1..];
        let (value, tail) = if let Some(quoted) = after.strip_prefix('"') {
            match quoted.find('"') {
                Some(end) => (&quoted[..end], &quoted[end + 1..]),
                None => (quoted, ""),
            }
        } else {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            (&after[..end], &after[end..])
        };
        attrs.insert(key, value.trim().to_string());
        rest = tail;
    }
    attrs
}

fn is_http_url(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !raw.chars().any(char::is_control)
        && reqwest::Url::parse(raw).is_ok()
}

fn attr_flag(attrs: &HashMap<String, String>, key: &str) -> Option<bool> {
    match attrs.get(key)?.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn build_station(
    attrs: &HashMap<String, String>,
    title: &str,
    url: &str,
    ordinal: usize,
) -> RadioStation {
    let tvg_id = attrs.get("tvg-id").map(String::as_str).unwrap_or("");
    let fallback = format!("station-{ordinal}");
    let id = if tvg_id.is_empty() {
        let slug = slugify(title);
        if slug.is_empty() {
            fallback.clone()
        } else {
            slug
        }
    } else {
        tvg_id.to_string()
    };
    let name = if !title.is_empty() {
        title.to_string()
    } else if !tvg_id.is_empty() {
        tvg_id.to_string()
    } else {
        fallback
    };

    let mut keys = Vec::new();
    push_unique(&mut keys, normalize_key(&name));
    push_unique(&mut keys, normalize_key(&id));
    for alias in split_list(attrs.get("aliases")).chain(split_list(attrs.get("tvg-name"))) {
        push_unique(&mut keys, normalize_key(alias));
    }

    let group = attrs.get("group-title").cloned().unwrap_or_default();
    let mut group_keys = Vec::new();
    push_unique(&mut group_keys, normalize_key(&group));
    for alias in split_list(attrs.get("group-aliases")) {
        push_unique(&mut group_keys, normalize_key(alias));
    }

    let child_safe = attr_flag(attrs, "child-safe").unwrap_or(false);
    let rb_uuid = attrs.get("rb-uuid").filter(|v| !v.is_empty()).cloned();
    // Hand-authored entries may reach the LAN; imported ones must opt in.
    let allow_lan = attr_flag(attrs, "allow-lan").unwrap_or(rb_uuid.is_none());

    RadioStation {
        id,
        name,
        keys,
        group,
        group_keys,
        child_safe,
        allow_lan,
        rb_uuid,
        urls: vec![url.to_string()],
    }
}

fn merge_station(into: &mut RadioStation, from: RadioStation) {
    for url in from.urls {
        push_unique(&mut into.urls, url);
    }
    for key in from.keys {
        push_unique(&mut into.keys, key);
    }
    for key in from.group_keys {
        push_unique(&mut into.group_keys, key);
    }
    // Fail closed: a merge never promotes either flag.
    into.child_safe &= from.child_safe;
    into.allow_lan &= from.allow_lan;
    if into.rb_uuid.is_none() {
        into.rb_uuid = from.rb_uuid;
    }
    if into.group.is_empty() {
        into.group = from.group;
    }
}

pub fn parse_m3u(content: &str, source_name: &str) -> Result<Vec<RadioStation>, String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let is_hls = content.lines().any(|line| {
        let line = line.trim();
        line.starts_with("#EXT-X-TARGETDURATION") || line.starts_with("#EXT-X-STREAM-INF")
    });
    if is_hls {
        return Err(format!("{source_name}: HLS playlist is not a station list"));
    }

    let mut stations: Vec<RadioStation> = Vec::new();
    let mut pending: Option<(HashMap<String, String>, String)> = None;
    let mut rejected = 0usize;
    for line in content.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let (head, title) = split_extinf(rest);
            pending = Some((parse_attrs(head), title.to_string()));
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((attrs, title)) = pending.take() else {
            continue;
        };
        if !is_http_url(line) {
            rejected += 1;
            continue;
        }
        let station = build_station(&attrs, &title, line, stations.len() + 1);
        match stations.iter_mut().find(|s| s.id == station.id) {
            Some(existing) => merge_station(existing, station),
            None => stations.push(station),
        }
    }
    if stations.is_empty() && rejected > 0 {
        return Err(format!("{source_name}: no http(s) station URLs"));
    }
    Ok(stations)
}

impl RadioCatalog {
    fn insert(&mut self, station: RadioStation, file: &str) {
        if self.id_index.contains_key(&station.id) {
            self.warnings.push(format!(
                "{file}: duplicate station id '{}', first file wins",
                station.id
            ));
            return;
        }
        let index = self.stations.len();
        self.id_index.insert(station.id.clone(), index);
        for key in &station.keys {
            if self.station_index.contains_key(key) {
                self.warnings.push(format!(
                    "{file}: duplicate station alias '{key}', first file wins"
                ));
            } else {
                self.station_index.insert(key.clone(), index);
            }
        }
        self.stations.push(station);
    }

    fn build_groups(&mut self) {
        for (index, station) in self.stations.iter().enumerate() {
            let mut keys: BTreeSet<String> = station.group_keys.iter().cloned().collect();
            for key in &station.group_keys {
                for row in GROUP_SYNONYMS {
                    if row.contains(&key.as_str()) {
                        keys.extend(row.iter().map(|s| (*s).to_string()));
                    }
                }
            }
            for key in keys {
                self.group_index.entry(key).or_default().push(index);
            }
        }
        for station in &self.stations {
            let key = normalize_key(&station.group);
            if !key.is_empty() {
                self.group_display
                    .entry(key)
                    .or_insert_with(|| station.group.clone());
            }
        }
        for (key, members) in &self.group_index {
            let display = members
                .first()
                .and_then(|i| self.stations.get(*i))
                .map(|s| s.group.clone())
                .filter(|g| !g.is_empty())
                .unwrap_or_else(|| key.clone());
            self.group_display.entry(key.clone()).or_insert(display);
        }
    }

    fn allowed(station: &RadioStation, child_only: bool) -> bool {
        !child_only || station.child_safe
    }

    fn all_allowed(&self, child_only: bool) -> Vec<&RadioStation> {
        self.stations
            .iter()
            .filter(|s| Self::allowed(s, child_only))
            .collect()
    }

    pub fn find_station(&self, key: &str, child_only: bool) -> Option<&RadioStation> {
        let index = self.station_index.get(&normalize_key(key))?;
        self.stations
            .get(*index)
            .filter(|s| Self::allowed(s, child_only))
    }

    pub fn find_group(&self, key: &str, child_only: bool) -> Option<(String, Vec<&RadioStation>)> {
        let key = normalize_key(key);
        let members: Vec<&RadioStation> = self
            .group_index
            .get(&key)?
            .iter()
            .filter_map(|i| self.stations.get(*i))
            .filter(|s| Self::allowed(s, child_only))
            .collect();
        if members.is_empty() {
            return None;
        }
        let display = self.group_display.get(&key).cloned().unwrap_or(key);
        Some((display, members))
    }

    pub fn by_id(&self, id: &str, child_only: bool) -> Option<&RadioStation> {
        let index = self.id_index.get(id)?;
        self.stations
            .get(*index)
            .filter(|s| Self::allowed(s, child_only))
    }

    pub fn list_stations(
        &self,
        group_filter: Option<&str>,
        child_only: bool,
    ) -> Vec<&RadioStation> {
        match group_filter.map(str::trim).filter(|g| !g.is_empty()) {
            Some(group) => self
                .find_group(group, child_only)
                .map(|(_, members)| members)
                .unwrap_or_default(),
            None => self.all_allowed(child_only),
        }
    }

    pub fn next_in_scope(
        &self,
        current_id: &str,
        group_name: &str,
        step: i32,
        child_only: bool,
    ) -> Option<&RadioStation> {
        let scope = if group_name.trim().is_empty() {
            self.all_allowed(child_only)
        } else {
            self.find_group(group_name, child_only)
                .map(|(_, members)| members)
                .unwrap_or_else(|| self.all_allowed(child_only))
        };
        if scope.is_empty() {
            return None;
        }
        let index = match scope.iter().position(|s| s.id == current_id) {
            Some(pos) => (pos as i64 + i64::from(step)).rem_euclid(scope.len() as i64) as usize,
            None if step < 0 => scope.len() - 1,
            None => 0,
        };
        scope.get(index).copied()
    }

    pub fn first_allowed(&self, child_only: bool) -> Option<&RadioStation> {
        self.stations.iter().find(|s| Self::allowed(s, child_only))
    }

    pub fn groups(&self, child_only: bool) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for station in self.all_allowed(child_only) {
            let key = normalize_key(&station.group);
            if !key.is_empty() && seen.insert(key) {
                out.push(station.group.clone());
            }
        }
        out
    }
}

struct LoadOutcome {
    catalog: RadioCatalog,
    io_error: bool,
    parse_errors: usize,
}

fn is_playlist_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".m3u") || lower.ends_with(".m3u8")
}

fn playlist_files(dir: &Path) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if is_playlist_name(&name) && path.is_file() {
            files.push((name, path));
        }
    }
    files.sort();
    Ok(files)
}

fn load_outcome(dir: &Path) -> LoadOutcome {
    let mut catalog = RadioCatalog::default();
    let mut io_error = false;
    let mut parse_errors = 0;
    let files = match playlist_files(dir) {
        Ok(files) => files,
        Err(e) => {
            catalog
                .warnings
                .push(format!("read {}: {e}", dir.display()));
            io_error = true;
            Vec::new()
        }
    };
    catalog.file_count = files.len();
    for (name, path) in files {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                catalog.warnings.push(format!("{name}: read failed: {e}"));
                io_error = true;
                continue;
            }
        };
        let parsed = String::from_utf8(bytes)
            .map_err(|_| format!("{name}: not valid UTF-8"))
            .and_then(|text| parse_m3u(&text, &name));
        match parsed {
            Ok(stations) => {
                for station in stations {
                    catalog.insert(station, &name);
                }
            }
            Err(e) => {
                catalog.warnings.push(e);
                parse_errors += 1;
            }
        }
    }
    catalog.build_groups();
    LoadOutcome {
        catalog,
        io_error,
        parse_errors,
    }
}

pub fn load_catalog_dir(dir: &Path) -> RadioCatalog {
    load_outcome(dir).catalog
}

fn dir_snapshot(dir: &Path) -> std::io::Result<Vec<(String, u64, u64)>> {
    let mut out = Vec::new();
    for (name, path) in playlist_files(dir)? {
        let meta = std::fs::metadata(&path)?;
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        out.push((name, modified, meta.len()));
    }
    Ok(out)
}

pub fn spawn_reload_loop(dir: PathBuf, handle: Arc<RadioCatalogHandle>) {
    tokio::spawn(async move {
        let mut last: Option<Vec<(String, u64, u64)>> = None;
        let mut ticker = tokio::time::interval(RELOAD_PERIOD);
        loop {
            ticker.tick().await;
            let dir_copy = dir.clone();
            let previous = last.clone();
            let task = tokio::task::spawn_blocking(move || {
                let snapshot = dir_snapshot(&dir_copy)?;
                if previous.as_ref() == Some(&snapshot) {
                    return Ok::<_, std::io::Error>(None);
                }
                Ok(Some((snapshot, load_outcome(&dir_copy))))
            });
            match task.await {
                Ok(Ok(Some((snapshot, outcome)))) if !outcome.io_error => {
                    for warning in &outcome.catalog.warnings {
                        tracing::warn!("radio catalog: {warning}");
                    }
                    handle.replace(Arc::new(outcome.catalog));
                    last = Some(snapshot);
                }
                Ok(Ok(Some(_))) => tracing::warn!("radio catalog reload failed, keeping old"),
                Ok(Ok(None)) => {}
                Ok(Err(e)) => tracing::warn!("radio catalog scan failed: {e}"),
                Err(e) => tracing::warn!("radio catalog task failed: {e}"),
            }
        }
    });
}

// ---------------------------------------------------------------------------
// SSRF protection
// ---------------------------------------------------------------------------

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_documentation()
        || a == 0
        || a >= 240
        || (a == 192 && b == 0 && c == 0)
        || (a == 100 && (b & 0xc0) == 64)
        || (a == 198 && (b & 0xfe) == 18))
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(mapped));
            }
            let s = v6.segments();
            let nat64 = s[0] == 0x0064 && s[1] == 0xff9b && (s[2] == 1 || s[2..6] == [0, 0, 0, 0]);
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                // 6to4 and Teredo embed arbitrary IPv4 addresses.
                || s[0] == 0x2002
                || (s[0] == 0x2001 && s[1] == 0x0000)
                || s[..6] == [0, 0, 0, 0, 0, 0]
                || nat64)
        }
    }
}

pub fn is_safe_operator_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_link_local() || v4.is_multicast() || v4.is_broadcast() || v4.octets()[0] == 0)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_safe_operator_ip(IpAddr::V4(mapped));
            }
            let s = v6.segments();
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                let [a, b] = s[6].to_be_bytes();
                let [c, d] = s[7].to_be_bytes();
                return is_safe_operator_ip(IpAddr::V4(Ipv4Addr::new(a, b, c, d)));
            }
            !(v6.is_unspecified() || v6.is_multicast() || (s[0] & 0xffc0) == 0xfe80)
        }
    }
}

pub async fn validate_and_resolve_url(
    raw: &str,
    trusted_local: bool,
) -> Result<(reqwest::Url, Vec<SocketAddr>), String> {
    if raw.chars().any(char::is_control) {
        return Err("URL contains control characters".to_string());
    }
    let url = reqwest::Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https URLs are allowed".to_string());
    }
    if !trusted_local && (!url.username().is_empty() || url.password().is_some()) {
        return Err("URL credentials are not allowed".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "URL has no port".to_string())?;
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::task::spawn_blocking(move || {
            (host.as_str(), port)
                .to_socket_addrs()
                .map(Iterator::collect::<Vec<_>>)
        })
        .await
        .map_err(|e| format!("DNS task failed: {e}"))?
        .map_err(|e| format!("DNS lookup failed: {e}"))?,
    };
    if addrs.is_empty() {
        return Err("host resolved to no addresses".to_string());
    }
    let check: fn(IpAddr) -> bool = if trusted_local {
        is_safe_operator_ip
    } else {
        is_public_ip
    };
    if let Some(bad) = addrs.iter().find(|a| !check(a.ip())) {
        return Err(format!("blocked address: {}", bad.ip()));
    }
    Ok((url, addrs))
}

/// Scheme, host without the root dot, and effective port.
fn url_origin(url: &reqwest::Url) -> Option<(String, String, u16)> {
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    Some((url.scheme().to_string(), host, url.port_or_known_default()?))
}

/// True only when scheme, host and effective port all match.
pub fn same_origin(a: &str, b: &str) -> bool {
    let origin = |raw: &str| reqwest::Url::parse(raw).ok().and_then(|u| url_origin(&u));
    origin(a).is_some_and(|left| origin(b) == Some(left))
}

async fn get_following_safe_redirects(
    raw: &str,
    trusted_local: bool,
    timeout: Duration,
    extra_header: Option<(&str, &str)>,
) -> Result<(String, reqwest::Response), String> {
    let initial = reqwest::Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    let initial_origin = url_origin(&initial);

    let mut current = raw.to_string();
    let mut trusted = trusted_local;
    for hop in 0..=MAX_REDIRECTS {
        let (url, addrs) = validate_and_resolve_url(&current, trusted).await?;
        let host = url
            .host_str()
            .ok_or_else(|| "URL has no host".to_string())?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .resolve_to_addrs(host, &addrs)
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        let mut request = client
            .get(url.clone())
            .header(reqwest::header::USER_AGENT, USER_AGENT);
        if let Some((name, value)) = extra_header {
            request = request.header(name, value);
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("request failed: {}", e.without_url()))?;
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok((url.to_string(), response));
        }
        if hop == MAX_REDIRECTS {
            break;
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| "redirect without Location".to_string())?;
        let next = url
            .join(location)
            .map_err(|e| format!("bad redirect: {e}"))?;
        if url_origin(&next) != initial_origin {
            trusted = false;
        }
        current = next.to_string();
    }
    Err("too many redirects".to_string())
}

// ---------------------------------------------------------------------------
// Stream preflight
// ---------------------------------------------------------------------------

/// Returns the final validated post-redirect URL of a live stream.
async fn probe_url(url: &str, trusted_local: bool, limit: Duration) -> Option<String> {
    let request = get_following_safe_redirects(url, trusted_local, limit, None);
    let Ok(Ok((final_url, response))) = tokio::time::timeout(limit, request).await else {
        return None;
    };
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let live = matches!(response.status().as_u16(), 200 | 206)
        && !content_type.starts_with("text/html")
        && !content_type.starts_with("application/json")
        && !PLAYLIST_CONTENT_TYPES
            .iter()
            .any(|t| content_type.starts_with(t));
    live.then_some(final_url)
}

pub async fn pick_live_url(urls: &[String], trusted_local: bool) -> Option<String> {
    let deadline = Instant::now() + PROBE_TOTAL;
    for url in urls {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Some(live) = probe_url(url, trusted_local, remaining.min(PROBE_PER_URL)).await {
            return Some(live);
        }
    }
    None
}

/// Probes untrusted candidates in order under one shared time budget.
pub async fn pick_live_candidate(
    candidates: &[RadioCandidate],
) -> Option<(RadioCandidate, String)> {
    let deadline = Instant::now() + PROBE_TOTAL;
    for candidate in candidates {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let limit = remaining.min(PROBE_PER_URL);
        if let Some(live) = probe_url(&candidate.url, false, limit).await {
            return Some((candidate.clone(), live));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// ICY metadata
// ---------------------------------------------------------------------------

// Windows-1251 code points for bytes 0x80..=0xBF.
const CP1251_HIGH: [char; 64] = [
    '\u{0402}', '\u{0403}', '\u{201A}', '\u{0453}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{20AC}', '\u{2030}', '\u{0409}', '\u{2039}', '\u{040A}', '\u{040C}', '\u{040B}', '\u{040F}',
    '\u{0452}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{FFFD}', '\u{2122}', '\u{0459}', '\u{203A}', '\u{045A}', '\u{045C}', '\u{045B}', '\u{045F}',
    '\u{00A0}', '\u{040E}', '\u{045E}', '\u{0408}', '\u{00A4}', '\u{0490}', '\u{00A6}', '\u{00A7}',
    '\u{0401}', '\u{00A9}', '\u{0404}', '\u{00AB}', '\u{00AC}', '\u{00AD}', '\u{00AE}', '\u{0407}',
    '\u{00B0}', '\u{00B1}', '\u{0406}', '\u{0456}', '\u{0491}', '\u{00B5}', '\u{00B6}', '\u{00B7}',
    '\u{0451}', '\u{2116}', '\u{0454}', '\u{00BB}', '\u{0458}', '\u{0405}', '\u{0455}', '\u{0457}',
];

const fn build_cp1251_table() -> [char; 128] {
    let mut table = ['\u{FFFD}'; 128];
    let mut i = 0;
    while i < 64 {
        table[i] = CP1251_HIGH[i];
        i += 1;
    }
    // 0xC0..=0xFF maps contiguously onto U+0410..=U+044F.
    while i < 128 {
        if let Some(c) = char::from_u32(0x0410 + (i as u32 - 64)) {
            table[i] = c;
        }
        i += 1;
    }
    table
}

const CP1251_TABLE: [char; 128] = build_cp1251_table();

pub fn decode_cp1251(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if b < 0x80 {
                char::from(b)
            } else {
                CP1251_TABLE[usize::from(b - 0x80)]
            }
        })
        .collect()
}

pub fn parse_icy_stream_title(meta: &[u8]) -> Option<String> {
    const MARKER: &[u8] = b"StreamTitle='";
    let start = meta.windows(MARKER.len()).position(|w| w == MARKER)? + MARKER.len();
    let rest = &meta[start..];
    let end = rest
        .windows(2)
        .position(|w| w == b"';")
        .or_else(|| rest.iter().rposition(|&b| b == b'\''))?;
    let raw = &rest[..end];
    let text = match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        Err(_) => decode_cp1251(raw),
    };
    let title = crate::news::sanitize_untrusted_inline(&text, 200);
    (!title.is_empty()).then_some(title)
}

async fn read_icy_title(url: &str, trusted_local: bool) -> Option<String> {
    let (_, mut response) =
        get_following_safe_redirects(url, trusted_local, ICY_TIMEOUT, Some(("Icy-MetaData", "1")))
            .await
            .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let metaint: usize = response
        .headers()
        .get("icy-metaint")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if !(1..=65536).contains(&metaint) {
        return None;
    }
    let cap = metaint + 1 + ICY_MAX_META;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if let Some(&len_byte) = buf.get(metaint) {
            let meta_len = (usize::from(len_byte) * 16).min(ICY_MAX_META);
            if let Some(meta) = buf.get(metaint + 1..metaint + 1 + meta_len) {
                return parse_icy_stream_title(meta);
            }
        }
        let chunk = response.chunk().await.ok()??;
        let take = chunk.len().min(cap.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
    }
}

pub async fn fetch_icy_title(url: &str, trusted_local: bool) -> Option<String> {
    tokio::time::timeout(ICY_TIMEOUT, read_icy_title(url, trusted_local))
        .await
        .ok()
        .flatten()
}

// ICY-free stream relay

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioRelayTicket {
    pub upstream_url: String,
    pub trusted_local: bool,
}

struct RelayEntry {
    upstream_url: String,
    trusted_local: bool,
    last_used: Instant,
    active_count: usize,
    content_type: Option<String>,
}

impl RelayEntry {
    /// An entry with live listeners never expires.
    fn expired(&self, now: Instant) -> bool {
        self.active_count == 0 && now.saturating_duration_since(self.last_used) >= RELAY_TICKET_TTL
    }
}

/// State shared between the registry and its stream guards.
#[derive(Default)]
struct RadioRelayInner {
    entries: Mutex<HashMap<String, RelayEntry>>,
    /// Changed only while `entries` is locked.
    active_streams: AtomicUsize,
}

impl RadioRelayInner {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, RelayEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Bounded registry of relay tickets plus the concurrent stream counter.
#[derive(Default)]
pub struct RadioRelay {
    inner: Arc<RadioRelayInner>,
}

/// Holds one relay stream slot until dropped.
pub struct RelayStreamGuard {
    inner: Arc<RadioRelayInner>,
    ticket: String,
}

impl Drop for RelayStreamGuard {
    fn drop(&mut self) {
        let mut entries = self.inner.entries();
        if let Some(entry) = entries.get_mut(&self.ticket) {
            entry.active_count = entry.active_count.saturating_sub(1);
            // The TTL restarts when a listener leaves, so it can reconnect.
            entry.last_used = Instant::now();
        }
        self.inner.active_streams.fetch_sub(1, Ordering::AcqRel);
    }
}

fn mint_ticket() -> String {
    use std::io::Read as _;

    let mut bytes = [0u8; 16];
    let random = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if random.is_err() {
        bytes = fallback_ticket_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Best effort only, for hosts without `/dev/urandom`.
fn fallback_ticket_bytes() -> [u8; 16] {
    use std::hash::{BuildHasher as _, RandomState};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut out = [0u8; 16];
    for (i, half) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        half.copy_from_slice(&RandomState::new().hash_one((seq, nanos, i)).to_le_bytes());
    }
    out
}

/// Lowercases a ticket and drops the optional audio suffix.
fn normalize_ticket(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let ticket = [".mp3", ".aac", ".ogg"]
        .into_iter()
        .find_map(|ext| lower.strip_suffix(ext))
        .unwrap_or(&lower);
    (ticket.len() == 32 && ticket.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| ticket.to_string())
}

fn live_entry<'a>(
    entries: &'a mut HashMap<String, RelayEntry>,
    ticket: &str,
    now: Instant,
) -> Option<&'a mut RelayEntry> {
    if entries.get(ticket)?.expired(now) {
        entries.remove(ticket);
        return None;
    }
    entries.get_mut(ticket)
}

impl RadioRelay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_url(&self, upstream_url: &str, trusted_local: bool) -> String {
        let now = Instant::now();
        let mut entries = self.inner.entries();
        entries.retain(|_, e| !e.expired(now));
        let same = entries
            .iter_mut()
            .find(|(_, e)| e.upstream_url == upstream_url && e.trusted_local == trusted_local);
        if let Some((ticket, entry)) = same {
            entry.last_used = now;
            return ticket.clone();
        }
        if entries.len() >= MAX_RELAY_TICKETS {
            // A ticket with listeners is never evicted.
            let oldest = entries
                .iter()
                .filter(|(_, e)| e.active_count == 0)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(ticket, _)| ticket.clone());
            if let Some(ticket) = oldest {
                entries.remove(&ticket);
            }
        }
        let mut ticket = mint_ticket();
        while entries.contains_key(&ticket) {
            ticket = mint_ticket();
        }
        let entry = RelayEntry {
            upstream_url: upstream_url.to_string(),
            trusted_local,
            last_used: now,
            active_count: 0,
            content_type: None,
        };
        entries.insert(ticket.clone(), entry);
        ticket
    }

    /// Speaker-facing URL: a relay link when `base_url` is set, else the upstream itself.
    pub fn register_stream(
        &self,
        base_url: Option<&str>,
        upstream_url: &str,
        trusted_local: bool,
    ) -> String {
        let Some(base) = base_url else {
            return upstream_url.to_string();
        };
        let base = base.trim_end_matches('/');
        let ticket = self.register_url(upstream_url, trusted_local);
        format!("{base}/v1/radio/stream/{ticket}.mp3")
    }

    pub fn lookup(&self, raw_ticket: &str) -> Option<RadioRelayTicket> {
        let ticket = normalize_ticket(raw_ticket)?;
        let now = Instant::now();
        let mut entries = self.inner.entries();
        let entry = live_entry(&mut entries, &ticket, now)?;
        entry.last_used = now;
        Some(RadioRelayTicket {
            upstream_url: entry.upstream_url.clone(),
            trusted_local: entry.trusted_local,
        })
    }

    /// Takes a slot under both the global and the per-ticket caps.
    pub fn try_acquire_stream(&self, raw_ticket: &str) -> Option<RelayStreamGuard> {
        let ticket = normalize_ticket(raw_ticket)?;
        let now = Instant::now();
        let mut entries = self.inner.entries();
        if self.inner.active_streams.load(Ordering::Acquire) >= MAX_ACTIVE_RELAY_STREAMS {
            return None;
        }
        let entry = live_entry(&mut entries, &ticket, now)?;
        if entry.active_count >= MAX_STREAMS_PER_TICKET {
            return None;
        }
        entry.active_count += 1;
        entry.last_used = now;
        self.inner.active_streams.fetch_add(1, Ordering::AcqRel);
        Some(RelayStreamGuard {
            inner: Arc::clone(&self.inner),
            ticket,
        })
    }

    /// Remembers the upstream content type for later `HEAD` requests.
    pub fn set_content_type(&self, raw_ticket: &str, content_type: &str) {
        let Some(ticket) = normalize_ticket(raw_ticket) else {
            return;
        };
        if let Some(entry) = self.inner.entries().get_mut(&ticket) {
            entry.content_type = Some(content_type.to_string());
        }
    }

    pub fn content_type(&self, raw_ticket: &str) -> String {
        let stored = normalize_ticket(raw_ticket).and_then(|ticket| {
            self.inner
                .entries()
                .get(&ticket)
                .and_then(|e| e.content_type.clone())
        });
        stored.unwrap_or_else(|| "audio/mpeg".to_string())
    }

    pub fn active_streams(&self) -> usize {
        self.inner.active_streams.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy)]
enum IcyState {
    Audio { remaining: usize },
    MetaLen,
    MetaBody { remaining: usize },
}

/// Cuts ICY metadata blocks out of a stream delivered in arbitrary chunks.
pub struct IcyStripper {
    metaint: usize,
    state: IcyState,
}

impl IcyStripper {
    pub fn new(metaint: usize) -> Self {
        Self {
            metaint,
            state: IcyState::Audio { remaining: metaint },
        }
    }

    pub fn push(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        let mut rest = input;
        while let Some((&first, tail)) = rest.split_first() {
            match self.state {
                IcyState::Audio { remaining } => {
                    let (audio, after) = rest.split_at(remaining.min(rest.len()));
                    out.extend_from_slice(audio);
                    rest = after;
                    self.state = match remaining - audio.len() {
                        0 => IcyState::MetaLen,
                        left => IcyState::Audio { remaining: left },
                    };
                }
                IcyState::MetaLen => {
                    rest = tail;
                    self.state = match usize::from(first) * 16 {
                        0 => IcyState::Audio {
                            remaining: self.metaint,
                        },
                        len => IcyState::MetaBody { remaining: len },
                    };
                }
                IcyState::MetaBody { remaining } => {
                    let skipped = remaining.min(rest.len());
                    rest = &rest[skipped..];
                    self.state = match remaining - skipped {
                        0 => IcyState::Audio {
                            remaining: self.metaint,
                        },
                        left => IcyState::MetaBody { remaining: left },
                    };
                }
            }
        }
        out
    }
}

#[derive(Debug)]
pub struct RelayUpstream {
    pub content_type: String,
    pub icy_metaint: Option<usize>,
    pub response: reqwest::Response,
}

fn relay_content_type(raw: &str) -> Result<String, String> {
    let mime = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let rejected = || Err("upstream returned non-audio content-type".to_string());
    if PLAYLIST_CONTENT_TYPES.iter().any(|t| mime.starts_with(t)) {
        return rejected();
    }
    match mime.as_str() {
        "" | "application/octet-stream" => return Ok("audio/mpeg".to_string()),
        "application/ogg" => return Ok("audio/ogg".to_string()),
        _ => {}
    }
    let audio = mime.strip_prefix("audio/").is_some_and(|sub| {
        !sub.is_empty()
            && sub
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
    });
    if audio {
        Ok(mime)
    } else {
        rejected()
    }
}

/// Opens a continuous upstream stream with the same SSRF rules as probing.
pub async fn open_relay_upstream(raw: &str, trusted_local: bool) -> Result<RelayUpstream, String> {
    // One budget for DNS, connect and headers across all redirect hops.
    let open = open_relay_upstream_inner(raw, trusted_local);
    tokio::time::timeout(RELAY_OPEN_DEADLINE, open)
        .await
        .map_err(|_| "upstream open timed out".to_string())?
}

async fn open_relay_upstream_inner(
    raw: &str,
    trusted_local: bool,
) -> Result<RelayUpstream, String> {
    let initial = reqwest::Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    let initial_origin = url_origin(&initial);
    let mut current = raw.to_string();
    let mut trusted = trusted_local;
    for hop in 0..=MAX_REDIRECTS {
        let (url, addrs) = validate_and_resolve_url(&current, trusted).await?;
        let host = url
            .host_str()
            .ok_or_else(|| "URL has no host".to_string())?;
        // No total request timeout: live radio never ends on its own.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(RELAY_CONNECT_TIMEOUT)
            .read_timeout(RELAY_READ_TIMEOUT)
            .resolve_to_addrs(host, &addrs)
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        let request = client
            .get(url.clone())
            .header(reqwest::header::USER_AGENT, USER_AGENT);
        // Bounds the wait for response headers only, not the body.
        let response = tokio::time::timeout(RELAY_READ_TIMEOUT, request.send())
            .await
            .map_err(|_| "upstream response timed out".to_string())?
            .map_err(|e| format!("request failed: {}", e.without_url()))?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECTS {
                break;
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect without Location".to_string())?;
            let next = url
                .join(location)
                .map_err(|e| format!("bad redirect: {e}"))?;
            if url_origin(&next) != initial_origin {
                trusted = false;
            }
            current = next.to_string();
            continue;
        }
        if !matches!(status.as_u16(), 200 | 206) {
            return Err(format!("upstream HTTP {status}"));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let content_type = relay_content_type(content_type)?;
        let icy_metaint = response
            .headers()
            .get("icy-metaint")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|n| (1..=65536).contains(n));
        return Ok(RelayUpstream {
            content_type,
            icy_metaint,
            response,
        });
    }
    Err("too many redirects".to_string())
}

// ---------------------------------------------------------------------------
// Radio Browser search
// ---------------------------------------------------------------------------

async fn query_mirrors(
    client: &reqwest::Client,
    mirrors: &[String],
    query: &str,
    deadline: Instant,
) -> Result<Vec<serde_json::Value>, String> {
    let mut last_error = "no mirrors configured or time budget exhausted".to_string();
    for mirror in mirrors {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let limit = remaining.min(MIRROR_TIMEOUT);
        let url = format!(
            "{}/json/stations/search?name={}&order=clickcount&reverse=true&limit=20",
            mirror.trim_end_matches('/'),
            pct_encode(query)
        );
        let request = async {
            client
                .get(&url)
                .header(reqwest::header::USER_AGENT, USER_AGENT)
                .timeout(limit)
                .send()
                .await?
                .error_for_status()?
                .json::<Vec<serde_json::Value>>()
                .await
        };
        match tokio::time::timeout(limit, request).await {
            Ok(Ok(items)) => return Ok(items),
            Ok(Err(e)) => last_error = e.without_url().to_string(),
            Err(_) => last_error = "mirror timed out".to_string(),
        }
    }
    Err(format!("radio search failed: {last_error}"))
}

fn json_str<'a>(item: &'a serde_json::Value, key: &str) -> &'a str {
    item.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
}

fn json_u64(item: &serde_json::Value, key: &str) -> u64 {
    item.get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
}

fn candidate_url_ok(raw: &str) -> bool {
    if raw.chars().any(char::is_control) {
        return false;
    }
    reqwest::Url::parse(raw).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
    })
}

pub fn is_playlist_url(raw: &str) -> bool {
    reqwest::Url::parse(raw).is_ok_and(|url| {
        let path = url.path().to_ascii_lowercase();
        [".pls", ".asx", ".m3u", ".m3u8", ".xspf"]
            .iter()
            .any(|ext| path.ends_with(ext))
    })
}

/// Rejects literal IP hosts that are not public; names are checked at resolve time.
fn literal_host_is_public(raw: &str) -> bool {
    reqwest::Url::parse(raw).is_ok_and(|url| {
        let host = url
            .host_str()
            .unwrap_or("")
            .trim_start_matches('[')
            .trim_end_matches(']');
        host.parse::<IpAddr>().ok().is_none_or(is_public_ip)
    })
}

fn rank_candidates(
    items: &[serde_json::Value],
    query: &str,
    country: Option<&str>,
    limit: usize,
) -> Vec<RadioCandidate> {
    let wanted = normalize_key(query);
    let country = country
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(fold_lower);
    let mut found: Vec<(RadioCandidate, bool)> = items
        .iter()
        .filter_map(|item| {
            let resolved = json_str(item, "url_resolved");
            let url = if resolved.is_empty() {
                json_str(item, "url")
            } else {
                resolved
            };
            if !candidate_url_ok(url) || is_playlist_url(url) || !literal_host_is_public(url) {
                return None;
            }
            let country_hit = country.as_ref().is_some_and(|c| {
                fold_lower(json_str(item, "countrycode")) == *c
                    || fold_lower(json_str(item, "country")) == *c
            });
            let candidate = RadioCandidate {
                uuid: json_str(item, "stationuuid").to_string(),
                name: crate::news::sanitize_untrusted_inline(json_str(item, "name"), 200),
                url: url.to_string(),
                codec: json_str(item, "codec").to_string(),
                country: json_str(item, "country").to_string(),
                clickcount: json_u64(item, "clickcount"),
                bitrate: u32::try_from(json_u64(item, "bitrate")).unwrap_or(0),
            };
            Some((candidate, country_hit))
        })
        .collect();
    found.sort_by_cached_key(|(c, country_hit)| {
        let exact = normalize_key(&c.name) == wanted;
        let codec = matches!(
            c.codec.to_ascii_uppercase().as_str(),
            "MP3" | "AAC" | "AAC+"
        );
        Reverse((exact, *country_hit, codec, c.clickcount))
    });
    found.into_iter().take(limit).map(|(c, _)| c).collect()
}

pub async fn search_radio_browser(
    client: &reqwest::Client,
    cfg: &RadioConfig,
    query: &str,
    limit: usize,
) -> Result<Vec<RadioCandidate>, String> {
    if !cfg.search {
        return Err("radio search is disabled in config".to_string());
    }
    let query = query.trim();
    if query.is_empty() {
        return Err("empty search query".to_string());
    }
    let deadline = Instant::now() + SEARCH_BUDGET;
    let country = cfg.country.as_deref();
    let items = query_mirrors(client, &cfg.mirrors, query, deadline).await?;
    let found = rank_candidates(&items, query, country, limit);
    let expanded = expand_search_query(query);
    if !items.is_empty() || expanded == query {
        return Ok(found);
    }
    match query_mirrors(client, &cfg.mirrors, &expanded, deadline).await {
        Ok(items) => Ok(rank_candidates(&items, &expanded, country, limit)),
        Err(e) => {
            tracing::debug!("expanded radio search failed: {e}");
            Ok(found)
        }
    }
}

// ---------------------------------------------------------------------------
// CLI helpers
// ---------------------------------------------------------------------------

fn configured_dir(cfg: &RadioConfig) -> Result<PathBuf, String> {
    cfg.dir
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "radio.dir is not configured".to_string())
}

pub async fn run_radio_check(cfg: &RadioConfig) -> Result<(), String> {
    let dir = configured_dir(cfg)?;
    if !dir.is_dir() {
        return Err(format!("radio dir not found: {}", dir.display()));
    }
    let outcome = load_outcome(&dir);
    let catalog = &outcome.catalog;
    println!("files: {}", catalog.file_count);
    println!("stations: {}", catalog.stations.len());
    println!("groups: {}", catalog.groups(false).join(", "));
    for warning in &catalog.warnings {
        println!("warning: {warning}");
    }

    let mut reachable = 0usize;
    let mut unreachable = 0usize;
    let mut live_stations = 0usize;
    for station in &catalog.stations {
        let mut alive = false;
        for url in &station.urls {
            // Every URL is probed separately, with the trust the station has at playback.
            if probe_url(url, station.allow_lan, PROBE_PER_URL)
                .await
                .is_some()
            {
                reachable += 1;
                alive = true;
            } else {
                unreachable += 1;
                println!("unreachable: {} {url}", station.id);
            }
        }
        if alive {
            live_stations += 1;
        }
    }
    println!("reachable URLs: {reachable}, unreachable URLs: {unreachable}");

    if outcome.parse_errors > 0 || outcome.io_error {
        return Err("some playlist files could not be loaded".to_string());
    }
    if !catalog.stations.is_empty() && live_stations == 0 {
        return Err("no station is reachable".to_string());
    }
    Ok(())
}

fn clean_attr(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect::<String>()
        .trim()
        .to_string()
}

fn unique_station_id(base: &str, used: &HashSet<String>) -> String {
    let mut id = base.to_string();
    let mut n = 2u64;
    while used.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

pub async fn run_radio_import(
    client: &reqwest::Client,
    cfg: &RadioConfig,
    query: &str,
    group: Option<&str>,
    file_name: Option<&str>,
    aliases: Option<&str>,
    child_safe: bool,
) -> Result<(), String> {
    let dir = configured_dir(cfg)?;
    let file_name = file_name.unwrap_or("imported.m3u");
    if file_name.contains(['/', '\\']) || file_name.contains("..") || !is_playlist_name(file_name) {
        return Err(format!("invalid playlist file name: {file_name}"));
    }

    let candidates = search_radio_browser(client, cfg, query, 20).await?;
    // The catalog keeps the original URL: redirect targets may carry expiring tokens.
    let (chosen, _) = pick_live_candidate(&candidates)
        .await
        .ok_or_else(|| "no reachable station found".to_string())?;

    let mut name = clean_attr(&chosen.name);
    if name.is_empty() {
        name = clean_attr(query);
    }
    let mut id = slugify(&name);
    if id.is_empty() {
        id = slugify(&chosen.uuid);
    }
    if id.is_empty() {
        id = "station".to_string();
    }

    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(file_name);
    let mut content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "#EXTM3U\n".to_string(),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut used: HashSet<String> = load_catalog_dir(&dir)
        .stations
        .into_iter()
        .map(|s| s.id)
        .collect();
    if let Ok(stations) = parse_m3u(&content, file_name) {
        used.extend(stations.into_iter().map(|s| s.id));
    }
    let id = unique_station_id(&id, &used);

    let group = clean_attr(group.unwrap_or("music"));
    let mut entry = format!(
        "#EXTINF:-1 tvg-id=\"{id}\" rb-uuid=\"{}\" allow-lan=\"false\" group-title=\"{group}\"",
        clean_attr(&chosen.uuid)
    );
    if let Some(aliases) = aliases.map(clean_attr).filter(|a| !a.is_empty()) {
        entry.push_str(&format!(" aliases=\"{aliases}\""));
    }
    if child_safe {
        entry.push_str(" child-safe=\"true\"");
    }
    entry.push_str(&format!(",{name}\n{}\n", chosen.url));

    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&entry);
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, content).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Ok(meta) = std::fs::metadata(&path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename to {}: {e}", path.display())
    })?;
    println!("added '{name}' to {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // nosemgrep: rust.lang.security.temp-dir.temp-dir -- test-only temporary directory
        let dir = std::env::temp_dir().join(format!(
            "station-radio-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ip(raw: &str) -> IpAddr {
        raw.parse().unwrap()
    }

    #[test]
    fn icy_stripper_handles_arbitrary_chunk_boundaries() {
        let audio: Vec<u8> = (0..40).collect();
        let mut wire = Vec::new();
        for (block, len) in audio.chunks(8).zip([0u8, 1, 2, 0, 1]) {
            wire.extend_from_slice(block);
            wire.push(len);
            wire.extend(std::iter::repeat_n(b'M', usize::from(len) * 16));
        }
        wire.extend_from_slice(b"end");
        let mut want = audio.clone();
        want.extend_from_slice(b"end");
        for size in [1, 2, 3, 5, 7, 8, 9, 13, 64] {
            let mut stripper = IcyStripper::new(8);
            let got: Vec<u8> = wire.chunks(size).flat_map(|c| stripper.push(c)).collect();
            assert_eq!(got, want, "chunk size {size}");
        }
    }

    #[test]
    fn relay_ticket_dedup_lru_and_suffix_lookup() {
        let relay = RadioRelay::new();
        let url = "http://192.0.2.1/live";
        let ticket = relay.register_url(url, false);
        assert_eq!(ticket.len(), 32);
        assert_eq!(relay.register_url(url, false), ticket);
        assert_ne!(relay.register_url(url, true), ticket);
        assert_eq!(relay.register_stream(None, url, false), url);
        let upper = ticket.to_ascii_uppercase();
        for raw in [
            ticket.clone(),
            format!("{ticket}.mp3"),
            format!("{ticket}.aac"),
            format!("{upper}.OGG"),
        ] {
            let found = relay.lookup(&raw).expect("known ticket");
            assert_eq!(found.upstream_url, url);
            assert!(!found.trusted_local);
        }
        for bad in [
            String::new(),
            "abc".to_string(),
            "g".repeat(32),
            format!("{ticket}0"),
            format!("{ticket}.wav"),
        ] {
            assert!(relay.lookup(&bad).is_none(), "{bad}");
        }

        let relay = RadioRelay::new();
        let add = |i: usize| relay.register_url(&format!("http://192.0.2.1/{i}"), false);
        let tickets: Vec<String> = (0..MAX_RELAY_TICKETS).map(add).collect();
        // A lookup refreshes the oldest entry, so the second one is evicted.
        assert!(relay.lookup(&tickets[0]).is_some());
        add(MAX_RELAY_TICKETS);
        assert!(relay.lookup(&tickets[1]).is_none());
        assert!(relay.lookup(&tickets[0]).is_some());
    }

    #[test]
    fn relay_guard_enforces_caps_and_releases() {
        let relay = RadioRelay::new();
        let tickets: Vec<String> = (0..5)
            .map(|i| relay.register_url(&format!("http://192.0.2.1/{i}"), false))
            .collect();
        let mut first: Vec<RelayStreamGuard> = (0..MAX_STREAMS_PER_TICKET)
            .filter_map(|_| relay.try_acquire_stream(&tickets[0]))
            .collect();
        assert_eq!(first.len(), MAX_STREAMS_PER_TICKET);
        assert!(relay.try_acquire_stream(&tickets[0]).is_none());
        first.pop();
        let again = relay.try_acquire_stream(&format!("{}.mp3", tickets[0]));
        assert!(again.is_some());
        // The global cap applies across tickets.
        let mut others = Vec::new();
        for ticket in &tickets[1..4] {
            others.extend(
                (0..MAX_STREAMS_PER_TICKET).filter_map(|_| relay.try_acquire_stream(ticket)),
            );
        }
        assert_eq!(relay.active_streams(), MAX_ACTIVE_RELAY_STREAMS);
        assert!(relay.try_acquire_stream(&tickets[4]).is_none());
        drop((again, first, others));
        assert_eq!(relay.active_streams(), 0);
        assert!(relay.try_acquire_stream(&"0".repeat(32)).is_none());
    }

    #[test]
    fn relay_never_evicts_or_expires_active_tickets() {
        let relay = RadioRelay::new();
        let add = |i: usize| relay.register_url(&format!("http://192.0.2.1/{i}"), false);
        let tickets: Vec<String> = (0..MAX_RELAY_TICKETS).map(add).collect();
        let guard = relay.try_acquire_stream(&tickets[0]).expect("slot");
        // Refresh all others so that the active ticket is the oldest one.
        for ticket in &tickets[1..] {
            assert!(relay.lookup(ticket).is_some());
        }
        add(MAX_RELAY_TICKETS);
        assert!(relay.lookup(&tickets[1]).is_none());
        let later = Instant::now() + RELAY_TICKET_TTL;
        assert!(!relay.inner.entries()[&tickets[0]].expired(later));
        assert!(relay.inner.entries()[&tickets[2]].expired(later));
        assert!(relay.lookup(&tickets[0]).is_some());
        drop(guard);
    }

    #[test]
    fn relay_content_type_is_strict() {
        for (raw, want) in [
            ("audio/aacp", "audio/aacp"),
            ("Audio/MPEG; charset=utf-8", "audio/mpeg"),
            ("application/ogg", "audio/ogg"),
            ("application/octet-stream", "audio/mpeg"),
            ("", "audio/mpeg"),
        ] {
            assert_eq!(relay_content_type(raw).as_deref(), Ok(want), "{raw}");
        }
        for raw in [
            "text/plain",
            "text/html",
            "application/json",
            "image/png",
            "video/mp4",
            "audio/x-scpls",
            "audio/",
        ] {
            assert!(relay_content_type(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn same_origin_checks_scheme_host_and_port() {
        assert!(same_origin(
            "http://example.com/a",
            "http://EXAMPLE.com.:80/b"
        ));
        assert!(!same_origin(
            "http://example.com/a",
            "https://example.com/a"
        ));
        assert!(!same_origin(
            "http://example.com:8000/a",
            "http://example.com:8001/a"
        ));
        assert!(!same_origin("not a url", "not a url"));
    }

    #[test]
    fn parses_bom_crlf_and_quoted_comma() {
        let text = "\u{feff}#EXTM3U\r\n#EXTINF:-1 tvg-id=\"a\" group-title=\"News, World\" child-safe=\"YES\",Alpha, One\r\nhttps://example.com/a\r\n";
        let stations = parse_m3u(text, "a.m3u").unwrap();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].group, "News, World");
        assert_eq!(stations[0].name, "Alpha, One");
        assert_eq!(stations[0].urls, vec!["https://example.com/a".to_string()]);
        assert!(stations[0].child_safe);
    }

    #[test]
    fn repeated_id_merges_fallback_urls() {
        let text = "#EXTINF:-1 tvg-id=\"a\",A\nhttps://example.com/1\n#EXTINF:-1 tvg-id=\"a\" aliases=\"second\" rb-uuid=\"u\",A\nhttps://example.com/2\n#EXTINF:-1 tvg-id=\"a\",A\nhttps://example.com/1\n";
        let stations = parse_m3u(text, "a.m3u").unwrap();
        assert_eq!(stations.len(), 1);
        assert_eq!(stations[0].urls.len(), 2);
        assert!(stations[0].keys.contains(&"second".to_string()));
        assert_eq!(stations[0].rb_uuid.as_deref(), Some("u"));
    }

    #[test]
    fn rejects_hls() {
        let err = parse_m3u("#EXTM3U\n#EXT-X-TARGETDURATION:6\n", "live.m3u8").unwrap_err();
        assert!(err.contains("live.m3u8"));
    }

    #[test]
    fn duplicate_alias_warns_and_first_file_wins() {
        let dir = temp_dir("dup");
        std::fs::write(
            dir.join("a.m3u"),
            "#EXTINF:-1 tvg-id=\"one\" aliases=\"same\",One\nhttps://example.com/1\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.m3u"),
            "#EXTINF:-1 tvg-id=\"two\" aliases=\"same\",Two\nhttps://example.com/2\n",
        )
        .unwrap();
        let catalog = load_catalog_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(catalog.file_count, 2);
        assert!(catalog.warnings.iter().any(|w| w.contains("same")));
        assert_eq!(catalog.find_station("same", false).unwrap().id, "one");
    }

    #[test]
    fn normalizes_and_slugifies() {
        assert_eq!(normalize_key("Бизнес-FM"), "бизнес fm");
        assert_eq!(normalize_key("бизнес эф эм"), "бизнес fm");
        assert_eq!(slugify("Station 1"), "station-1");
        assert_eq!(expand_search_query("дип хаус"), "deep house");
        assert_eq!(pct_encode("a b&"), "a%20b%26");
    }

    #[test]
    fn bilingual_group_lookup_and_cycling() {
        let dir = temp_dir("group");
        std::fs::write(
            dir.join("a.m3u"),
            "#EXTINF:-1 tvg-id=\"a\" group-title=\"Talk\",A\nhttps://example.com/a\n#EXTINF:-1 tvg-id=\"b\" group-title=\"Talk\",B\nhttps://example.com/b\n#EXTINF:-1 tvg-id=\"c\" group-title=\"Jazz\",C\nhttps://example.com/c\n",
        )
        .unwrap();
        let catalog = load_catalog_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let (display, members) = catalog.find_group("разговорное", false).unwrap();
        assert_eq!(display, "Talk");
        assert_eq!(members.len(), 2);
        let next = |id: &str, group: &str, step| {
            catalog
                .next_in_scope(id, group, step, false)
                .unwrap()
                .id
                .clone()
        };
        assert_eq!(next("b", "Talk", 1), "a");
        assert_eq!(next("a", "Talk", -1), "b");
        assert_eq!(next("b", "", 1), "c");
        assert_eq!(next("c", "gone", 1), "a");
        assert!(catalog.first_allowed(true).is_none());
    }

    #[test]
    fn decodes_cp1251_and_icy_title() {
        assert_eq!(decode_cp1251(&[0xC0, 0xE0]), "Аа");
        assert_eq!(
            parse_icy_stream_title(b"StreamTitle='Artist - Song';StreamUrl='';\0\0"),
            Some("Artist - Song".to_string())
        );
        assert_eq!(
            parse_icy_stream_title(b"StreamTitle='\xC0\xE0';"),
            Some("Аа".to_string())
        );
        assert_eq!(parse_icy_stream_title(b"StreamTitle='';"), None);
    }

    #[test]
    fn public_ip_edge_cases() {
        for raw in [
            "198.18.0.1",
            "100.64.0.1",
            "64:ff9b::1",
            "::ffff:127.0.0.1",
            "169.254.169.254",
        ] {
            assert!(!is_public_ip(ip(raw)), "{raw}");
        }
        assert!(is_public_ip(ip("1.1.1.1")));
        assert!(is_public_ip(ip("2606:4700:4700::1111")));
    }

    #[test]
    fn operator_ip_rules() {
        assert!(is_safe_operator_ip(ip("192.168.1.10")));
        assert!(is_safe_operator_ip(ip("1.1.1.1")));
        assert!(!is_safe_operator_ip(ip("169.254.169.254")));
    }

    #[tokio::test]
    async fn single_dead_url_returns_none() {
        let urls = vec!["http://127.0.0.1:9/stream".to_string()];
        assert_eq!(pick_live_url(&urls, true).await, None);
        assert_eq!(pick_live_url(&urls, false).await, None);
        assert_eq!(pick_live_url(&[], true).await, None);
    }

    #[test]
    fn merge_station_fails_closed() {
        let safe = "#EXTINF:-1 tvg-id=\"a\" child-safe=\"true\",A\nhttps://example.com/1\n";
        let imported = "#EXTINF:-1 tvg-id=\"a\" rb-uuid=\"u\",A\nhttps://example.com/2\n";
        for text in [format!("{safe}{imported}"), format!("{imported}{safe}")] {
            let stations = parse_m3u(&text, "a.m3u").unwrap();
            assert_eq!(stations.len(), 1);
            assert!(!stations[0].child_safe);
            assert!(!stations[0].allow_lan);
        }
    }

    #[test]
    fn allow_lan_defaults_and_override() {
        let text = "#EXTINF:-1 tvg-id=\"a\",A\nhttps://example.com/a\n#EXTINF:-1 tvg-id=\"b\" rb-uuid=\"u\",B\nhttps://example.com/b\n#EXTINF:-1 tvg-id=\"c\" rb-uuid=\"v\" allow-lan=\"true\",C\nhttps://example.com/c\n";
        let stations = parse_m3u(text, "a.m3u").unwrap();
        let flags: Vec<bool> = stations.iter().map(|s| s.allow_lan).collect();
        assert_eq!(flags, [true, false, true]);
    }

    #[test]
    fn special_purpose_ranges_are_blocked() {
        for raw in ["192.0.0.1", "2002::1", "2001:0::1"] {
            assert!(!is_public_ip(ip(raw)), "{raw}");
        }
    }

    #[test]
    fn rank_drops_wrappers_and_private_literals() {
        let items: Vec<serde_json::Value> = [
            "https://example.com/a.pls",
            "https://example.com/a.xspf",
            "http://127.0.0.1/live",
            "http://[::1]/live",
            "https://example.com/live",
        ]
        .iter()
        .map(|url| serde_json::json!({"name": "n", "url": url}))
        .collect();
        let found = rank_candidates(&items, "n", None, 10);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url, "https://example.com/live");
        assert!(rank_candidates(&items[..2], "n", None, 10).is_empty());
    }

    #[test]
    fn icy_title_is_stripped_and_capped() {
        let meta = format!("StreamTitle='=== {}';", "x".repeat(300));
        let title = parse_icy_stream_title(meta.as_bytes()).unwrap();
        assert!(!title.contains("==="));
        assert_eq!(title.chars().count(), 200);
    }
}
