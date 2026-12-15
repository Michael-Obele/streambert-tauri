//! HiAnime resolver backend (M4-1): port of upstream streambert
//! src/ipc/hianime.js resolver half (search -> episodes -> servers ->
//! embed de-obfuscation). The upstream local player proxy server is NOT
//! ported here; only the resolver stages and the debug trace.
//!
//! Progress events are emitted to the main window as "hianime-progress"
//! with payload {stage:"search"|"episodes"|"stream"} (upstream strings
//! verbatim, preload.js:68-74, hianime.js:884-900/948/963).

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

pub(crate) const BASE_URL: &str = "https://hianime.at";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
const OBFUSCATION_KEY: &[u8] = b"otaku-embed-v1";
const SERVER_NAME: &str = "ZokoAnime";
pub(crate) const MAX_TEXT_BYTES: usize = 5 * 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const ANILIST_TIMEOUT: Duration = Duration::from_secs(8);
const EPISODE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const SHOW_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
const TRACE_CAP: usize = 200;
const CACHE_CAP: usize = 200;

/// Input for resolve_hianime. Primary field names are the upstream
/// renderer's (MoviePage.jsx:408-414, TVPage.jsx:808-813: title,
/// seasonNumber, episodeNumber, isMovie, translationType). Aliases
/// query/episode/season/dub/anilistId are accepted so the Tauri frontend
/// (Task 14) may use the M4-1 brief spelling without a translation layer;
/// upstream semantics win when both are present.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResolveArgs {
    #[serde(alias = "query")]
    pub title: Option<String>,
    #[serde(alias = "season")]
    pub season_number: Option<Value>,
    #[serde(alias = "episode")]
    pub episode_number: Option<Value>,
    pub is_movie: Option<bool>,
    pub translation_type: Option<String>,
    pub dub: Option<bool>,
    pub anilist_id: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubtitleOut {
    pub url: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
}

/// Output mirroring upstream resolve-hianime success shape
/// (hianime.js:965-976: ok/url/resolution/sourceName/isDirectMp4/referer/
/// subtitle/malId/searchTitle/matchedTitle) plus the M4-1 aliases
/// streamUrl (=url) and subtitles (all embed subtitles mapped; upstream
/// surfaces only the default one as the scalar subtitle field).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ResolveResult {
    pub ok: bool,
    pub url: Option<String>,
    #[serde(rename = "streamUrl")]
    pub stream_url: Option<String>,
    pub subtitles: Vec<SubtitleOut>,
    pub subtitle: Option<String>,
    pub referer: Option<String>,
    pub resolution: Option<String>,
    #[serde(rename = "sourceName")]
    pub source_name: Option<String>,
    #[serde(rename = "isDirectMp4")]
    pub is_direct_mp4: Option<bool>,
    #[serde(rename = "malId")]
    pub mal_id: Option<i64>,
    #[serde(rename = "searchTitle")]
    pub search_title: Option<String>,
    #[serde(rename = "matchedTitle")]
    pub matched_title: Option<String>,
    pub error: Option<String>,
}

impl ResolveResult {
    fn error_result(msg: &str) -> Self {
        ResolveResult {
            ok: false,
            error: Some(truncate_error(msg)),
            ..Default::default()
        }
    }
}

fn truncate_error(s: &str) -> String {
    s.chars().take(200).collect()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DebugArgs {
    pub ep_id: Option<Value>,
    pub show_id: Option<Value>,
    pub title: Option<String>,
    pub mode: Option<String>,
    pub season: Option<Value>,
}

#[derive(Debug, Clone)]
struct ShowResult {
    id: String,
    title: String,
    jname: Option<String>,
}

#[derive(Debug, Clone)]
struct Episode {
    ep_id: String,
    number: String,
}

struct StateInner {
    trace: VecDeque<String>,
    show_cache: HashMap<String, (Instant, ShowResult)>,
    show_order: VecDeque<String>,
    ep_cache: HashMap<String, (Instant, Vec<Episode>)>,
    ep_order: VecDeque<String>,
}

pub struct HianimeState {
    inner: Mutex<StateInner>,
}

impl HianimeState {
    pub fn new() -> Self {
        HianimeState {
            inner: Mutex::new(StateInner {
                trace: VecDeque::new(),
                show_cache: HashMap::new(),
                show_order: VecDeque::new(),
                ep_cache: HashMap::new(),
                ep_order: VecDeque::new(),
            }),
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, StateInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn log(&self, line: String) {
        let mut g = self.lock();
        g.trace.push_back(line);
        while g.trace.len() > TRACE_CAP {
            g.trace.pop_front();
        }
    }
    fn trace_string(&self) -> String {
        self.lock()
            .trace
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn cache_show_get(&self, key: &str) -> Option<ShowResult> {
        let g = self.lock();
        match g.show_cache.get(key) {
            Some((ts, show)) if ts.elapsed() < SHOW_CACHE_TTL => Some(show.clone()),
            _ => None,
        }
    }
    fn cache_show_put(&self, key: String, show: ShowResult) {
        let mut g = self.lock();
        if !g.show_cache.contains_key(&key) {
            g.show_order.push_back(key.clone());
        }
        g.show_cache.insert(key, (Instant::now(), show));
        while g.show_cache.len() > CACHE_CAP {
            match g.show_order.pop_front() {
                Some(old) => {
                    g.show_cache.remove(&old);
                }
                None => break,
            }
        }
    }
    fn cache_eps_get(&self, key: &str) -> Option<Vec<Episode>> {
        let g = self.lock();
        match g.ep_cache.get(key) {
            Some((ts, eps)) if ts.elapsed() < EPISODE_CACHE_TTL => Some(eps.clone()),
            _ => None,
        }
    }
    fn cache_eps_put(&self, key: String, eps: Vec<Episode>) {
        let mut g = self.lock();
        if !g.ep_cache.contains_key(&key) {
            g.ep_order.push_back(key.clone());
        }
        g.ep_cache.insert(key, (Instant::now(), eps));
        while g.ep_cache.len() > CACHE_CAP {
            match g.ep_order.pop_front() {
                Some(old) => {
                    g.ep_cache.remove(&old);
                }
                None => break,
            }
        }
    }
}
impl Default for HianimeState {
    fn default() -> Self {
        Self::new()
    }
}

fn as_string(v: &Option<String>) -> String {
    match v {
        Some(s) => s.chars().take(300).collect(),
        None => String::new(),
    }
}
/// JS Number(string) for the forms a frontend can pass: trim, "" -> 0,
/// 0x/0b/0o integer literals, decimal float (incl. exponent). None = NaN.
/// Callers mirror upstream: asPosInt("") is 0, then `|| 1` makes it 1
/// (see pos_or_one), so empty-string seasons/episodes land on 1 either way.
fn js_number_string(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return Some(0.0);
    }
    let (radix, digits) = if let Some(d) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        (16, d)
    } else if let Some(d) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        (2, d)
    } else if let Some(d) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        (8, d)
    } else {
        (0, t)
    };
    if radix != 0 {
        if digits.is_empty() {
            return None;
        }
        return u64::from_str_radix(digits, radix).ok().map(|v| v as f64);
    }
    t.parse::<f64>().ok()
}
fn as_pos_int(v: Option<&Value>, fallback: i64) -> i64 {
    // JS Number() semantics for strings; `as i64` below truncates toward
    // zero for float inputs, matching upstream's later integer use.
    let n: Option<f64> = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => js_number_string(s),
        _ => None,
    };
    match n {
        Some(n) if n.is_finite() && n >= 0.0 && n < 100000.0 => n as i64,
        _ => fallback,
    }
}
fn pos_or_one(v: Option<&Value>) -> i64 {
    let n = as_pos_int(v, 1);
    if n == 0 { 1 } else { n }
}

fn decode_entities(s: &str) -> String {
    s.replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn unwrap_api_html(body: &str) -> String {
    let mut text = body.to_string();
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        let mut parts: Vec<String> = Vec::new();
        fn walk(v: &Value, parts: &mut Vec<String>) {
            match v {
                Value::String(s) => parts.push(s.clone()),
                Value::Array(a) => {
                    for x in a {
                        walk(x, parts);
                    }
                }
                Value::Object(o) => {
                    for x in o.values() {
                        walk(x, parts);
                    }
                }
                _ => {}
            }
        }
        walk(&v, &mut parts);
        if !parts.is_empty() {
            text = parts.join("\n");
        }
    }
    text.replace("\\\"", "\"")
        .replace("\\/", "/")
        .replace('\\', "")
}

fn get_attr(tag_text: &str, name: &str) -> Option<String> {
    let needle = format!("{}=\"", name);
    let start = tag_text.find(&needle)? + needle.len();
    let rest = &tag_text[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn sanitize_title(t: &str) -> String {
    let cleaned: String = t
        .chars()
        .filter(|c| !matches!(c, '\'' | '`' | '\u{00b4}' | ':' | '!' | '.'))
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn normalize_title(t: &str) -> String {
    let mapped: String = t
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// JS encodeURIComponent(query).replace(/%20/g,"+") (hianime.js:252).
fn encode_query(query: &str) -> String {
    let mut out = String::new();
    for &b in query.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out.replace("%20", "+")
}

fn base64_decode_bytes(input: &str) -> Result<Vec<u8>, String> {
    let mut filtered: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_'))
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    while filtered.ends_with('=') {
        filtered.pop();
    }
    if filtered.len() % 4 == 1 {
        // Node Buffer.from(b64) ignores a lone trailing char (not enough
        // bits for a byte); drop it and decode the rest.
        filtered.pop();
    }
    while filtered.len() % 4 != 0 {
        filtered.push('=');
    }
    STANDARD
        .decode(filtered.as_bytes())
        .map_err(|e| e.to_string())
}

fn deobfuscate_blob(blob: &str) -> Result<String, String> {
    let buf = base64_decode_bytes(blob)?;
    let out: Vec<u8> = buf
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ OBFUSCATION_KEY[i % OBFUSCATION_KEY.len()])
        .collect();
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn extract_blob(html: &str) -> Option<&str> {
    let marker = "window.__P=\"";
    let start = html.find(marker)? + marker.len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn find_m3u8_value(v: &Value) -> Option<String> {
    fn contains_m3u8(s: &str) -> bool {
        s.to_lowercase().contains(".m3u8")
    }
    match v {
        Value::String(s) => {
            if contains_m3u8(s) {
                Some(s.clone())
            } else {
                None
            }
        }
        Value::Array(a) => {
            for x in a {
                if let Some(r) = find_m3u8_value(x) {
                    return Some(r);
                }
            }
            None
        }
        Value::Object(o) => {
            if let Some(Value::String(src)) = o.get("src") {
                if contains_m3u8(src) {
                    return Some(src.clone());
                }
            }
            for x in o.values() {
                if let Some(r) = find_m3u8_value(x) {
                    return Some(r);
                }
            }
            None
        }
        _ => None,
    }
}

fn value_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
fn first_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(Value::String(s)) = v.get(k) {
            if !s.is_empty() {
                return Some(s.as_str());
            }
        }
    }
    None
}

/// Map upstream embed subtitle objects to {url,label,lang?}. Upstream only
/// surfaces the default entry's src (hianime.js:356-358); the full array is
/// kept here so Task 14 can choose.
fn map_subtitles(v: Option<&Value>) -> Vec<SubtitleOut> {
    let mut out = Vec::new();
    let arr = match v {
        Some(Value::Array(a)) => a,
        _ => return out,
    };
    for item in arr {
        match item {
            Value::String(s) if !s.is_empty() => out.push(SubtitleOut {
                url: s.clone(),
                label: "Subtitles".to_string(),
                lang: None,
            }),
            Value::Object(_) => {
                let url = match first_str(item, &["src", "url", "file", "href"]) {
                    Some(u) => u.to_string(),
                    None => continue,
                };
                let lang = first_str(item, &["lang", "language", "srclang", "langCode"])
                    .map(|s| s.to_string());
                let label = first_str(item, &["label", "name", "title", "lang", "language"])
                    .unwrap_or("Subtitles")
                    .to_string();
                out.push(SubtitleOut { url, label, lang });
            }
            _ => {}
        }
    }
    out
}

fn regex_capture_src(text: &str) -> Option<String> {
    let start = text.find("\"src\":\"")? + "\"src\":\"".len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    if end == 0 {
        None
    } else {
        Some(rest[..end].to_string())
    }
}
fn regex_src_m3u8(text: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = text[from..].find("\"src\":\"") {
        let start = from + rel + "\"src\":\"".len();
        let rest = &text[start..];
        if let Some(end) = rest.find('"') {
            let cand = &rest[..end];
            if cand.contains(".m3u8") {
                return Some(cand.to_string());
            }
            from = start + end + 1;
        } else {
            break;
        }
    }
    None
}
/// Split like upstream's split on /},\s*\{/: separator is "}," then
/// optional whitespace then "{". Implemented as a manual scan (no regex).
fn split_fallback_objects(text: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        match text[i..].find("},") {
            Some(rel) => {
                let comma = i + rel;
                let mut j = comma + 2;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'{' {
                    parts.push(&text[start..comma + 1]);
                    start = j + 1;
                    i = start;
                } else {
                    i = comma + 2;
                }
            }
            None => break,
        }
    }
    parts.push(&text[start..]);
    parts
}
fn regex_default_subtitle(text: &str) -> Option<String> {
    // Upstream .find(...) requires BOTH predicates in the same chunk
    // ("default":true AND a "src":" capture) and keeps scanning otherwise.
    // A src present but empty still counts as a capture and stops the
    // search (regex_capture_src yields None for the empty capture).
    for chunk in split_fallback_objects(text) {
        if chunk.contains("\"default\":true") && chunk.contains("\"src\":\"") {
            return regex_capture_src(chunk);
        }
    }
    None
}

/// Returns (masterUrl, defaultSubtitle, allSubtitles). Mirrors upstream:
/// JSON.parse success -> structured findM3u8 + default subtitle only;
/// parse failure -> the two ani-cli regexes (hianime.js:337-367).
fn extract_stream_config(json_text: &str) -> (Option<String>, Option<String>, Vec<SubtitleOut>) {
    match serde_json::from_str::<Value>(json_text) {
        Ok(cfg) => {
            let master = find_m3u8_value(&cfg);
            let subs_val = cfg.get("subtitles");
            let subtitles = map_subtitles(subs_val);
            let mut subtitle: Option<String> = None;
            if let Some(Value::Array(arr)) = subs_val {
                for s in arr {
                    let is_default = s.get("default").map(|d| value_truthy(d)).unwrap_or(false);
                    if is_default {
                        if let Some(Value::String(src)) = s.get("src") {
                            if !src.is_empty() {
                                subtitle = Some(src.clone());
                            }
                        }
                        break;
                    }
                }
            }
            (master, subtitle, subtitles)
        }
        Err(_) => {
            let master = regex_src_m3u8(json_text);
            let subtitle = regex_default_subtitle(json_text);
            let subtitles = match &subtitle {
                Some(u) => vec![SubtitleOut {
                    url: u.clone(),
                    label: "Subtitles".to_string(),
                    lang: None,
                }],
                None => Vec::new(),
            };
            (master, subtitle, subtitles)
        }
    }
}

fn parse_search_results(html: &str) -> Vec<ShowResult> {
    let main = html.split("id=\"main-sidebar\"").next().unwrap_or(html);
    let mut results = Vec::new();
    let needle = "<h3 class=\"film-name\">";
    let mut from = 0usize;
    while let Some(rel) = main[from..].find(needle) {
        let inner_start = from + rel + needle.len();
        let close = match main[inner_start..].find("</h3>") {
            Some(c) => inner_start + c,
            None => break,
        };
        let inner = &main[inner_start..close];
        from = close + "</h3>".len();
        let attrs = match find_anchor_attrs(inner) {
            Some(a) => a,
            None => continue,
        };
        let (href, title) = match (get_attr(attrs, "href"), get_attr(attrs, "title")) {
            (Some(h), Some(t)) if !h.is_empty() && !t.is_empty() => (h, t),
            _ => continue,
        };
        let id_part = href.split('?').next().unwrap_or("");
        let id = id_part
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let jname = get_attr(attrs, "data-jname").and_then(|j| {
            if j.is_empty() {
                None
            } else {
                Some(decode_entities(&j))
            }
        });
        results.push(ShowResult {
            id: id.to_string(),
            title: decode_entities(&title),
            jname,
        });
    }
    results
}
fn find_anchor_attrs(inner: &str) -> Option<&str> {
    let mut from = 0usize;
    while let Some(rel) = inner[from..].find("<a") {
        let after = from + rel + 2;
        let bytes = inner.as_bytes();
        if after < bytes.len() && (bytes[after] as char).is_whitespace() {
            if let Some(end) = inner[after..].find('>') {
                return Some(&inner[after..after + end]);
            }
        }
        from = after;
    }
    None
}

fn parse_episodes(html_unwrapped: &str, show_id: &str) -> Vec<Episode> {
    let mut episodes = Vec::new();
    let watch = format!("/watch/{}?ep=", show_id);
    for chunk in html_unwrapped.split("ep-item").skip(1) {
        let (number, ep_id) = match (get_attr(chunk, "data-number"), get_attr(chunk, "data-id")) {
            (Some(n), Some(e)) if !n.is_empty() && !e.is_empty() => (n, e),
            _ => continue,
        };
        if !ep_id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if !chunk.contains(&watch) {
            continue;
        }
        episodes.push(Episode { ep_id, number });
    }
    episodes
}

fn parse_server_hash(html_unwrapped: &str, mode: &str) -> Option<String> {
    for chunk in html_unwrapped.split("server-item").skip(1) {
        if get_attr(chunk, "data-type").as_deref() == Some(mode)
            && get_attr(chunk, "data-server-name").as_deref() == Some(SERVER_NAME)
        {
            if let Some(hash) = get_attr(chunk, "data-hash") {
                if !hash.is_empty() {
                    return Some(hash);
                }
            }
        }
    }
    None
}

fn embed_origin(url: &str) -> String {
    if let Some(idx) = url.find("://") {
        let after = idx + 3;
        let end = url[after..]
            .find('/')
            .map(|i| after + i)
            .unwrap_or(url.len());
        format!("{}/", &url[..end])
    } else {
        url.to_string()
    }
}
fn mal_id_of(url: &str) -> Option<i64> {
    // Regex-equivalent /mal/(digits)/ : digits must be followed by '/'.
    let mut from = 0usize;
    while let Some(rel) = url[from..].find("/mal/") {
        let start = from + rel + "/mal/".len();
        let rest = &url[start..];
        let digits_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits_end > 0
            && rest
                .get(digits_end..)
                .map(|r| r.starts_with('/'))
                .unwrap_or(false)
        {
            if let Ok(n) = rest[..digits_end].parse::<i64>() {
                return Some(n);
            }
        }
        from = start + digits_end.max(1);
    }
    None
}
fn is_cloudflare_challenge(body: &str) -> bool {
    let lower = body.to_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find("<title>") {
        let after = from + rel + "<title>".len();
        if lower[after..].trim_start().starts_with("just a moment") {
            return true;
        }
        from = after;
    }
    false
}
/// Trace target: full host+path only for hianime.at; every other host
/// (embed, CDN, master) logs scheme+host only, never path/query tokens.
fn trace_target(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) if u.host_str() == Some("hianime.at") => {
            format!("{}{}", u.host_str().unwrap_or("?"), u.path())
        }
        Ok(u) => format!("{}://{}", u.scheme(), u.host_str().unwrap_or("?")),
        Err(_) => "?".to_string(),
    }
}
/// Error-string URL form: scheme+host+path only (query, fragment and
/// userinfo stripped), used wherever a URL lands in a returned error.
fn safe_url_for_error(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => {
            let port = u.port().map(|p| format!(":{}", p)).unwrap_or_default();
            format!(
                "{}://{}{}{}",
                u.scheme(),
                u.host_str().unwrap_or("?"),
                port,
                u.path()
            )
        }
        Err(_) => "invalid url".to_string(),
    }
}
/// Map a reqwest error to a kind/status string with NO URL in it (reqwest's
/// Display form embeds the request URL, query included).
fn map_reqwest_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timeout".to_string()
    } else if e.is_connect() {
        "request failed (connect)".to_string()
    } else if e.is_redirect() {
        "request failed (redirect)".to_string()
    } else if e.is_status() {
        match e.status() {
            Some(st) => format!("request failed (status {})", st.as_u16()),
            None => "request failed (status)".to_string(),
        }
    } else if e.is_body() {
        "request failed (body)".to_string()
    } else if e.is_decode() {
        "request failed (decode)".to_string()
    } else if e.is_builder() {
        "request failed (builder)".to_string()
    } else {
        "request failed".to_string()
    }
}
/// Read a response body as text with the upstream 5 MiB cumulative cap.
async fn read_capped_text(mut resp: reqwest::Response) -> Result<String, String> {
    if let Some(len) = resp.content_length() {
        if len as usize > MAX_TEXT_BYTES {
            return Err("response too large".to_string());
        }
    }
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| map_reqwest_error(&e))? {
        if bytes.len() + chunk.len() > MAX_TEXT_BYTES {
            return Err("response too large".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
fn host_of(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => u.host_str().unwrap_or("?").to_string(),
        Err(_) => "?".to_string(),
    }
}

fn is_private_ipv4(o: [u8; 4]) -> bool {
    let (a, b) = (o[0], o[1]);
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || a >= 224
}
pub(crate) fn is_private_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_ipv4(v4.octets()),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_ipv4(v4.octets());
            }
            if v6.is_unspecified() || v6.is_loopback() {
                return true;
            }
            let seg0 = v6.segments()[0];
            let hi = (seg0 >> 8) as u8;
            hi == 0xfc
                || hi == 0xfd
                || (hi == 0xfe && matches!((seg0 & 0xff) >> 4, 8 | 9 | 10 | 11))
        }
    }
}
/// Host classification shared by the async resolver guard
/// (assert_public_url) and the blocking proxy guard in
/// hianime_server.rs, so both enforce identical SSRF rules while each
/// keeps its own DNS mechanism (spawn_blocking vs detached std thread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublicUrlHost<'a> {
    /// Host is an IP literal (trimmed of [] brackets); payload is that literal.
    IpLiteral(&'a str),
    /// localhost or *.localhost name.
    Localhost,
    /// A DNS name; payload is the trimmed host. port comes from the URL.
    Name(&'a str),
}

/// Classify a parsed URL's host. Scheme (http/https only) and empty-host
/// rejection happen here, before any DNS work, matching the historical
/// guard order: blocked protocol wins over blocked address.
pub(crate) fn classify_public_url_host(u: &reqwest::Url) -> Result<PublicUrlHost<'_>, String> {
    if u.scheme() != "https" && u.scheme() != "http" {
        return Err("Blocked protocol".to_string());
    }
    let host = u
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']');
    if host.is_empty() {
        return Err("Invalid url".to_string());
    }
    if host.parse::<IpAddr>().is_ok() {
        Ok(PublicUrlHost::IpLiteral(host))
    } else if host == "localhost" || host.ends_with(".localhost") {
        Ok(PublicUrlHost::Localhost)
    } else {
        Ok(PublicUrlHost::Name(host))
    }
}

/// Shared SSRF validation core: scheme/host/localhost/IP-literal checks
/// plus, for DNS names, the resolved-address check. resolved_ips is
/// the DNS answer set for Name hosts (empty = blocked: no answers were
/// produced or final validation was reached without resolving); it is
/// ignored for IP literals, so terminal IP/localhost cases pass an
/// empty slice. Any private resolved address blocks, mirroring upstream
/// assertPublicUrl's some-is-private check.
pub(crate) fn validate_public_url_parts(
    u: &reqwest::Url,
    resolved_ips: &[IpAddr],
) -> Result<(), String> {
    match classify_public_url_host(u)? {
        PublicUrlHost::IpLiteral(host) => {
            let ip = host
                .parse::<IpAddr>()
                .map_err(|_| "Invalid url".to_string())?;
            if is_private_ip(&ip) {
                Err("Blocked address".to_string())
            } else {
                Ok(())
            }
        }
        PublicUrlHost::Localhost => Err("Blocked address".to_string()),
        PublicUrlHost::Name(_) => {
            if resolved_ips.is_empty() || resolved_ips.iter().any(|ip| is_private_ip(ip)) {
                Err("Blocked address".to_string())
            } else {
                Ok(())
            }
        }
    }
}

pub(crate) async fn assert_public_url(url_str: &str) -> Result<reqwest::Url, String> {
    let u = reqwest::Url::parse(url_str).map_err(|_| "Invalid url".to_string())?;
    // Shared core decides every terminal case; only the Name case
    // routes to DNS below, then passes its answers back to the core.
    let host = match classify_public_url_host(&u)? {
        PublicUrlHost::IpLiteral(_) | PublicUrlHost::Localhost => {
            validate_public_url_parts(&u, &[])?;
            return Ok(u);
        }
        PublicUrlHost::Name(host) => host,
    };
    let port = u.port_or_known_default().unwrap_or(443);
    // Blocking std DNS lookup runs on a spawn_blocking worker; the async
    // side waits on a channel with a bounded recv_timeout (~8s) so a hung
    // resolver cannot stall the async runtime. Timeout => guard error.
    let host_owned = host.to_string();
    // One spawn_blocking task (handle kept alive by the await below):
    // inside it, a std thread does the blocking lookup and reports over a
    // channel awaited with recv_timeout(~8s), so a hung resolver is
    // bounded and never blocks an async worker. Timeout => guard error.
    let dispatched = tauri::async_runtime::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<std::net::SocketAddr>, String>>();
        // The lookup thread is intentionally detached: on recv_timeout it
        // lives until the OS resolver returns and its result is discarded.
        let _ = std::thread::spawn(move || {
            let result = (host_owned.as_str(), port)
                .to_socket_addrs()
                .map_err(|_| "Blocked address".to_string())
                .map(|it| it.collect::<Vec<std::net::SocketAddr>>());
            let _ = tx.send(result);
        });
        match rx.recv_timeout(Duration::from_secs(8)) {
            Ok(result) => result,
            Err(_) => Err("Blocked address".to_string()),
        }
    })
    .await;
    let addrs: Vec<std::net::SocketAddr> = match dispatched {
        Ok(Ok(addrs)) => addrs,
        Ok(Err(msg)) => return Err(msg),
        Err(_) => return Err("Blocked address".to_string()),
    };
    let ips: Vec<IpAddr> = addrs.iter().map(|a| a.ip()).collect();
    validate_public_url_parts(&u, &ips)?;
    Ok(u)
}

fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        // No auto-redirects: hianime_get follows manually and runs the
        // SSRF guard on every hop (upstream nodeGet hops<8 behaviour).
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| map_reqwest_error(&e))
}

async fn hianime_get(
    client: &reqwest::Client,
    url_str: &str,
    referer: Option<&str>,
    accept: Option<&str>,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<(u16, String), String> {
    assert_public_url(url_str).await?;
    let started = Instant::now();
    let mut current_url = url_str.to_string();
    let mut hops = 0usize;
    loop {
        let mut req = client
            .get(&current_url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", accept.unwrap_or("*/*"))
            .header("Accept-Language", "en-US,en;q=0.9");
        if let Some(r) = referer {
            req = req.header("Referer", r);
        }
        let resp = req.send().await.map_err(|e| map_reqwest_error(&e))?;
        let status = resp.status().as_u16();
        // Manual redirects (client Policy::none): mirror upstream nodeGet,
        // follow while hops < 8, SSRF-guard each hop URL before following.
        if (300..400).contains(&status) && hops < 8 {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_string());
            if let Some(loc) = location {
                let next = reqwest::Url::parse(&current_url)
                    .map_err(|_| "Invalid url".to_string())?
                    .join(&loc)
                    .map_err(|_| "Invalid url".to_string())?;
                assert_public_url(next.as_str()).await?;
                current_url = next.to_string();
                hops += 1;
                continue;
            }
        }
        let final_url = resp.url().to_string();
        if final_url != url_str {
            assert_public_url(&final_url).await?;
        }
        let body = read_capped_text(resp).await?;
        logger(&format!(
            "GET {} status={} {}ms",
            trace_target(&current_url),
            status,
            started.elapsed().as_millis()
        ));
        return Ok((status, body));
    }
}

async fn hianime_curl(
    client: &reqwest::Client,
    url_str: &str,
    referer: Option<&str>,
    accept: Option<&str>,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<String, String> {
    let (status, body) = hianime_get(client, url_str, referer, accept, logger).await?;
    if is_cloudflare_challenge(&body) {
        return Err("Blocked by Cloudflare (HiAnime)".to_string());
    }
    if !(200..300).contains(&status) {
        return Err(format!(
            "Request failed: HTTP {} from {}",
            status,
            safe_url_for_error(url_str)
        ));
    }
    Ok(body)
}

#[derive(Debug, Clone)]
struct AnilistResult {
    title: String,
    romaji: Option<String>,
    episodes: Option<i64>,
    next_title: Option<String>,
    next_romaji: Option<String>,
}
impl AnilistResult {
    fn fallback(title: &str) -> Self {
        AnilistResult {
            title: title.to_string(),
            romaji: None,
            episodes: None,
            next_title: None,
            next_romaji: None,
        }
    }
}
fn anilist_str(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}
fn anilist_title_of(node: &Value) -> Option<String> {
    let t = node.get("title")?;
    anilist_str(t, "english").or_else(|| anilist_str(t, "romaji"))
}
fn anilist_romaji_of(node: &Value) -> Option<String> {
    anilist_str(node.get("title")?, "romaji")
}
fn anilist_episodes_of(node: &Value) -> Option<i64> {
    match node.get("episodes") {
        Some(Value::Number(n)) => n.as_i64().filter(|e| *e != 0),
        _ => None,
    }
}
fn sequel_year(node: &Value) -> i64 {
    if let Some(y) = node
        .get("startDate")
        .and_then(|d| d.get("year"))
        .and_then(|y| y.as_i64())
        .filter(|y| *y != 0)
    {
        return y;
    }
    if let Some(y) = node
        .get("seasonYear")
        .and_then(|y| y.as_i64())
        .filter(|y| *y != 0)
    {
        return y;
    }
    9999
}
fn parse_anilist_response(text: &str, base_title: &str, season: i64) -> AnilistResult {
    let fallback = AnilistResult::fallback(base_title);
    let json: Value = match serde_json::from_str(text) {
        Ok(j) => j,
        Err(_) => return fallback,
    };
    let media = match json.get("data").and_then(|d| d.get("Media")) {
        Some(m) if !m.is_null() => m.clone(),
        _ => return fallback,
    };
    let s1_romaji = media.get("title").and_then(|t| anilist_str(t, "romaji"));
    let s1_episodes = anilist_episodes_of(&media);
    let mut sequels: Vec<Value> = Vec::new();
    if let Some(Value::Array(edges)) = media.get("relations").and_then(|r| r.get("edges")) {
        for e in edges {
            let node = match e.get("node") {
                Some(n) => n,
                None => continue,
            };
            let ok = e.get("relationType").and_then(|v| v.as_str()) == Some("SEQUEL")
                && node.get("type").and_then(|v| v.as_str()) == Some("ANIME")
                && matches!(
                    node.get("format").and_then(|v| v.as_str()),
                    Some("TV") | Some("TV_SHORT")
                );
            if ok {
                sequels.push(node.clone());
            }
        }
    }
    sequels.sort_by_key(|n| sequel_year(n));
    if season <= 1 {
        let next = sequels.first();
        return AnilistResult {
            title: media
                .get("title")
                .and_then(|t| anilist_str(t, "english"))
                .unwrap_or_else(|| base_title.to_string()),
            romaji: s1_romaji,
            episodes: s1_episodes,
            next_title: next.and_then(|n| anilist_title_of(n)),
            next_romaji: next.and_then(|n| anilist_romaji_of(n)),
        };
    }
    let target = match sequels.get((season - 2) as usize) {
        Some(t) => t.clone(),
        None => {
            return AnilistResult {
                romaji: s1_romaji,
                ..fallback
            };
        }
    };
    let next_node = sequels.get((season - 1) as usize);
    AnilistResult {
        title: anilist_title_of(&target).unwrap_or_else(|| base_title.to_string()),
        romaji: anilist_romaji_of(&target).or(s1_romaji),
        episodes: anilist_episodes_of(&target),
        next_title: next_node.and_then(|n| anilist_title_of(n)),
        next_romaji: next_node.and_then(|n| anilist_romaji_of(n)),
    }
}

async fn anilist_season_title(
    client: &reqwest::Client,
    base_title: &str,
    season: i64,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> AnilistResult {
    let query = "query($search:String){Media(search:$search,type:ANIME,sort:SEARCH_MATCH){title{english romaji}episodes relations{edges{relationType node{type format title{english romaji}episodes startDate{year}seasonYear}}}}}";
    let body = json!({ "query": query, "variables": { "search": base_title } });
    let started = Instant::now();
    let resp = client
        .post("https://graphql.anilist.co/")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .timeout(ANILIST_TIMEOUT)
        .body(serde_json::to_string(&body).unwrap_or_default())
        .send()
        .await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            logger(&format!(
                "POST graphql.anilist.co/ error={} {}ms",
                map_reqwest_error(&e),
                started.elapsed().as_millis()
            ));
            return AnilistResult::fallback(base_title);
        }
    };
    let status = resp.status().as_u16();
    let text = match read_capped_text(resp).await {
        Ok(t) => t,
        Err(e) => {
            logger(&format!(
                "POST graphql.anilist.co/ error={} {}ms",
                e,
                started.elapsed().as_millis()
            ));
            return AnilistResult::fallback(base_title);
        }
    };
    logger(&format!(
        "POST graphql.anilist.co/ status={} {}ms",
        status,
        started.elapsed().as_millis()
    ));
    parse_anilist_response(&text, base_title, season)
}

#[derive(Debug, Clone, PartialEq)]
struct AnilistByIdTitle {
    title: String,
    romaji: Option<String>,
    episodes: Option<i64>,
}
fn parse_anilist_by_id_response(text: &str) -> Option<AnilistByIdTitle> {
    let j: Value = serde_json::from_str(text).ok()?;
    let media = j.get("data")?.get("Media")?;
    if media.is_null() {
        return None;
    }
    let t = media.get("title")?;
    let romaji = anilist_str(t, "romaji");
    let title = anilist_str(t, "english").or_else(|| romaji.clone())?;
    Some(AnilistByIdTitle {
        title,
        romaji,
        episodes: anilist_episodes_of(media),
    })
}

async fn anilist_title_by_id(
    client: &reqwest::Client,
    id: i64,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Option<String> {
    let query = "query($id:Int){Media(id:$id,type:ANIME){title{english romaji}episodes}}";
    let body = json!({ "query": query, "variables": { "id": id } });
    let resp = client
        .post("https://graphql.anilist.co/")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .timeout(ANILIST_TIMEOUT)
        .body(serde_json::to_string(&body).unwrap_or_default())
        .send()
        .await
        .ok()?;
    let text = read_capped_text(resp).await.ok()?;
    let parsed = parse_anilist_by_id_response(&text);
    logger(&format!(
        "POST graphql.anilist.co/ byId={} found={} episodes={:?}",
        id,
        parsed.is_some(),
        parsed.as_ref().and_then(|p| p.episodes)
    ));
    parsed.map(|p| p.title)
}

async fn hianime_search(
    client: &reqwest::Client,
    query: &str,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<Vec<ShowResult>, String> {
    let q = encode_query(query);
    let html = hianime_curl(
        client,
        &format!("{}/search?keyword={}", BASE_URL, q),
        None,
        Some("text/html"),
        logger,
    )
    .await?;
    Ok(parse_search_results(&html))
}

async fn hianime_episodes(
    client: &reqwest::Client,
    show_id: &str,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<Vec<Episode>, String> {
    let numeric = match show_id.rfind('-') {
        Some(i) => &show_id[i + 1..],
        None => show_id,
    };
    if numeric.is_empty() || !numeric.chars().all(|c| c.is_ascii_digit()) {
        return Err("Invalid show id".to_string());
    }
    let body = hianime_curl(
        client,
        &format!("{}/api/theme/episode/list/{}", BASE_URL, numeric),
        Some(&format!("{}/", BASE_URL)),
        None,
        logger,
    )
    .await?;
    let html = unwrap_api_html(&body);
    Ok(parse_episodes(&html, show_id))
}

async fn cached_episodes(
    state: &HianimeState,
    client: &reqwest::Client,
    show_id: &str,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<Vec<Episode>, String> {
    if let Some(hit) = state.cache_eps_get(show_id) {
        logger(&format!("episodes cache hit show={}", show_id));
        return Ok(hit);
    }
    let eps = hianime_episodes(client, show_id, logger).await?;
    if !eps.is_empty() {
        state.cache_eps_put(show_id.to_string(), eps.clone());
    }
    Ok(eps)
}

async fn find_show(
    state: &HianimeState,
    client: &reqwest::Client,
    candidates: &[String],
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<Option<ShowResult>, String> {
    let mut seen_set: HashSet<String> = HashSet::new();
    let mut seen_order: Vec<String> = Vec::new();
    let mut unique: Vec<String> = Vec::new();
    for c in candidates {
        let n = normalize_title(c);
        if n.is_empty() || !seen_set.insert(n.clone()) {
            continue;
        }
        seen_order.push(n);
        unique.push(c.clone());
    }
    let cache_key = seen_order.join("|");
    if let Some(hit) = state.cache_show_get(&cache_key) {
        logger("show cache hit");
        return Ok(Some(hit));
    }
    let mut fallback: Option<ShowResult> = None;
    let mut found: Option<ShowResult> = None;
    for candidate in &unique {
        let results = match hianime_search(client, candidate, logger).await {
            Ok(r) => r,
            Err(e) => {
                if e.to_lowercase().contains("cloudflare") {
                    return Err(e);
                }
                logger(&format!("search candidate failed: {}", e));
                continue;
            }
        };
        if results.is_empty() {
            continue;
        }
        let exact = results.iter().find(|r| {
            seen_set.contains(&normalize_title(&r.title))
                || r.jname
                    .as_ref()
                    .map(|j| seen_set.contains(&normalize_title(j)))
                    .unwrap_or(false)
        });
        if let Some(ex) = exact {
            found = Some(ex.clone());
            break;
        }
        if fallback.is_none() {
            fallback = Some(results[0].clone());
        }
    }
    let show = found.or(fallback);
    if let Some(s) = &show {
        state.cache_show_put(cache_key, s.clone());
    }
    Ok(show)
}

fn build_candidates(anilist: &AnilistResult, search_title: &str, title: &str) -> Vec<String> {
    let mut raw: Vec<String> = vec![search_title.to_string(), sanitize_title(search_title)];
    if let Some(r) = &anilist.romaji {
        if search_title == anilist.title {
            raw.push(r.clone());
        }
    }
    if let Some(nr) = &anilist.next_romaji {
        if Some(search_title) == anilist.next_title.as_deref() {
            raw.push(nr.clone());
        }
    }
    raw.push(title.to_string());
    raw.push(sanitize_title(title));
    let mut seen: HashSet<String> = HashSet::new();
    raw.into_iter()
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect()
}

/// Upstream chooses the mode solely from translationType (hianime.js:899);
/// the dub alias only applies when translationType is absent. When
/// translationType is present it wins over dub:true, and any value other
/// than "dub" means sub.
fn translation_mode(args: &ResolveArgs) -> &'static str {
    match args.translation_type.as_deref() {
        Some(tt) => {
            if tt == "dub" {
                "dub"
            } else {
                "sub"
            }
        }
        None => {
            if args.dub == Some(true) {
                "dub"
            } else {
                "sub"
            }
        }
    }
}

fn select_episode<'a>(
    episodes: &'a [Episode],
    is_movie: bool,
    wanted: &str,
) -> Option<&'a Episode> {
    episodes
        .iter()
        .find(|e| e.number == wanted)
        .or_else(|| {
            let w = wanted.parse::<f64>().ok()?;
            episodes
                .iter()
                .find(|e| e.number.parse::<f64>().map(|n| n == w).unwrap_or(false))
        })
        .or_else(|| if is_movie { episodes.first() } else { None })
}

struct StreamOutcome {
    master_url: String,
    referer: String,
    mal_id: Option<i64>,
    subtitle: Option<String>,
    subtitles: Vec<SubtitleOut>,
}

async fn hianime_stream(
    client: &reqwest::Client,
    ep_id: &str,
    mode: &str,
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<StreamOutcome, String> {
    let body = hianime_curl(
        client,
        &format!("{}/api/theme/episode/servers?episodeId={}", BASE_URL, ep_id),
        Some(&format!("{}/", BASE_URL)),
        None,
        logger,
    )
    .await?;
    let html = unwrap_api_html(&body);
    let hash = parse_server_hash(&html, mode)
        .ok_or_else(|| format!("No {} server for {}", SERVER_NAME, mode))?;
    let embed_bytes = base64_decode_bytes(&hash).unwrap_or_default();
    let embed_url = String::from_utf8_lossy(&embed_bytes).trim().to_string();
    let lower = embed_url.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("Invalid embed url".to_string());
    }
    let referer = embed_origin(&embed_url);
    let mal_id = mal_id_of(&embed_url);
    logger(&format!("embed host={}", host_of(&embed_url)));
    let embed_html = hianime_curl(client, &embed_url, None, None, logger).await?;
    let blob = extract_blob(&embed_html).ok_or("Embed config not found")?;
    let json_text = deobfuscate_blob(blob)?;
    let (master, subtitle, mut subtitles) = extract_stream_config(&json_text);
    let master = master
        .ok_or("No m3u8 source in embed config")?
        .replace("\\/", "/");
    let subtitle = subtitle.map(|s| s.replace("\\/", "/"));
    for s in subtitles.iter_mut() {
        s.url = s.url.replace("\\/", "/");
    }
    Ok(StreamOutcome {
        master_url: master,
        referer,
        mal_id,
        subtitle,
        subtitles,
    })
}

async fn resolve_inner(
    args: &ResolveArgs,
    client: &reqwest::Client,
    state: &HianimeState,
    progress: &(dyn Fn(&str) + Sync + Send),
    logger: &(dyn Fn(&str) + Sync + Send),
) -> ResolveResult {
    match resolve_inner_inner(args, client, state, progress, logger).await {
        Ok(r) => r,
        Err(e) => ResolveResult::error_result(&e),
    }
}

async fn resolve_inner_inner(
    args: &ResolveArgs,
    client: &reqwest::Client,
    state: &HianimeState,
    progress: &(dyn Fn(&str) + Sync + Send),
    logger: &(dyn Fn(&str) + Sync + Send),
) -> Result<ResolveResult, String> {
    let mut title = as_string(&args.title);
    if title.is_empty() {
        if let Some(idv) = &args.anilist_id {
            let id = idv
                .as_i64()
                .or_else(|| idv.as_str().and_then(|s| s.parse::<i64>().ok()));
            if let Some(id) = id {
                if let Some(t) = anilist_title_by_id(client, id, logger).await {
                    title = t.chars().take(300).collect();
                }
            }
        }
    }
    if title.is_empty() {
        return Ok(ResolveResult::error_result("Missing title"));
    }
    let is_movie = args.is_movie.unwrap_or(false);
    let season = pos_or_one(args.season_number.as_ref());
    let episode_number = pos_or_one(args.episode_number.as_ref());
    let mode = translation_mode(args);
    logger(&format!(
        "resolve start title={} season={} episode={} mode={} movie={}",
        title, season, episode_number, mode, is_movie
    ));
    progress("search");
    let anilist = if is_movie {
        AnilistResult::fallback(&title)
    } else {
        anilist_season_title(client, &title, season, logger).await
    };
    let mut search_title = anilist.title.clone();
    let mut adjusted = episode_number;
    if !is_movie {
        if let Some(eps) = anilist.episodes {
            if episode_number > eps && anilist.next_title.is_some() {
                adjusted = episode_number - eps;
                search_title = anilist.next_title.clone().unwrap();
            }
        }
    }
    let candidates = build_candidates(&anilist, &search_title, &title);
    let show = find_show(state, client, &candidates, logger).await?;
    let show = match show {
        Some(s) => s,
        None => {
            return Ok(ResolveResult::error_result(&format!(
                "No results for: {}",
                search_title
            )));
        }
    };
    logger(&format!("show matched id={} title={}", show.id, show.title));
    progress("episodes");
    let episodes = cached_episodes(state, client, &show.id, logger).await?;
    if episodes.is_empty() {
        return Ok(ResolveResult::error_result(&format!(
            "No episodes found for: {}",
            show.title
        )));
    }
    let wanted = if is_movie {
        "1".to_string()
    } else {
        adjusted.to_string()
    };
    let episode = match select_episode(&episodes, is_movie, &wanted) {
        Some(e) => e.clone(),
        None => {
            return Ok(ResolveResult::error_result(&format!(
                "Episode {} not found",
                wanted
            )));
        }
    };
    logger(&format!(
        "episode selected number={} epId={} (of {})",
        episode.number,
        episode.ep_id,
        episodes.len()
    ));
    progress("stream");
    let stream = hianime_stream(client, &episode.ep_id, mode, logger).await?;
    logger(&format!(
        "stream ok host={} malId={:?} subtitles={}",
        host_of(&stream.master_url),
        stream.mal_id,
        stream.subtitles.len()
    ));
    Ok(ResolveResult {
        ok: true,
        url: Some(stream.master_url.clone()),
        stream_url: Some(stream.master_url),
        subtitles: stream.subtitles,
        subtitle: stream.subtitle,
        referer: Some(stream.referer),
        resolution: Some("auto".to_string()),
        source_name: Some(SERVER_NAME.to_string()),
        is_direct_mp4: Some(false),
        mal_id: stream.mal_id,
        search_title: Some(search_title),
        matched_title: Some(show.title),
        error: None,
    })
}

fn emit_progress(app: &AppHandle, stage: &str) {
    let payload = json!({ "stage": stage });
    if let Some(window) = app.get_window("main") {
        let _ = window.emit("hianime-progress", payload);
    } else {
        let _ = app.emit("hianime-progress", payload);
    }
}

#[tauri::command]
pub async fn resolve_hianime(
    app: AppHandle,
    state: State<'_, HianimeState>,
    args: Option<ResolveArgs>,
) -> Result<ResolveResult, String> {
    let args = args.unwrap_or_default();
    let logger = |line: &str| {
        state.log(line.to_string());
    };
    let progress = |stage: &str| {
        state.log(format!("stage {}", stage));
        emit_progress(&app, stage);
    };
    let client = match build_client() {
        Ok(c) => c,
        Err(e) => return Ok(ResolveResult::error_result(&e)),
    };
    Ok(resolve_inner(&args, &client, &state, &progress, &logger).await)
}

/// Returns the diagnostic trace of the last resolve(s) (ring buffer, last
/// 200 lines: stage timings, hosts contacted, error lines; no URLs with
/// query strings, no secrets). With epId/showId/title args it first runs
/// the matching upstream debug probe (hianime.js:982-1005) and appends its
/// outcome, then returns the trace. Gating is the caller's choice: this
/// returns data only when called. NOTE deviation: upstream returns an
/// object; per M4-1 brief this returns the trace String.
#[tauri::command]
pub async fn debug_hianime(
    state: State<'_, HianimeState>,
    args: Option<DebugArgs>,
) -> Result<String, String> {
    let args = args.unwrap_or_default();
    let wants_network = args.ep_id.is_some() || args.show_id.is_some() || args.title.is_some();
    if wants_network {
        let logger = |line: &str| {
            state.log(line.to_string());
        };
        match build_client() {
            Ok(client) => {
                if let Some(epv) = &args.ep_id {
                    let ep_id = match epv {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let mode = args.mode.as_deref().unwrap_or("sub");
                    match hianime_stream(&client, &ep_id, mode, &logger).await {
                        Ok(s) => state.log(format!(
                            "debug epId={} ok masterHost={} referer={} malId={:?} subtitles={}",
                            ep_id,
                            host_of(&s.master_url),
                            s.referer,
                            s.mal_id,
                            s.subtitles.len()
                        )),
                        Err(e) => state.log(format!(
                            "debug epId={} error: {}",
                            ep_id,
                            truncate_error(&e)
                        )),
                    }
                } else if let Some(sv) = &args.show_id {
                    let show_id = match sv {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    match hianime_episodes(&client, &show_id, &logger).await {
                        Ok(eps) => {
                            let first: Vec<String> = eps
                                .iter()
                                .take(50)
                                .map(|e| format!("{}={}", e.number, e.ep_id))
                                .collect();
                            state.log(format!(
                                "debug showId={} count={} episodes={}",
                                show_id,
                                eps.len(),
                                first.join(",")
                            ));
                        }
                        Err(e) => state.log(format!(
                            "debug showId={} error: {}",
                            show_id,
                            truncate_error(&e)
                        )),
                    }
                } else if let Some(t) = &args.title {
                    let season = pos_or_one(args.season.as_ref());
                    let resolved = anilist_season_title(&client, t, season, &logger).await;
                    state.log(format!(
                        "debug title resolvedTitle={} romaji={:?} episodes={:?} nextTitle={:?}",
                        resolved.title, resolved.romaji, resolved.episodes, resolved.next_title
                    ));
                    match hianime_search(&client, &resolved.title, &logger).await {
                        Ok(results) => {
                            let list: Vec<String> = results
                                .iter()
                                .map(|r| format!("{}:{}", r.id, r.title))
                                .collect();
                            state.log(format!("debug search results={}", list.join(" | ")));
                        }
                        Err(e) => state.log(format!("debug search error: {}", truncate_error(&e))),
                    }
                }
            }
            Err(e) => state.log(format!("debug client error: {}", e)),
        }
    }
    let trace = state.trace_string();
    Ok(if trace.is_empty() {
        "(no hianime resolve yet)".to_string()
    } else {
        trace
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    // Hardcoded known-answer vector generated with an independent Python
    // snippet (XOR each byte with key[i % 14], key "otaku-embed-v1",
    // then base64), NOT by this module's own encode helper.
    const KAT_JSON: &str = "{\"src\":\"https://example.com/master.m3u8\",\"subtitles\":[{\"src\":\"https://example.com/en.vtt\",\"label\":\"English\",\"lang\":\"en\",\"default\":true}]}";
    const KAT_BLOB: &str = "FFYSGRYPX08KERBdBQtAWwQTFEAVAQdLB0IbHgIVEh8QX0sAURBcD1oTHAEDHxxZCQgRR152DRMcBgJJTw8NGRYVFxdZHgoMAAYFQQBDAQoJAhNfQQIVH1cBRwEDBwFBVAtNMQ8MGUQWBUBJRkEXXwhWW0kQQ0dBQAEBSxdEAwBDUQFfEAgfOBk=";
    const KAT2_JSON: &str = "{\"src\":\"https://cdn.example.net/hls/master.m3u8\"}";
    const KAT2_BLOB: &str = "FFYSGRYPX08KERBdBQtAWwIPGwMAFQMIFEETHwERFUQdQRZCDwQXWRNDQRlSHk0PGA==";
    // Multibyte KAT, generated with the same independent Python snippet:
    // plaintext is UTF-8 (Japanese label), XOR is over BYTES upstream.
    const KAT_JA_JSON: &str = "{\"src\":\"https://example.com/master.m3u8\",\"subtitles\":[{\"src\":\"https://example.com/ja.vtt\",\"label\":\"日本語\",\"lang\":\"ja\",\"default\":true}]}";
    const KAT_JA_BLOB: &str = "FFYSGRYPX08KERBdBQtAWwQTFEAVAQdLB0IbHgIVEh8QX0sAURBcD1oTHAEDHxxZCQgRR152DRMcBgJJTw8NGRYVFxdZHgoMAAYFQQBDAQoJAhxQQQIVH1cBRwEDBwFBVAtNkvbOk7HJhcj7RgFUXQ4aBklPDw8MQElGSRNXDgENH1cXER8XABlwCw==";

    fn test_encode_blob(json_text: &str) -> String {
        let key = b"otaku-embed-v1";
        let xored: Vec<u8> = json_text
            .bytes()
            .enumerate()
            .map(|(i, b)| b ^ key[i % key.len()])
            .collect();
        STANDARD.encode(xored)
    }

    #[test]
    fn xor_decode_hardcoded_known_answer() {
        assert_eq!(deobfuscate_blob(KAT_BLOB).unwrap(), KAT_JSON);
        assert_eq!(deobfuscate_blob(KAT2_BLOB).unwrap(), KAT2_JSON);
        let (master, subtitle, subs) = extract_stream_config(KAT_JSON);
        assert_eq!(master.as_deref(), Some("https://example.com/master.m3u8"));
        assert_eq!(subtitle.as_deref(), Some("https://example.com/en.vtt"));
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].label, "English");
        assert_eq!(subs[0].lang.as_deref(), Some("en"));
    }

    #[test]
    fn xor_roundtrip_independent_encode() {
        let json = "{\"src\":\"https://hls.example.org/a/b.m3u8?tok=1\",\"subtitles\":[]}";
        let blob = test_encode_blob(json);
        assert_eq!(deobfuscate_blob(&blob).unwrap(), json);
    }

    #[test]
    fn m3u8_structured_src_wins_and_nested_find() {
        let v: Value = serde_json::from_str(
            "{\"nested\":{\"src\":\"https://x/nested.m3u8\"},\"src\":\"https://x/top.m3u8\"}",
        )
        .unwrap();
        assert_eq!(find_m3u8_value(&v).as_deref(), Some("https://x/top.m3u8"));
        let v2: Value =
            serde_json::from_str("{\"a\":[{\"deep\":\"https://x/deep.M3U8\"}]}").unwrap();
        assert_eq!(find_m3u8_value(&v2).as_deref(), Some("https://x/deep.M3U8"));
    }

    #[test]
    fn m3u8_regex_fallback_on_invalid_json() {
        let text = "garbage {\"src\":\"https://x/master.m3u8\",\"q\":1},{\"src\":\"https://x/en.vtt\",\"default\":true}";
        let (master, subtitle, subs) = extract_stream_config(text);
        assert_eq!(master.as_deref(), Some("https://x/master.m3u8"));
        assert_eq!(subtitle.as_deref(), Some("https://x/en.vtt"));
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].url, "https://x/en.vtt");
    }

    #[test]
    fn m3u8_no_match_is_none() {
        let (m1, _, _) = extract_stream_config("{\"src\":\"https://x/page.html\"}");
        assert!(m1.is_none());
        let (m2, _, _) = extract_stream_config("no json and no src here");
        assert!(m2.is_none());
        assert!(find_m3u8_value(&json!({"a": 1})).is_none());
    }

    #[test]
    fn subtitle_mapping_url_label_lang_defaults() {
        let arr = json!([
            {"src":"https://x/en.vtt","label":"English","lang":"en","default":true},
            {"src":"https://x/es.vtt","name":"Spanish"},
            {"url":"https://x/fr.vtt","language":"fr"},
            {"file":"https://x/de.vtt"},
            {"label":"no url here"},
            "https://x/plain.vtt"
        ]);
        let subs = map_subtitles(Some(&arr));
        assert_eq!(subs.len(), 5);
        assert_eq!(subs[0].url, "https://x/en.vtt");
        assert_eq!(subs[0].label, "English");
        assert_eq!(subs[0].lang.as_deref(), Some("en"));
        assert_eq!(subs[1].label, "Spanish");
        assert!(subs[1].lang.is_none());
        assert_eq!(subs[2].url, "https://x/fr.vtt");
        assert_eq!(subs[2].label, "fr");
        assert_eq!(subs[3].label, "Subtitles");
        assert_eq!(subs[4].url, "https://x/plain.vtt");
        let (_, def, _) = extract_stream_config(
            "{\"src\":\"https://x/m.m3u8\",\"subtitles\":[{\"src\":\"https://x/a.vtt\"},{\"src\":\"https://x/b.vtt\",\"default\":true}]}",
        );
        assert_eq!(def.as_deref(), Some("https://x/b.vtt"));
    }

    #[test]
    fn blob_extraction_from_html() {
        let html = "<script>window.__P=\"abcDEF123+/==\";var x=1;</script>";
        assert_eq!(extract_blob(html), Some("abcDEF123+/=="));
        assert_eq!(extract_blob("<p>nothing</p>"), None);
    }

    #[test]
    fn search_parsing_cuts_sidebar_and_decodes_entities() {
        let html = "<h3 class=\"film-name\"><a href=\"https://hianime.at/one-piece-100?x=1\" title=\"One &amp; Piece\" data-jname=\"One Piece JP\">x</a></h3><div id=\"main-sidebar\"><h3 class=\"film-name\"><a href=\"https://hianime.at/sidebar-1\" title=\"Sidebar\">y</a></h3>";
        let r = parse_search_results(html);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, "one-piece-100");
        assert_eq!(r[0].title, "One & Piece");
        assert_eq!(r[0].jname.as_deref(), Some("One Piece JP"));
    }

    #[test]
    fn episodes_parsing_requires_watch_link_and_digit_id() {
        let html = "pre ep-item <a data-number=\"1\" data-id=\"111\" href=\"/watch/one-piece-100?ep=111\">1</a> ep-item <a data-number=\"2\" data-id=\"abc\" href=\"/watch/one-piece-100?ep=abc\">2</a> ep-item <a data-number=\"3\" data-id=\"333\" href=\"/watch/other-show-9?ep=333\">3</a>";
        let eps = parse_episodes(html, "one-piece-100");
        assert_eq!(eps.len(), 1);
        assert_eq!(eps[0].ep_id, "111");
        assert_eq!(eps[0].number, "1");
    }

    #[test]
    fn server_hash_parsing_picks_named_server_and_mode() {
        let html = "x server-item <div data-type=\"sub\" data-server-name=\"Other\" data-hash=\"b3RoZXI=\"> server-item <div data-type=\"dub\" data-server-name=\"ZokoAnime\" data-hash=\"ZHVi\"> server-item <div data-type=\"sub\" data-server-name=\"ZokoAnime\" data-hash=\"c3Vi\">";
        assert_eq!(parse_server_hash(html, "sub").as_deref(), Some("c3Vi"));
        assert_eq!(parse_server_hash(html, "dub").as_deref(), Some("ZHVi"));
        assert!(parse_server_hash(html, "raw").is_none());
    }

    #[test]
    fn unwrap_entities_normalize_and_query_encoding() {
        let body = "{\"html\":\"<a data-number=\\\"1\\\" href=\\\"\\/watch\\/x-1?ep=1\\\">\"}";
        let out = unwrap_api_html(body);
        assert!(out.contains("data-number=\"1\""), "got: {}", out);
        assert!(out.contains("/watch/x-1?ep=1"), "got: {}", out);
        assert_eq!(
            decode_entities("It&#39;s &quot;ok&quot; &amp;gt;"),
            "It's \"ok\" &gt;"
        );
        assert_eq!(normalize_title("  One--Piece!! 2 "), "one piece 2");
        assert_eq!(sanitize_title("Frieren: Beyond!"), "Frieren Beyond");
        assert_eq!(encode_query("One Piece +"), "One+Piece+%2B");
        assert_eq!(
            embed_origin("https://embed.example.net/mal/123/e1"),
            "https://embed.example.net/"
        );
        assert_eq!(mal_id_of("https://embed.example.net/mal/123/e1"), Some(123));
        assert!(is_cloudflare_challenge("<title>  Just a moment...</title>"));
        assert!(!is_cloudflare_challenge("<title>Watch One Piece</title>"));
    }

    #[test]
    fn anilist_season_title_picks_sequel_and_sorts_by_year() {
        let body = "{\"data\":{\"Media\":{\"title\":{\"english\":\"Frieren\",\"romaji\":\"Sousou\"},\"episodes\":28,\"relations\":{\"edges\":[{\"relationType\":\"SEQUEL\",\"node\":{\"type\":\"ANIME\",\"format\":\"TV\",\"title\":{\"english\":\"Frieren S3\",\"romaji\":\"S3\"},\"episodes\":10,\"startDate\":{\"year\":2028}}},{\"relationType\":\"SEQUEL\",\"node\":{\"type\":\"ANIME\",\"format\":\"TV\",\"title\":{\"english\":\"Frieren S2\",\"romaji\":\"S2R\"},\"episodes\":13,\"startDate\":{\"year\":2026}}},{\"relationType\":\"SIDE_STORY\",\"node\":{\"type\":\"ANIME\",\"format\":\"TV\",\"title\":{\"english\":\"Ova\",\"romaji\":\"Ova\"},\"episodes\":1,\"startDate\":{\"year\":2025}}}]}}}}";
        let s1 = parse_anilist_response(body, "Frieren", 1);
        assert_eq!(s1.title, "Frieren");
        assert_eq!(s1.episodes, Some(28));
        assert_eq!(s1.next_title.as_deref(), Some("Frieren S2"));
        let s2 = parse_anilist_response(body, "Frieren", 2);
        assert_eq!(s2.title, "Frieren S2");
        assert_eq!(s2.episodes, Some(13));
        assert_eq!(s2.next_title.as_deref(), Some("Frieren S3"));
        let fb = parse_anilist_response("not json", "Frieren", 2);
        assert_eq!(fb.title, "Frieren");
        assert!(fb.episodes.is_none());
    }

    #[test]
    fn xor_multibyte_known_answer() {
        assert_eq!(deobfuscate_blob(KAT_JA_BLOB).unwrap(), KAT_JA_JSON);
        let (master, subtitle, subs) = extract_stream_config(KAT_JA_JSON);
        assert_eq!(master.as_deref(), Some("https://example.com/master.m3u8"));
        assert_eq!(subtitle.as_deref(), Some("https://example.com/ja.vtt"));
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].label, "\u{65e5}\u{672c}\u{8a9e}");
        assert_eq!(subs[0].lang.as_deref(), Some("ja"));
    }

    #[test]
    fn fallback_split_whitespace_and_first_default_wins() {
        let text = "garbage {\"src\":\"https://x/master.m3u8\"},   {\"src\":\"https://x/first.vtt\",\"default\":true},\n{\"src\":\"https://x/second.vtt\",\"default\":true}";
        let (master, subtitle, subs) = extract_stream_config(text);
        assert_eq!(master.as_deref(), Some("https://x/master.m3u8"));
        assert_eq!(subtitle.as_deref(), Some("https://x/first.vtt"));
        assert_eq!(subs.len(), 1);
        // Upstream .find semantics: a default chunk WITHOUT a src does not
        // terminate the search; scanning continues to the src chunk.
        let text2 = "x {\"src\":\"https://x/m.m3u8\"}, {\"default\":true}, {\"src\":\"https://x/late.vtt\",\"default\":true}";
        let (_, subtitle2, subs2) = extract_stream_config(text2);
        assert_eq!(subtitle2.as_deref(), Some("https://x/late.vtt"));
        assert_eq!(subs2.len(), 1);
        assert_eq!(subs2[0].url, "https://x/late.vtt");
        // A src present but empty counts as a capture and stops the search.
        let text3 = "x {\"src\":\"https://x/m.m3u8\"}, {\"src\":\"\",\"default\":true}, {\"src\":\"https://x/late.vtt\",\"default\":true}";
        let (_, subtitle3, subs3) = extract_stream_config(text3);
        assert!(subtitle3.is_none());
        assert!(subs3.is_empty());
    }

    #[test]
    fn mal_id_requires_trailing_slash() {
        assert_eq!(mal_id_of("https://e/mal/123/e1"), Some(123));
        assert_eq!(mal_id_of("https://e/mal/123"), None);
        assert_eq!(mal_id_of("https://e/mal/123?x=1"), None);
        assert_eq!(mal_id_of("https://e/mal/abc/"), None);
        assert_eq!(mal_id_of("https://e/mal/12a/mal/34/"), Some(34));
    }

    #[test]
    fn search_parsing_skips_empty_href_title_and_empty_jname() {
        let html = concat!(
            "<h3 class=\"film-name\"><a href=\"https://hianime.at/a-1\" title=\"\" data-jname=\"X\">x</a></h3>",
            "<h3 class=\"film-name\"><a href=\"\" title=\"No Href\">x</a></h3>",
            "<h3 class=\"film-name\"><a href=\"https://hianime.at/ok-9\" title=\"Ok\" data-jname=\"\">x</a></h3>"
        );
        let r = parse_search_results(html);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, "ok-9");
        assert_eq!(r[0].title, "Ok");
        assert!(r[0].jname.is_none());
    }

    #[test]
    fn js_number_string_semantics() {
        assert_eq!(as_pos_int(Some(&json!("0x10")), 1), 16);
        assert_eq!(as_pos_int(Some(&json!("0Xff")), 1), 255);
        assert_eq!(as_pos_int(Some(&json!("0b101")), 1), 5);
        assert_eq!(as_pos_int(Some(&json!("  2.9 ")), 99), 2);
        assert_eq!(as_pos_int(Some(&json!("1e2")), 99), 100);
        // Number("") === 0 upstream; asPosInt returns 0 and the caller's
        // `|| 1` (pos_or_one) turns it into 1.
        assert_eq!(as_pos_int(Some(&json!("")), 99), 0);
        assert_eq!(pos_or_one(Some(&json!(""))), 1);
        assert_eq!(as_pos_int(Some(&json!("abc")), 99), 99);
        assert_eq!(as_pos_int(Some(&json!("0xZZ")), 99), 99);
        assert_eq!(as_pos_int(Some(&json!(-3)), 99), 99);
    }

    #[test]
    fn translation_mode_translation_type_wins_over_dub_alias() {
        let a = ResolveArgs {
            translation_type: Some("sub".to_string()),
            dub: Some(true),
            ..Default::default()
        };
        assert_eq!(translation_mode(&a), "sub");
        let b = ResolveArgs {
            translation_type: Some("dub".to_string()),
            dub: Some(false),
            ..Default::default()
        };
        assert_eq!(translation_mode(&b), "dub");
        let c = ResolveArgs {
            translation_type: None,
            dub: Some(true),
            ..Default::default()
        };
        assert_eq!(translation_mode(&c), "dub");
        let d = ResolveArgs::default();
        assert_eq!(translation_mode(&d), "sub");
    }

    #[test]
    fn anilist_by_id_parse_fixture() {
        let body = "{\"data\":{\"Media\":{\"id\":52991,\"title\":{\"english\":\"Frieren\",\"romaji\":\"Sousou no Frieren\"},\"episodes\":28}}}";
        let parsed = parse_anilist_by_id_response(body).expect("parsed");
        assert_eq!(parsed.title, "Frieren");
        assert_eq!(parsed.romaji.as_deref(), Some("Sousou no Frieren"));
        assert_eq!(parsed.episodes, Some(28));
        let romaji_only = "{\"data\":{\"Media\":{\"title\":{\"english\":\"\",\"romaji\":\"Romaji Title\"},\"episodes\":12}}}";
        let p2 = parse_anilist_by_id_response(romaji_only).expect("parsed2");
        assert_eq!(p2.title, "Romaji Title");
        assert_eq!(p2.episodes, Some(12));
        assert!(parse_anilist_by_id_response("not json").is_none());
        assert!(parse_anilist_by_id_response("{\"data\":{\"Media\":null}}").is_none());
    }

    #[test]
    fn episode_cache_fifo_cap() {
        let state = HianimeState::new();
        for i in 0..201 {
            state.cache_eps_put(
                format!("show-{}", i),
                vec![Episode {
                    ep_id: i.to_string(),
                    number: "1".to_string(),
                }],
            );
        }
        assert!(state.cache_eps_get("show-0").is_none());
        assert!(state.cache_eps_get("show-200").is_some());
        assert_eq!(state.lock().ep_cache.len(), CACHE_CAP);
    }

    #[test]
    fn base64_len_mod4_eq1_drops_leftover_char() {
        // "QUFB" is base64("AAA"); the trailing lone char is dropped
        // (Node Buffer parity) instead of erroring.
        assert_eq!(base64_decode_bytes("QUFBQ").unwrap(), b"AAA".to_vec());
        assert_eq!(base64_decode_bytes("QUFB").unwrap(), b"AAA".to_vec());
    }

    #[test]
    fn safe_url_and_trace_target_strip_secrets() {
        assert_eq!(
            safe_url_for_error("https://user:pass@hianime.at/search?keyword=secret#frag"),
            "https://hianime.at/search"
        );
        assert_eq!(
            safe_url_for_error("https://user@example.com:8443/a/b?x=1"),
            "https://example.com:8443/a/b"
        );
        assert_eq!(
            trace_target("https://hianime.at/search?keyword=x"),
            "hianime.at/search"
        );
        assert_eq!(
            trace_target("https://embed.example.net/stream/mal/1/sub?token=x"),
            "https://embed.example.net"
        );
        assert_eq!(trace_target("not a url"), "?");
    }

    #[test]
    fn error_result_shape_and_truncation() {
        let long = "x".repeat(250);
        let r = ResolveResult::error_result(&long);
        assert!(!r.ok);
        let err = r.error.expect("error");
        assert_eq!(err.chars().count(), 200);
        assert!(r.subtitles.is_empty());
        assert!(r.url.is_none());
        assert!(r.stream_url.is_none());
        assert!(r.subtitle.is_none());
    }

    #[test]
    fn shared_ssrf_core_table() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let check = |url: &str, resolved: &[IpAddr]| {
            let u = reqwest::Url::parse(url).expect("parse test url");
            validate_public_url_parts(&u, resolved)
        };
        // Public IP literals pass with no DNS answers supplied.
        for url in [
            "https://8.8.8.8/master.m3u8",
            "https://1.1.1.1/",
            "https://[2606:4700:4700::1111]/",
        ] {
            assert_eq!(check(url, &[]), Ok(()), "{url}");
        }
        // Private/reserved IPv4 literals block.
        for url in [
            "https://127.0.0.1/",
            "https://10.0.0.1/",
            "https://172.16.0.1/",
            "https://172.31.255.1/",
            "https://192.168.1.1/",
            "https://100.64.0.1/",
            "https://100.127.0.1/",
            "https://169.254.1.1/",
            "https://0.0.0.0/",
            "https://224.0.0.1/",
        ] {
            assert_eq!(check(url, &[]), Err("Blocked address".to_string()), "{url}");
        }
        // Private/reserved IPv6 literals block, including v4-mapped.
        for url in [
            "https://[::1]/",
            "https://[::]/",
            "https://[fc00::1]/",
            "https://[fd12::1]/",
            "https://[fe80::1]/",
            "https://[::ffff:10.0.0.1]/",
            "https://[::ffff:127.0.0.1]/",
        ] {
            assert_eq!(check(url, &[]), Err("Blocked address".to_string()), "{url}");
        }
        // A mapped *public* v4 is allowed (mapped classification follows the v4).
        assert_eq!(check("https://[::ffff:8.8.8.8]/", &[]), Ok(()));
        // Localhost names block regardless of supplied answers.
        for url in ["https://localhost/", "https://sub.localhost/x"] {
            assert_eq!(check(url, &[]), Err("Blocked address".to_string()), "{url}");
            assert_eq!(
                check(url, &[ip("8.8.8.8")]),
                Err("Blocked address".to_string()),
                "{url} with public answers still blocks"
            );
        }
        // Scheme wins over address checks (historical guard order).
        assert_eq!(
            check("ftp://8.8.8.8/", &[]),
            Err("Blocked protocol".to_string())
        );
        assert_eq!(
            check("ftp://127.0.0.1/", &[]),
            Err("Blocked protocol".to_string())
        );
        // DNS names: only all-public non-empty answers pass.
        assert_eq!(check("https://example.com/", &[ip("8.8.8.8")]), Ok(()));
        assert_eq!(
            check("https://example.com/", &[ip("8.8.8.8"), ip("1.1.1.1")]),
            Ok(())
        );
        assert_eq!(
            check("https://example.com/", &[]),
            Err("Blocked address".to_string())
        );
        assert_eq!(
            check("https://example.com/", &[ip("8.8.8.8"), ip("10.0.0.1")]),
            Err("Blocked address".to_string())
        );
        assert_eq!(
            check("https://example.com/", &[ip("::1")]),
            Err("Blocked address".to_string())
        );
        assert_eq!(
            check("https://example.com/", &[ip("::ffff:192.168.0.1")]),
            Err("Blocked address".to_string())
        );
        // IP literals ignore the supplied answers entirely.
        assert_eq!(check("https://8.8.8.8/", &[ip("10.0.0.1")]), Ok(()));
    }

    #[test]
    #[ignore = "live network test: run with cargo test -- --ignored hianime_live"]
    fn hianime_live_resolve_frieren_ep1() {
        tauri::async_runtime::block_on(async {
            let args = ResolveArgs {
                title: Some("Frieren: Beyond Journey's End".to_string()),
                season_number: Some(json!(1)),
                episode_number: Some(json!(1)),
                is_movie: Some(false),
                translation_type: Some("sub".to_string()),
                dub: None,
                anilist_id: None,
            };
            let client = build_client().expect("client");
            let state = HianimeState::new();
            let stages: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
            let result = resolve_inner(
                &args,
                &client,
                &state,
                &|s: &str| stages.lock().unwrap().push(s.to_string()),
                &|l: &str| println!("{}", l),
            )
            .await;
            println!("stages={:?}\nresult={:?}", stages.lock().unwrap(), result);
            assert_eq!(
                stages.lock().unwrap().clone(),
                vec![
                    "search".to_string(),
                    "episodes".to_string(),
                    "stream".to_string()
                ]
            );
            assert!(result.ok, "resolve failed: {:?}", result.error);
            let url = result.stream_url.expect("streamUrl");
            assert!(url.contains(".m3u8"), "streamUrl not m3u8: {}", url);
        });
    }
}
