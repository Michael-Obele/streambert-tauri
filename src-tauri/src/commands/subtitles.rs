//! Subtitles backend (M5-2): port of upstream src/ipc/subtitles.js handlers
//! search-subtitles, get-subtitle-url, download-subtitles-for-file and
//! delete-subtitle-file, plus wyzie-validate-key (see note on that command:
//! upstream ships no handler for it, only the preload bridge and the modal
//! consumer expecting { ok, error }).
//!
//! Provider request/response shapes, timeouts (12s search, 30s download),
//! ZIP rules (first srt/vtt/ass/ssa entry, 10MB decompressed cap) and the
//! subtitle naming/registry semantics mirror the upstream handlers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, State};

use crate::commands::downloads::{
    DownloadsState, SubtitlePathEntry, canonicalize_path, download_subtitle_file_to_handle,
    downloads_store_path, lock_inner, percent_decode, prune_subtitle_path, register_subtitle_paths,
    save_store_locked, subtitle_dest_path, subtitle_safe_lang,
};

const SEARCH_TIMEOUT_SECS: u64 = 12;
const DOWNLOAD_TIMEOUT_SECS: u64 = 30;
const ZIP_MAX_OUTPUT_BYTES: u64 = 10 * 1024 * 1024;
const SUBTITLE_EXTS: [&str; 4] = ["srt", "vtt", "ass", "ssa"];
const TEMP_SUB_TTL_SECS: u64 = 300;

// -- small JS-semantics helpers ------------------------------------------------

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn value_to_js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                if f == f.trunc() && f.abs() < 1e21 {
                    format!("{}", f as i64)
                } else {
                    format!("{f}")
                }
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn opt_value_string(v: &Option<Value>) -> String {
    match v {
        Some(val) => value_to_js_string(val),
        None => String::new(),
    }
}

fn get_str(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// JS or-chain over string fields: first non-empty wins.
fn first_nonempty_str(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        let s = get_str(v, k);
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn js_count(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().map(|f| f as u64))
            .unwrap_or(0),
        _ => 0,
    }
}

/// JS encodeURIComponent: everything except A-Za-z0-9 - _ . ! ~ * ' ( ) is
/// percent-escaped as UTF-8 bytes with uppercase hex.
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let unreserved = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Sanitized transport error text (local equivalent of hianime's
/// map_reqwest_error): reqwest error Display embeds the full request URL,
/// which for provider searches carries api_key/key query params, so it must
/// never reach the renderer or logs.
fn transport_error(e: &reqwest::Error) -> String {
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

fn transport_error_or(e: &reqwest::Error, timeout_msg: &str) -> String {
    if e.is_timeout() {
        timeout_msg.to_string()
    } else {
        transport_error(e)
    }
}

/// Read a provider response body, mapping timeouts to the provider's
/// timeout sentence (same strings as the send sites) so the combined
/// all-timed-out formation in search matches upstream AbortError mapping.
fn read_response_text(
    resp: reqwest::blocking::Response,
    timeout_msg: &str,
) -> Result<String, String> {
    resp.text().map_err(|e| transport_error_or(&e, timeout_msg))
}

/// Bound provider error-body excerpts echoed into error strings: max 200
/// chars, with api_key=/key= parameter values stripped case-insensitively
/// (defense against a provider echoing request params in an error page).
fn sanitize_error_excerpt(body: &str) -> String {
    let lowered = body.to_ascii_lowercase();
    let bytes = body.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let boundary = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'_'
                || bytes[i - 1] == b'-');
        let pat_len = if boundary {
            ["api_key=", "key="]
                .iter()
                .find_map(|pat| lowered[i..].starts_with(pat).then_some(pat.len()))
        } else {
            None
        };
        if let Some(plen) = pat_len {
            i += plen;
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b'&' | b'"'
                        | b'\''
                        | b','
                        | b';'
                        | b'<'
                        | b'>'
                        | b')'
                        | b']'
                        | b'}'
                        | b' '
                        | b'\t'
                        | b'\n'
                        | b'\r'
                        | b'/'
                )
            {
                i += 1;
            }
            continue;
        }
        let b = bytes[i];
        let ch_len = if b < 0x80 {
            1
        } else if b >= 0xF0 {
            4
        } else if b >= 0xE0 {
            3
        } else if b >= 0xC0 {
            2
        } else {
            1
        };
        let end = (i + ch_len).min(bytes.len());
        out.push_str(&body[i..end]);
        i = end;
    }
    out.chars().take(200).collect()
}

fn blocking_client(timeout_secs: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| transport_error(&e))
}

/// Create a fresh temp file with an unguessable uuid name opened
/// create_new (O_EXCL, never follows a pre-planted symlink); retries with a
/// new name on collision, bounded.
fn create_unique_temp(stem: &str) -> Option<(PathBuf, fs::File)> {
    create_unique_temp_inner(stem, None)
}

/// Same O_EXCL uuid temp creation with a trailing extension preserved
/// (`{stem}_{uuid}{ext}`), for callers (updater installer download) whose
/// file must keep its extension for OS association.
pub(crate) fn create_unique_temp_with_ext(stem: &str, ext: &str) -> Option<(PathBuf, fs::File)> {
    create_unique_temp_inner(stem, Some(ext))
}

fn create_unique_temp_inner(stem: &str, ext: Option<&str>) -> Option<(PathBuf, fs::File)> {
    for _ in 0..8 {
        let uuid = uuid::Uuid::new_v4();
        let name = match ext {
            Some(ext) => format!("{stem}_{uuid}{ext}"),
            None => format!("{stem}_{uuid}"),
        };
        let candidate = std::env::temp_dir().join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => return Some((candidate, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

fn store_path_from(app: &AppHandle) -> PathBuf {
    downloads_store_path(app).unwrap_or_else(|| PathBuf::from("downloads.json"))
}

// -- ZIP extraction (upstream extractFirstSubtitleFromZip) ---------------------

fn zip_basename(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

/// First entry (archive order) whose basename extension is srt/vtt/ass/ssa.
/// Entries over the 10MB decompressed cap, unreadable entries and
/// non-subtitle entries are skipped, mirroring the upstream scan-and-continue.
/// Returns (data, basename).
fn extract_first_subtitle_from_zip(buf: &[u8]) -> Option<(Vec<u8>, String)> {
    if let Some(found) = extract_subtitle_from_zip_bytes(buf) {
        return Some(found);
    }
    // Prefixed (self-extracting style) archives: retry from each
    // local-header signature (bounded), so a false signature inside junk
    // prefix bytes never aborts extraction of the real archive behind it.
    let mut start = 0usize;
    for _ in 0..16 {
        let Some(rel) = buf[start..]
            .windows(4)
            .position(|w| w == [0x50, 0x4b, 0x03, 0x04])
        else {
            break;
        };
        let offset = start + rel;
        if offset > 0 {
            if let Some(found) = extract_subtitle_from_zip_bytes(&buf[offset..]) {
                return Some(found);
            }
        }
        start = offset + 1;
    }
    None
}

fn extract_subtitle_from_zip_bytes(buf: &[u8]) -> Option<(Vec<u8>, String)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(buf)).ok()?;
    for i in 0..archive.len() {
        let result = {
            let mut file = match archive.by_index(i) {
                Ok(f) => f,
                Err(_) => continue,
            };
            if file.is_dir() {
                continue;
            }
            let raw_name = file.name().to_string();
            let base = zip_basename(&raw_name);
            let ext = base.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if !SUBTITLE_EXTS.contains(&ext.as_str()) {
                continue;
            }
            if file.size() > ZIP_MAX_OUTPUT_BYTES {
                continue;
            }
            let mut limited = (&mut file).take(ZIP_MAX_OUTPUT_BYTES + 1);
            let mut data = Vec::new();
            if limited.read_to_end(&mut data).is_err() {
                continue;
            }
            if data.len() as u64 > ZIP_MAX_OUTPUT_BYTES {
                continue;
            }
            (data, base)
        };
        return Some(result);
    }
    None
}

/// True when the payload starts with PK or carries a local-header signature
/// in the first 512 bytes (prefixed archives the upstream scanner accepts).
fn is_zip_payload(bytes: &[u8]) -> bool {
    if bytes.first() == Some(&0x50) && bytes.get(1) == Some(&0x4b) {
        return true;
    }
    let limit = bytes.len().min(512);
    bytes[..limit]
        .windows(4)
        .any(|w| w == [0x50, 0x4b, 0x03, 0x04])
}

// -- search-subtitles ------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchSubtitlesArgs {
    #[serde(alias = "tmdb_id")]
    pub tmdb_id: Option<Value>,
    #[serde(alias = "media_type")]
    pub media_type: Option<String>,
    pub season: Option<Value>,
    pub episode: Option<Value>,
    #[serde(alias = "language")]
    pub languages: Option<String>,
    #[serde(alias = "subdl_api_key")]
    pub subdl_api_key: Option<String>,
    #[serde(alias = "wyzie_api_key")]
    pub wyzie_api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubtitleSearchResult {
    pub file_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_url: Option<String>,
    pub file_name: String,
    pub language: String,
    pub release: String,
    pub uploader: String,
    pub download_count: u64,
    pub hearing_impaired: bool,
    pub ai_translated: bool,
    pub machine_translated: bool,
    pub ratings: u64,
    pub fps: Option<Value>,
    pub from_trusted: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub via_subdl: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub via_wyzie: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchSubtitlesResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<SubtitleSearchResult>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub via_subdl: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub via_wyzie: bool,
}

fn to_subdl_lang(lang: &str) -> String {
    lang.split('-').next().unwrap_or("").to_uppercase()
}

fn build_subdl_search_url(args: &SearchSubtitlesArgs, api_key: &str) -> String {
    let mut url =
        reqwest::Url::parse("https://api.subdl.com/api/v1/subtitles").expect("constant url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("api_key", api_key);
        q.append_pair("tmdb_id", &opt_value_string(&args.tmdb_id));
        q.append_pair(
            "type",
            if args.media_type.as_deref() == Some("tv") {
                "tv"
            } else {
                "movie"
            },
        );
        q.append_pair("subs_per_page", "30");
        if args.media_type.as_deref() == Some("tv") {
            if let Some(s) = &args.season {
                if !s.is_null() {
                    q.append_pair("season_number", &value_to_js_string(s));
                }
            }
            if let Some(e) = &args.episode {
                if !e.is_null() {
                    q.append_pair("episode_number", &value_to_js_string(e));
                }
            }
        }
        if let Some(lang) = args.languages.as_deref() {
            if !lang.is_empty() {
                q.append_pair("languages", &to_subdl_lang(lang));
            }
        }
    }
    url.to_string()
}

fn build_wyzie_search_url(args: &SearchSubtitlesArgs, wyzie_key: Option<&str>) -> String {
    let key = wyzie_key.filter(|k| !k.is_empty());
    let base = if key.is_some() {
        "https://sub.wyzie.io/search"
    } else {
        "https://subs.wyzie.ru/search"
    };
    let mut url = reqwest::Url::parse(base).expect("constant url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("id", &opt_value_string(&args.tmdb_id));
        q.append_pair("format", "srt");
        if let Some(lang) = args.languages.as_deref() {
            if !lang.is_empty() {
                q.append_pair("language", lang);
            }
        }
        if args.media_type.as_deref() == Some("tv") {
            if let Some(s) = &args.season {
                if !s.is_null() {
                    q.append_pair("season", &value_to_js_string(s));
                }
            }
            if let Some(e) = &args.episode {
                if !e.is_null() {
                    q.append_pair("episode", &value_to_js_string(e));
                }
            }
        }
        if let Some(k) = key {
            q.append_pair("key", k);
        }
    }
    url.to_string()
}

fn map_subdl_results(data: &Value) -> Result<Vec<SubtitleSearchResult>, String> {
    let status_ok = data.get("status").map(js_truthy).unwrap_or(false);
    if !status_ok {
        return Err("SubDL returned no results".to_string());
    }
    let arr = data
        .get("subtitles")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let results: Vec<SubtitleSearchResult> = arr
        .iter()
        .map(|s| {
            let sd_id = s.get("sd_id").map(value_to_js_string).unwrap_or_default();
            let url = get_str(s, "url");
            SubtitleSearchResult {
                file_id: format!("subdl_{}_{}", sd_id, encode_uri_component(&url)),
                direct_url: None,
                file_name: first_nonempty_str(s, &["name", "release_name"]),
                language: get_str(s, "lang").to_lowercase(),
                release: first_nonempty_str(s, &["release_name", "name"]),
                uploader: {
                    let a = get_str(s, "author");
                    if a.is_empty() { "SubDL".to_string() } else { a }
                },
                download_count: s.get("downloads").map(js_count).unwrap_or(0),
                hearing_impaired: s.get("hi").map(js_truthy).unwrap_or(false),
                ai_translated: false,
                machine_translated: false,
                ratings: 0,
                fps: Some(Value::Null),
                from_trusted: false,
                via_subdl: true,
                via_wyzie: false,
                original_source: None,
            }
        })
        .collect();
    if results.is_empty() {
        return Err("SubDL: no results".to_string());
    }
    Ok(results)
}

fn map_wyzie_results(data: &Value) -> Result<Vec<SubtitleSearchResult>, String> {
    let arr = data.as_array().cloned().unwrap_or_default();
    let filtered: Vec<&Value> = arr
        .iter()
        .filter(|r| !get_str(r, "url").is_empty())
        .collect();
    let results: Vec<SubtitleSearchResult> = filtered
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let raw_url = get_str(r, "url");
            let full_url = if raw_url.starts_with("http") {
                raw_url.clone()
            } else if raw_url.starts_with('/') {
                format!("https://subs.wyzie.ru{raw_url}")
            } else {
                format!("https://subs.wyzie.ru/{raw_url}")
            };
            let display_name = first_nonempty_str(
                r,
                &[
                    "display_name",
                    "name",
                    "release_name",
                    "title",
                    "SubFileName",
                    "fileName",
                ],
            );
            let lang_upper = get_str(r, "language").to_uppercase();
            let hi_tag = if r.get("isHearingImpaired").map(js_truthy).unwrap_or(false) {
                " [HI]"
            } else {
                ""
            };
            let ai_tag = if r.get("isAiTranslated").map(js_truthy).unwrap_or(false) {
                " [AI]"
            } else {
                ""
            };
            let source = get_str(r, "source");
            let src_tag = if source.is_empty() {
                String::new()
            } else {
                format!(" \u{b7} {source}")
            };
            let fallback = format!("{lang_upper} subtitle{hi_tag}{ai_tag}{src_tag} #{}", i + 1);
            let file_name = if display_name.is_empty() {
                fallback.clone()
            } else {
                display_name.clone()
            };
            SubtitleSearchResult {
                file_id: format!("wyzie_{}_{}", i, encode_uri_component(&full_url)),
                direct_url: Some(full_url),
                file_name,
                language: get_str(r, "language"),
                release: if display_name.is_empty() {
                    fallback
                } else {
                    display_name
                },
                uploader: "Wyzie".to_string(),
                download_count: 0,
                hearing_impaired: r.get("isHearingImpaired").map(js_truthy).unwrap_or(false),
                ai_translated: r.get("isAiTranslated").map(js_truthy).unwrap_or(false),
                machine_translated: false,
                ratings: 0,
                fps: Some(Value::Null),
                from_trusted: false,
                via_subdl: false,
                via_wyzie: true,
                original_source: Some(source),
            }
        })
        .collect();
    if results.is_empty() {
        return Err("Wyzie: no results".to_string());
    }
    Ok(results)
}

fn search_subdl(
    args: &SearchSubtitlesArgs,
    api_key: &str,
) -> Result<Vec<SubtitleSearchResult>, String> {
    let url = build_subdl_search_url(args, api_key);
    let client = blocking_client(SEARCH_TIMEOUT_SECS)?;
    let resp = client
        .get(&url)
        .header("User-Agent", "Streambert")
        .send()
        .map_err(|e| {
            transport_error_or(&e, "SubDL timed out, server may be temporarily unavailable")
        })?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().unwrap_or_default();
        return Err(format!(
            "SubDL error {status}: {}",
            sanitize_error_excerpt(&text)
        ));
    }
    let text = read_response_text(
        resp,
        "SubDL timed out, server may be temporarily unavailable",
    )?;
    let data: Value =
        serde_json::from_str(&text).map_err(|_| "SubDL invalid response".to_string())?;
    map_subdl_results(&data)
}

/// Second element of the error is the upstream wyzie_auth_error flag; the
/// upstream final failure object drops it, and so does search_subtitles.
fn search_wyzie(
    args: &SearchSubtitlesArgs,
    wyzie_key: Option<&str>,
) -> Result<Vec<SubtitleSearchResult>, (String, bool)> {
    let url = build_wyzie_search_url(args, wyzie_key);
    let client = blocking_client(SEARCH_TIMEOUT_SECS).map_err(|e| (e, false))?;
    let resp = client.get(&url).send().map_err(|e| {
        (
            transport_error_or(
                &e,
                "Subtitle service timed out, it may be temporarily down. Try adding a free SubDL API key in Settings for reliable results.",
            ),
            false,
        )
    })?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        return Err((format!("Wyzie API key invalid or expired ({status})"), true));
    }
    if !resp.status().is_success() {
        return Err((format!("Wyzie error {status}"), false));
    }
    let text = read_response_text(
        resp,
        "Subtitle service timed out, it may be temporarily down. Try adding a free SubDL API key in Settings for reliable results.",
    )
    .map_err(|e| (e, false))?;
    let data: Value =
        serde_json::from_str(&text).map_err(|_| ("Wyzie invalid response".to_string(), false))?;
    map_wyzie_results(&data).map_err(|e| (e, false))
}

fn resolve_key(arg: Option<&String>, keychain_key: &str) -> Option<String> {
    if let Some(s) = arg {
        if !s.is_empty() {
            return Some(s.clone());
        }
    }
    crate::commands::secrets::get_secret(keychain_key)
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
}

/// Sequential provider orchestration (upstream): SubDL first when a key
/// resolves, success short-circuits; else Wyzie; errors combine as upstream.
/// Fetchers are injectable so orchestration is testable without network.
fn search_with_providers<F1, F2>(
    subdl_key: Option<String>,
    wyzie_key: Option<String>,
    fetch_subdl: F1,
    fetch_wyzie: F2,
) -> SearchSubtitlesResult
where
    F1: FnOnce(&str) -> Result<Vec<SubtitleSearchResult>, String>,
    F2: FnOnce(Option<&str>) -> Result<Vec<SubtitleSearchResult>, (String, bool)>,
{
    let mut errors: Vec<String> = Vec::new();
    if let Some(key) = &subdl_key {
        match fetch_subdl(key) {
            Ok(results) => {
                return SearchSubtitlesResult {
                    ok: true,
                    error: None,
                    results: Some(results),
                    via_subdl: true,
                    via_wyzie: false,
                };
            }
            Err(e) => errors.push(e),
        }
    }
    match fetch_wyzie(wyzie_key.as_deref()) {
        Ok(results) => SearchSubtitlesResult {
            ok: true,
            error: None,
            results: Some(results),
            via_subdl: false,
            via_wyzie: true,
        },
        Err((e, _auth)) => {
            errors.push(e);
            let all_timed_out =
                !errors.is_empty() && errors.iter().all(|e| e.contains("timed out"));
            let error = if all_timed_out {
                "Subtitle service timed out, it may be temporarily down. Add a free SubDL API key in Settings for reliable results.".to_string()
            } else if !errors.is_empty() {
                errors.join(" \u{b7} ")
            } else {
                "No subtitles found. Try a different language or add a SubDL API key in Settings."
                    .to_string()
            };
            SearchSubtitlesResult {
                ok: false,
                error: Some(error),
                results: None,
                via_subdl: false,
                via_wyzie: false,
            }
        }
    }
}

fn search_subtitles_inner(args: SearchSubtitlesArgs) -> SearchSubtitlesResult {
    let subdl_key = resolve_key(args.subdl_api_key.as_ref(), "subdlKey");
    let wyzie_key = resolve_key(args.wyzie_api_key.as_ref(), "wyzieKey");
    search_with_providers(
        subdl_key,
        wyzie_key,
        |key| search_subdl(&args, key),
        |k| search_wyzie(&args, k),
    )
}

#[tauri::command]
pub async fn search_subtitles(args: SearchSubtitlesArgs) -> SearchSubtitlesResult {
    match tauri::async_runtime::spawn_blocking(move || search_subtitles_inner(args)).await {
        Ok(r) => r,
        Err(_) => SearchSubtitlesResult {
            ok: false,
            error: Some("subtitle search failed".to_string()),
            results: None,
            via_subdl: false,
            via_wyzie: false,
        },
    }
}

// -- get-subtitle-url --------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct GetSubtitleUrlArgs {
    #[serde(alias = "fileId")]
    pub file_id: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GetSubtitleUrlResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub via_subdl: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub via_wyzie: bool,
}

impl GetSubtitleUrlResult {
    fn err(message: String) -> Self {
        Self {
            ok: false,
            error: Some(message),
            url: None,
            file_name: None,
            remaining: None,
            reset_time: None,
            via_subdl: false,
            via_wyzie: false,
        }
    }
}

/// Upstream: split on underscore and decodeURIComponent(slice(2).join("_")).
fn decode_prefixed_id(file_id: &str, prefix: &str) -> String {
    let Some(rest) = file_id.strip_prefix(prefix) else {
        return String::new();
    };
    match rest.find('_') {
        Some(idx) => percent_decode(&rest[idx + 1..]),
        None => String::new(),
    }
}

fn get_subtitle_url_inner(file_id: &str) -> GetSubtitleUrlResult {
    get_subtitle_url_inner_with_base(file_id, "https://dl.subdl.com")
}

fn get_subtitle_url_inner_with_base(file_id: &str, subdl_base: &str) -> GetSubtitleUrlResult {
    if file_id.starts_with("subdl_") {
        let subdl_path = decode_prefixed_id(file_id, "subdl_");
        let download_url = format!("{}{subdl_path}", subdl_base.trim_end_matches('/'));
        let client = match blocking_client(DOWNLOAD_TIMEOUT_SECS) {
            Ok(c) => c,
            Err(e) => return GetSubtitleUrlResult::err(e),
        };
        let resp = match client
            .get(&download_url)
            .header("User-Agent", "Streambert")
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                return GetSubtitleUrlResult::err(transport_error_or(
                    &e,
                    "SubDL timed out, server may be temporarily unavailable",
                ));
            }
        };
        if !resp.status().is_success() {
            return GetSubtitleUrlResult::err(format!(
                "SubDL download error {}",
                resp.status().as_u16()
            ));
        }
        let bytes = match resp.bytes() {
            Ok(b) => b.to_vec(),
            Err(e) => {
                return GetSubtitleUrlResult::err(transport_error_or(
                    &e,
                    "SubDL timed out, server may be temporarily unavailable",
                ));
            }
        };
        let Some((data, name)) = extract_first_subtitle_from_zip(&bytes) else {
            return GetSubtitleUrlResult::err("No subtitle file found in SubDL ZIP".to_string());
        };
        let safe_name = zip_basename(&name);
        let Some((tmp_path, mut tmp_file)) =
            create_unique_temp(&format!("streambert_sub_{safe_name}"))
        else {
            return GetSubtitleUrlResult::err(
                "failed to create temporary subtitle file".to_string(),
            );
        };
        if tmp_file.write_all(&data).is_err() {
            let _ = fs::remove_file(&tmp_path);
            return GetSubtitleUrlResult::err(
                "failed to write temporary subtitle file".to_string(),
            );
        }
        drop(tmp_file);
        let cleanup_path = tmp_path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(TEMP_SUB_TTL_SECS));
            let _ = fs::remove_file(cleanup_path);
        });
        return GetSubtitleUrlResult {
            ok: true,
            error: None,
            url: Some(format!("file://{}", tmp_path.display())),
            file_name: Some(name),
            remaining: Some(Value::Null),
            reset_time: Some(Value::Null),
            via_subdl: true,
            via_wyzie: false,
        };
    }
    if file_id.starts_with("wyzie_") {
        let url = decode_prefixed_id(file_id, "wyzie_");
        return GetSubtitleUrlResult {
            ok: true,
            error: None,
            url: Some(url),
            file_name: Some(String::new()),
            remaining: Some(Value::Null),
            reset_time: Some(Value::Null),
            via_subdl: false,
            via_wyzie: true,
        };
    }
    GetSubtitleUrlResult::err("Unknown subtitle source".to_string())
}

#[tauri::command]
pub async fn get_subtitle_url(args: GetSubtitleUrlArgs) -> GetSubtitleUrlResult {
    let file_id = opt_value_string(&args.file_id);
    match tauri::async_runtime::spawn_blocking(move || get_subtitle_url_inner(&file_id)).await {
        Ok(r) => r,
        Err(_) => GetSubtitleUrlResult::err("subtitle request failed".to_string()),
    }
}

// -- download-subtitles-for-file -----------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SelectedSubtitle {
    #[serde(alias = "fileId")]
    pub file_id: Option<Value>,
    #[serde(alias = "directUrl")]
    pub direct_url: Option<String>,
    pub url: Option<String>,
    pub language: Option<String>,
    pub lang: Option<String>,
    pub label: Option<String>,
    pub release: Option<String>,
    #[serde(alias = "fileName")]
    pub file_name: Option<String>,
    pub name: Option<String>,
    #[serde(alias = "viaSubdl")]
    pub via_subdl: Option<bool>,
    #[serde(alias = "viaWyzie")]
    pub via_wyzie: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DownloadSubtitlesForFileArgs {
    #[serde(alias = "filePath")]
    pub file_path: Option<String>,
    #[serde(alias = "selectedSubs")]
    pub selected_subs: Vec<SelectedSubtitle>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadedSubtitle {
    pub lang: String,
    pub path: String,
    pub file_id: Value,
    pub release: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadSubtitlesResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(rename = "subtitlePaths", skip_serializing_if = "Option::is_none")]
    pub subtitle_paths: Option<Vec<DownloadedSubtitle>>,
}

fn resolve_lexical(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
        }
    }
    out
}

fn js_base_no_ext(file_name: &str) -> String {
    match file_name.rfind('.') {
        Some(0) | None => file_name.to_string(),
        Some(idx) => file_name[..idx].to_string(),
    }
}

fn subtitle_lang_code(sub: &SelectedSubtitle) -> String {
    let raw = sub
        .language
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| sub.lang.as_deref().filter(|s| !s.is_empty()))
        .unwrap_or("unknown");
    subtitle_safe_lang(raw)
}

fn file_is_known(state: &DownloadsState, canon_file: &Path) -> bool {
    if state.known_download_files().iter().any(|f| f == canon_file) {
        return true;
    }
    state
        .known_download_roots()
        .iter()
        .any(|r| canon_file.starts_with(r))
}

/// Resolve a fetched payload to (bytes, ext). SubDL payloads are always
/// zip-assumed (upstream tries extraction unconditionally): extract the
/// first subtitle entry or skip this subtitle entirely — never raw-write.
/// Other sources extract when the payload is zip-signed (PK at offset 0 or
/// a local-header signature in the first 512 bytes), else write raw with
/// the URL-derived extension (allowlist, else srt). None = skip.
fn payload_to_subtitle(
    bytes: &[u8],
    is_subdl: bool,
    source_url: &str,
) -> Option<(Vec<u8>, String)> {
    if is_subdl || is_zip_payload(bytes) {
        let (data, name) = extract_first_subtitle_from_zip(bytes)?;
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if !SUBTITLE_EXTS.contains(&ext.as_str()) {
            return None;
        }
        return Some((data, ext));
    }
    let url_no_query = source_url.split('?').next().unwrap_or("");
    let url_ext = url_no_query
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = if SUBTITLE_EXTS.contains(&url_ext.as_str()) {
        url_ext
    } else {
        "srt".to_string()
    };
    Some((bytes.to_vec(), ext))
}

fn download_subtitles_for_file_inner(
    state: &DownloadsState,
    store_path: &Path,
    args: &DownloadSubtitlesForFileArgs,
) -> DownloadSubtitlesResult {
    let fail = |message: &str| DownloadSubtitlesResult {
        ok: false,
        error: Some(message.to_string()),
        subtitle_paths: None,
    };

    let file_path_str = args.file_path.clone().unwrap_or_default();
    let target = Path::new(&file_path_str);
    let meta = match fs::metadata(target) {
        Ok(m) => m,
        Err(_) => return fail("Target file does not exist"),
    };
    if !meta.is_file() {
        return fail("Target path is not a file");
    }
    let canon_target = canonicalize_path(target);
    if !file_is_known(state, &canon_target) {
        return fail("File is not in a known download directory");
    }

    let resolved = resolve_lexical(target);
    let dir = resolved
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/"));
    let base_name = js_base_no_ext(
        &resolved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let video_base = dir.join(&base_name).to_string_lossy().into_owned();

    let mut lang_counter: HashMap<String, usize> = HashMap::new();
    let mut results: Vec<DownloadedSubtitle> = Vec::new();

    for sub in args.selected_subs.iter() {
        let lang_code = subtitle_lang_code(sub);
        let file_id_str = opt_value_string(&sub.file_id);

        // Resolve the fetch source exactly like the upstream handler, plus an
        // explicit url field when present.
        let is_subdl = file_id_str.starts_with("subdl_");
        let fetch_url: Option<String> = if is_subdl {
            Some(format!(
                "https://dl.subdl.com{}",
                decode_prefixed_id(&file_id_str, "subdl_")
            ))
        } else if let Some(d) = sub.direct_url.as_deref().filter(|s| !s.is_empty()) {
            Some(d.to_string())
        } else if file_id_str.starts_with("wyzie_") {
            Some(decode_prefixed_id(&file_id_str, "wyzie_"))
        } else if let Some(u) = sub.url.as_deref().filter(|s| !s.is_empty()) {
            Some(u.to_string())
        } else {
            None
        };
        let Some(fetch_url) = fetch_url else {
            continue;
        };

        // Scheme gate: renderer-supplied URLs must be http(s). The shared
        // helper's file: copy support exists only for downloads.rs's
        // internal completion path (backend-captured subtitles) and must
        // never be reachable from here, or a compromised renderer could
        // copy arbitrary local files into known download dirs.
        let scheme_ok = reqwest::Url::parse(&fetch_url)
            .map(|u| matches!(u.scheme(), "http" | "https"))
            .unwrap_or(false);
        if !scheme_ok {
            continue;
        }

        // Download through the shared subtitle helper's handle variant
        // (20s, exactly-200, redirect-following) into a staging file
        // created O_EXCL above: the created handle is the written handle,
        // never reopened by path. The payload is then zip-inspected
        // before naming the destination.
        let Some((tmp_path, mut tmp_file)) = create_unique_temp("streambert_subdl") else {
            continue;
        };
        if !download_subtitle_file_to_handle(&fetch_url, &mut tmp_file) {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path);
            continue;
        }
        drop(tmp_file);
        let bytes = match fs::read(&tmp_path) {
            Ok(b) => b,
            Err(_) => {
                let _ = fs::remove_file(&tmp_path);
                continue;
            }
        };
        let _ = fs::remove_file(&tmp_path);

        let Some((payload, ext)) = payload_to_subtitle(&bytes, is_subdl, &fetch_url) else {
            continue;
        };

        let dest = subtitle_dest_path(&video_base, &lang_code, &ext, &mut lang_counter);
        if fs::write(&dest, &payload).is_err() {
            continue;
        }

        let file_id_out = match &sub.file_id {
            Some(v) if js_truthy(v) => v.clone(),
            _ => Value::Null,
        };
        let release_out = sub
            .release
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| sub.file_name.as_deref().filter(|s| !s.is_empty()))
            .map(|s| s.to_string());
        results.push(DownloadedSubtitle {
            lang: lang_code,
            path: dest,
            file_id: file_id_out,
            release: release_out,
            source: if sub.via_subdl.unwrap_or(false) {
                "subdl".to_string()
            } else {
                "wyzie".to_string()
            },
        });
    }

    if !results.is_empty() {
        let registry_entries: Vec<SubtitlePathEntry> = results
            .iter()
            .map(|r| SubtitlePathEntry {
                lang: r.lang.clone(),
                path: r.path.clone(),
                file_id: if r.file_id.is_null() {
                    None
                } else {
                    Some(r.file_id.clone())
                },
                source: Some(r.source.clone()),
                release: r.release.clone(),
            })
            .collect();
        register_subtitle_paths(
            state,
            store_path,
            &resolved.to_string_lossy(),
            registry_entries,
        );
    }

    DownloadSubtitlesResult {
        ok: true,
        error: None,
        subtitle_paths: Some(results),
    }
}

#[tauri::command]
pub async fn download_subtitles_for_file(
    state: State<'_, DownloadsState>,
    app: AppHandle,
    args: DownloadSubtitlesForFileArgs,
) -> Result<DownloadSubtitlesResult, String> {
    // Result wrapper is required by Tauri for async commands taking State;
    // both branches still resolve with the upstream {ok, ...} object shape.
    let store = store_path_from(&app);
    let inner_arc = state.inner.clone();
    Ok(
        match tauri::async_runtime::spawn_blocking(move || {
            let st = DownloadsState { inner: inner_arc };
            download_subtitles_for_file_inner(&st, &store, &args)
        })
        .await
        {
            Ok(r) => r,
            Err(_) => DownloadSubtitlesResult {
                ok: false,
                error: Some("subtitle download failed".to_string()),
                subtitle_paths: None,
            },
        },
    )
}

// -- delete-subtitle-file ------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DeleteSubtitleFileArgs {
    #[serde(alias = "downloadId")]
    pub download_id: Option<String>,
    #[serde(alias = "subtitlePath")]
    pub subtitle_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeleteSubtitleResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A missing subtitle file may still be pruned when its path is a
/// registered subtitlePath (canonical compare, existence not required) or
/// its canonical parent sits in a known root. Existing files outside the
/// known roots remain rejected.
fn missing_file_prune_allowed(state: &DownloadsState, canon: &Path) -> bool {
    {
        let inner = lock_inner(&state.inner);
        for entry in &inner.downloads {
            for sp in &entry.subtitle_paths {
                if !sp.path.is_empty() && canonicalize_path(Path::new(&sp.path)) == *canon {
                    return true;
                }
            }
        }
    }
    if let Some(parent) = canon.parent() {
        if state
            .known_download_roots()
            .iter()
            .any(|r| parent.starts_with(r))
        {
            return true;
        }
    }
    false
}

fn delete_subtitle_file_inner(
    state: &DownloadsState,
    store_path: &Path,
    args: &DeleteSubtitleFileArgs,
) -> Result<DeleteSubtitleResult, String> {
    let subtitle_path = args.subtitle_path.as_deref().unwrap_or("");
    if !subtitle_path.is_empty() {
        let canon = canonicalize_path(Path::new(subtitle_path));
        let target = Path::new(subtitle_path);
        if file_is_known(state, &canon) {
            if target.exists() {
                if let Err(e) = fs::remove_file(target) {
                    return Ok(DeleteSubtitleResult {
                        ok: false,
                        error: Some(e.to_string()),
                    });
                }
            }
        } else if !target.exists() && missing_file_prune_allowed(state, &canon) {
            // Already-deleted exact/registered subtitle: prune-only path
            // below (registry cleanup + save), no file to unlink.
        } else {
            return Err("subtitle path is outside the known download folders".to_string());
        }
    }
    if let Some(id) = args.download_id.as_deref() {
        if !id.is_empty() {
            prune_subtitle_path(state, store_path, id, subtitle_path);
        }
    }
    Ok(DeleteSubtitleResult {
        ok: true,
        error: None,
    })
}

#[tauri::command]
pub fn delete_subtitle_file(
    state: State<'_, DownloadsState>,
    app: AppHandle,
    args: DeleteSubtitleFileArgs,
) -> Result<DeleteSubtitleResult, String> {
    let store = store_path_from(&app);
    delete_subtitle_file_inner(&state, &store, &args)
}

// -- prune-subtitle-paths (upstream subtitles.js:487) -----------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PruneSubtitlePathsArgs {
    #[serde(alias = "downloadId")]
    pub download_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PruneSubtitlePathsResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(rename = "subtitlePaths")]
    pub subtitle_paths: Vec<SubtitlePathEntry>,
}

fn prune_subtitle_paths_inner(
    state: &DownloadsState,
    store_path: &Path,
    download_id: &str,
) -> PruneSubtitlePathsResult {
    let mut inner = lock_inner(&state.inner);
    let Some(idx) = inner.downloads.iter().position(|d| d.id == download_id) else {
        return PruneSubtitlePathsResult {
            ok: true,
            error: None,
            subtitle_paths: Vec::new(),
        };
    };
    let before = inner.downloads[idx].subtitle_paths.clone();
    let after: Vec<SubtitlePathEntry> = before
        .iter()
        .filter(|sp| !sp.path.is_empty() && Path::new(&sp.path).exists())
        .cloned()
        .collect();
    if after.len() != before.len() {
        inner.downloads[idx].subtitle_paths = after.clone();
        save_store_locked(&inner, store_path);
    }
    PruneSubtitlePathsResult {
        ok: true,
        error: None,
        subtitle_paths: after,
    }
}

#[tauri::command]
pub fn prune_subtitle_paths(
    state: State<'_, DownloadsState>,
    app: AppHandle,
    args: PruneSubtitlePathsArgs,
) -> PruneSubtitlePathsResult {
    let store = store_path_from(&app);
    prune_subtitle_paths_inner(&state, &store, args.download_id.as_deref().unwrap_or(""))
}

// -- wyzie-validate-key ---------------------------------------------------------------
// Upstream ships no ipcMain handler for wyzie-validate-key (only the preload
// bridge and WyzieKeyModal consuming { ok, error }). This probe reconstructs
// the upstream Wyzie auth semantics from searchWyzie: GET the keyed search
// endpoint; 200 means the key was accepted, 401/403 means invalid/expired.

#[derive(Debug, Clone, Serialize)]
pub struct WyzieValidateResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn build_wyzie_validate_url(key: &str) -> String {
    let mut url = reqwest::Url::parse("https://sub.wyzie.io/search").expect("constant url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("id", "1");
        q.append_pair("format", "srt");
        q.append_pair("key", key);
    }
    url.to_string()
}

fn wyzie_validate_status(status: u16) -> WyzieValidateResult {
    if status == 200 {
        WyzieValidateResult {
            ok: true,
            error: None,
        }
    } else if status == 401 || status == 403 {
        WyzieValidateResult {
            ok: false,
            error: Some(format!("Wyzie API key invalid or expired ({status})")),
        }
    } else {
        WyzieValidateResult {
            ok: false,
            error: Some(format!("Wyzie error {status}")),
        }
    }
}

fn wyzie_validate_key_inner(key: String) -> WyzieValidateResult {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return WyzieValidateResult {
            ok: false,
            error: Some("Invalid key, please try again.".to_string()),
        };
    }
    let client = match blocking_client(SEARCH_TIMEOUT_SECS) {
        Ok(c) => c,
        Err(e) => {
            return WyzieValidateResult {
                ok: false,
                error: Some(e),
            };
        }
    };
    match client.get(build_wyzie_validate_url(trimmed)).send() {
        Ok(resp) => wyzie_validate_status(resp.status().as_u16()),
        Err(e) => WyzieValidateResult {
            ok: false,
            error: Some(transport_error_or(
                &e,
                "Wyzie timed out, server may be temporarily unavailable",
            )),
        },
    }
}

#[tauri::command]
pub async fn wyzie_validate_key(key: String) -> WyzieValidateResult {
    match tauri::async_runtime::spawn_blocking(move || wyzie_validate_key_inner(key)).await {
        Ok(r) => r,
        Err(_) => WyzieValidateResult {
            ok: false,
            error: Some("Wyzie validation failed".to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "streambert-subtitle-tests-{name}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn make_zip(entries: &[(&str, &[u8], zip::CompressionMethod)]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        for (name, data, method) in entries {
            let options = zip::write::SimpleFileOptions::default().compression_method(*method);
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn zip_extracts_first_subtitle_stored_and_deflated() {
        let stored = make_zip(&[
            ("notes.txt", b"hello", zip::CompressionMethod::Stored),
            (
                "movie.en.srt",
                b"1\r\nhello",
                zip::CompressionMethod::Stored,
            ),
            ("later.vtt", b"later", zip::CompressionMethod::Stored),
        ]);
        let (data, name) = extract_first_subtitle_from_zip(&stored).unwrap();
        assert_eq!(name, "movie.en.srt");
        assert_eq!(data, b"1\r\nhello");

        let deflated = make_zip(&[("a.ass", b"deflated-body", zip::CompressionMethod::Deflated)]);
        let (data, name) = extract_first_subtitle_from_zip(&deflated).unwrap();
        assert_eq!(name, "a.ass");
        assert_eq!(data, b"deflated-body");
    }

    #[test]
    fn zip_skips_disallowed_and_oversize_then_takes_next_match() {
        let big = vec![b'x'; (ZIP_MAX_OUTPUT_BYTES + 1) as usize];
        let zip_bytes = make_zip(&[
            ("evil.exe", b"MZ", zip::CompressionMethod::Stored),
            ("huge.srt", &big, zip::CompressionMethod::Stored),
            ("ok.vtt", b"vtt-body", zip::CompressionMethod::Deflated),
        ]);
        let (data, name) = extract_first_subtitle_from_zip(&zip_bytes).unwrap();
        assert_eq!(name, "ok.vtt");
        assert_eq!(data, b"vtt-body");
    }

    #[test]
    fn zip_basename_sanitizes_traversal_and_rejects_non_zips() {
        let zip_bytes = make_zip(&[("../evil.srt", b"evil-body", zip::CompressionMethod::Stored)]);
        let (data, name) = extract_first_subtitle_from_zip(&zip_bytes).unwrap();
        assert_eq!(name, "evil.srt");
        assert_eq!(data, b"evil-body");
        assert_eq!(zip_basename("a/b\\c.ssa"), "c.ssa");
        assert!(extract_first_subtitle_from_zip(b"not a zip at all").is_none());
        let no_subs = make_zip(&[("readme.txt", b"hi", zip::CompressionMethod::Stored)]);
        assert!(extract_first_subtitle_from_zip(&no_subs).is_none());
    }

    #[test]
    fn subdl_mapping_matches_upstream_fields() {
        let data = json!({
            "status": true,
            "subtitles": [
                {
                    "sd_id": 123,
                    "url": "/sub/en/movie.zip",
                    "name": "Movie EN",
                    "release_name": "Movie.2024",
                    "lang": "EN",
                    "author": "bob",
                    "downloads": 42,
                    "hi": true
                },
                {"sd_id": 124, "url": "/x.zip", "lang": "de"}
            ]
        });
        let results = map_subdl_results(&data).unwrap();
        assert_eq!(results.len(), 2);
        let r = &results[0];
        assert_eq!(r.file_id, "subdl_123_%2Fsub%2Fen%2Fmovie.zip");
        assert_eq!(r.file_name, "Movie EN");
        assert_eq!(r.language, "en");
        assert_eq!(r.release, "Movie.2024");
        assert_eq!(r.uploader, "bob");
        assert_eq!(r.download_count, 42);
        assert!(r.hearing_impaired);
        assert!(!r.ai_translated && !r.machine_translated && !r.from_trusted);
        assert!(r.via_subdl && !r.via_wyzie);
        assert_eq!(r.fps, Some(Value::Null));
        assert_eq!(r.ratings, 0);
        let encoded = serde_json::to_string(r).unwrap();
        assert!(encoded.contains("\"via_subdl\":true"), "{encoded}");
        assert!(!encoded.contains("via_wyzie"), "{encoded}");
        assert!(!encoded.contains("direct_url"), "{encoded}");

        let r2 = &results[1];
        assert_eq!(r2.uploader, "SubDL");
        assert_eq!(r2.file_name, "");
        assert_eq!(r2.release, "");
        assert_eq!(r2.download_count, 0);

        assert_eq!(
            map_subdl_results(&json!({"status": false})).unwrap_err(),
            "SubDL returned no results"
        );
        assert_eq!(
            map_subdl_results(&json!({"status": true, "subtitles": []})).unwrap_err(),
            "SubDL: no results"
        );
    }

    #[test]
    fn wyzie_mapping_matches_upstream_fields() {
        let data = json!([
            {
                "url": "https://example.com/a.srt",
                "language": "en",
                "isHearingImpaired": true,
                "source": "OpenSubtitles"
            },
            {"url": "/relative/b.srt", "isAiTranslated": true},
            {"name": "NoUrl"},
            {
                "url": "rel/c.srt",
                "display_name": "Nice Name",
                "language": "es"
            }
        ]);
        let results = map_wyzie_results(&data).unwrap();
        assert_eq!(results.len(), 3);
        let r0 = &results[0];
        assert_eq!(r0.direct_url.as_deref(), Some("https://example.com/a.srt"));
        assert_eq!(r0.file_id, "wyzie_0_https%3A%2F%2Fexample.com%2Fa.srt");
        assert_eq!(r0.file_name, "EN subtitle [HI] \u{b7} OpenSubtitles #1");
        assert_eq!(r0.release, r0.file_name);
        assert!(r0.hearing_impaired && !r0.ai_translated);
        assert!(r0.via_wyzie && !r0.via_subdl);
        assert_eq!(r0.uploader, "Wyzie");
        assert_eq!(r0.original_source.as_deref(), Some("OpenSubtitles"));

        let r1 = &results[1];
        assert_eq!(
            r1.direct_url.as_deref(),
            Some("https://subs.wyzie.ru/relative/b.srt")
        );
        assert_eq!(r1.file_name, " subtitle [AI] #2");
        assert!(r1.ai_translated);
        assert_eq!(r1.original_source.as_deref(), Some(""));

        let r2 = &results[2];
        assert_eq!(
            r2.direct_url.as_deref(),
            Some("https://subs.wyzie.ru/rel/c.srt")
        );
        assert_eq!(
            r2.file_id,
            format!(
                "wyzie_2_{}",
                encode_uri_component("https://subs.wyzie.ru/rel/c.srt")
            )
        );
        assert_eq!(r2.file_name, "Nice Name");
        assert_eq!(r2.language, "es");

        assert_eq!(
            map_wyzie_results(&json!([])).unwrap_err(),
            "Wyzie: no results"
        );
    }

    fn query_pairs(url: &str) -> std::collections::HashMap<String, String> {
        let parsed = reqwest::Url::parse(url).unwrap();
        parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    #[test]
    fn search_url_builders_match_upstream_params() {
        let tv_args = SearchSubtitlesArgs {
            tmdb_id: Some(json!(550)),
            media_type: Some("tv".to_string()),
            season: Some(json!(2)),
            episode: Some(json!(5)),
            languages: Some("zh-CN".to_string()),
            ..Default::default()
        };
        let subdl_url = build_subdl_search_url(&tv_args, "KEY");
        assert!(
            subdl_url.starts_with("https://api.subdl.com/api/v1/subtitles?"),
            "{subdl_url}"
        );
        let q = query_pairs(&subdl_url);
        assert_eq!(q.get("api_key").map(|s| s.as_str()), Some("KEY"));
        assert_eq!(q.get("tmdb_id").map(|s| s.as_str()), Some("550"));
        assert_eq!(q.get("type").map(|s| s.as_str()), Some("tv"));
        assert_eq!(q.get("subs_per_page").map(|s| s.as_str()), Some("30"));
        assert_eq!(q.get("season_number").map(|s| s.as_str()), Some("2"));
        assert_eq!(q.get("episode_number").map(|s| s.as_str()), Some("5"));
        assert_eq!(q.get("languages").map(|s| s.as_str()), Some("ZH"));

        let wyzie_url = build_wyzie_search_url(&tv_args, Some("WKEY"));
        assert!(
            wyzie_url.starts_with("https://sub.wyzie.io/search?"),
            "{wyzie_url}"
        );
        let q = query_pairs(&wyzie_url);
        assert_eq!(q.get("id").map(|s| s.as_str()), Some("550"));
        assert_eq!(q.get("format").map(|s| s.as_str()), Some("srt"));
        assert_eq!(q.get("language").map(|s| s.as_str()), Some("zh-CN"));
        assert_eq!(q.get("season").map(|s| s.as_str()), Some("2"));
        assert_eq!(q.get("episode").map(|s| s.as_str()), Some("5"));
        assert_eq!(q.get("key").map(|s| s.as_str()), Some("WKEY"));

        let free_url = build_wyzie_search_url(&tv_args, None);
        assert!(
            free_url.starts_with("https://subs.wyzie.ru/search?"),
            "{free_url}"
        );
        assert!(!query_pairs(&free_url).contains_key("key"));

        let mut movie_args = SearchSubtitlesArgs {
            season: Some(json!(2)),
            episode: Some(json!(5)),
            languages: Some(String::new()),
            ..tv_args.clone()
        };
        movie_args.media_type = Some("movie".to_string());
        let q = query_pairs(&build_subdl_search_url(&movie_args, "KEY"));
        assert_eq!(q.get("type").map(|s| s.as_str()), Some("movie"));
        assert!(!q.contains_key("season_number"));
        assert!(!q.contains_key("episode_number"));
        assert!(!q.contains_key("languages"));
    }

    #[test]
    fn prefixed_id_decoding_roundtrips() {
        let encoded = encode_uri_component("https://subs.wyzie.ru/a/b.srt?x=1");
        assert_eq!(
            decode_prefixed_id(&format!("wyzie_0_{encoded}"), "wyzie_"),
            "https://subs.wyzie.ru/a/b.srt?x=1"
        );
        assert_eq!(
            decode_prefixed_id("subdl_987_%2Fsub%2Fen%2Fa_b.zip", "subdl_"),
            "/sub/en/a_b.zip"
        );
        let wyzie_id = format!(
            "wyzie_3_{}",
            encode_uri_component("https://x.example/s.srt")
        );
        let res = get_subtitle_url_inner(&wyzie_id);
        assert!(res.ok);
        assert_eq!(res.url.as_deref(), Some("https://x.example/s.srt"));
        assert_eq!(res.file_name.as_deref(), Some(""));
        assert!(res.via_wyzie && !res.via_subdl);
        let unknown = get_subtitle_url_inner("other_1_x");
        assert!(!unknown.ok);
        assert_eq!(unknown.error.as_deref(), Some("Unknown subtitle source"));
    }

    #[test]
    fn naming_shared_fn_cases() {
        assert_eq!(subtitle_safe_lang("en-US!!"), "en-US");
        assert_eq!(subtitle_safe_lang("!!!"), "");
        let mut counter: HashMap<String, usize> = HashMap::new();
        assert_eq!(
            subtitle_dest_path("movie", "en", ".srt", &mut counter),
            "movie.en.srt"
        );
        assert_eq!(
            subtitle_dest_path("movie", "en", "srt", &mut counter),
            "movie.en.1.srt"
        );
        assert_eq!(
            subtitle_dest_path("movie", "", ".srt", &mut counter),
            "movie..srt"
        );
        assert_eq!(
            subtitle_dest_path("movie", "de", ".vtt", &mut counter),
            "movie.de.vtt"
        );
    }

    #[test]
    fn wyzie_validate_status_mapping() {
        assert!(wyzie_validate_status(200).ok);
        let invalid = wyzie_validate_status(403);
        assert!(!invalid.ok);
        assert_eq!(
            invalid.error.as_deref(),
            Some("Wyzie API key invalid or expired (403)")
        );
        assert_eq!(
            wyzie_validate_status(500).error.as_deref(),
            Some("Wyzie error 500")
        );
        let url = build_wyzie_validate_url("wyzie-abc");
        assert!(url.starts_with("https://sub.wyzie.io/search?"), "{url}");
        let q = query_pairs(&url);
        assert_eq!(q.get("key").map(|s| s.as_str()), Some("wyzie-abc"));
        assert_eq!(q.get("format").map(|s| s.as_str()), Some("srt"));
    }

    fn state_with_entry(root: &Path) -> DownloadsState {
        let state = DownloadsState::new();
        let mut e = crate::commands::downloads::DownloadEntry::default();
        e.id = "d1".to_string();
        e.status = "completed".to_string();
        e.download_path = root.to_string_lossy().into_owned();
        e.file_path = Some(root.join("Movie.mp4").to_string_lossy().into_owned());
        e.subtitle_paths = Vec::new();
        state
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .downloads
            .push(e);
        state
    }

    #[test]
    fn delete_subtitle_validation_prunes_inside_rejects_outside() {
        let g = TempDirGuard::new("delete");
        let root = g.path.join("dl");
        let outside = g.path.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("Movie.mp4"), b"video").unwrap();
        let inside_sub = root.join("Movie.en.srt");
        fs::write(&inside_sub, b"subs").unwrap();
        let outside_sub = outside.join("evil.srt");
        fs::write(&outside_sub, b"evil").unwrap();
        let exact_outside_sub = outside.join("Movie.de.srt");
        fs::write(&exact_outside_sub, b"exact").unwrap();

        let state = state_with_entry(&root);
        {
            let mut inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.downloads[0].subtitle_paths = vec![
                SubtitlePathEntry {
                    lang: "en".into(),
                    path: inside_sub.to_string_lossy().into_owned(),
                    file_id: None,
                    source: None,
                    release: None,
                },
                SubtitlePathEntry {
                    lang: "de".into(),
                    path: exact_outside_sub.to_string_lossy().into_owned(),
                    file_id: None,
                    source: None,
                    release: None,
                },
            ];
        }
        let store = g.path.join("downloads.json");

        let err = delete_subtitle_file_inner(
            &state,
            &store,
            &DeleteSubtitleFileArgs {
                download_id: Some("d1".to_string()),
                subtitle_path: Some(outside_sub.to_string_lossy().into_owned()),
            },
        )
        .unwrap_err();
        assert!(err.contains("outside"), "{err}");
        assert!(outside_sub.exists(), "outside file must NOT be deleted");
        assert_eq!(
            state
                .inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .downloads[0]
                .subtitle_paths
                .len(),
            2
        );

        let res = delete_subtitle_file_inner(
            &state,
            &store,
            &DeleteSubtitleFileArgs {
                download_id: Some("d1".to_string()),
                subtitle_path: Some(inside_sub.to_string_lossy().into_owned()),
            },
        )
        .unwrap();
        assert!(res.ok);
        assert!(!inside_sub.exists());
        assert_eq!(
            state
                .inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .downloads[0]
                .subtitle_paths
                .len(),
            1
        );

        let res = delete_subtitle_file_inner(
            &state,
            &store,
            &DeleteSubtitleFileArgs {
                download_id: Some("d1".to_string()),
                subtitle_path: Some(exact_outside_sub.to_string_lossy().into_owned()),
            },
        )
        .unwrap();
        assert!(res.ok);
        assert!(!exact_outside_sub.exists());
        assert_eq!(
            state
                .inner
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .downloads[0]
                .subtitle_paths
                .len(),
            0
        );
        let saved = fs::read_to_string(&store).unwrap();
        assert!(!saved.contains("Movie.en.srt"), "{saved}");
        assert!(!saved.contains("Movie.de.srt"), "{saved}");
    }

    fn start_server(responses: Vec<(String, Vec<u8>)>) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected = responses.len();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            let mut handled = 0usize;
            while handled < expected && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut req: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    req.extend_from_slice(&buf[..n]);
                                    if req.windows(4).any(|w| w == [13, 10, 13, 10]) {
                                        break;
                                    }
                                }
                            }
                        }
                        let text = String::from_utf8_lossy(&req).into_owned();
                        let (status, body): (&str, Vec<u8>) = responses
                            .iter()
                            .find(|(needle, _)| text.contains(needle.as_str()))
                            .map(|(_, body)| ("200 OK", body.clone()))
                            .unwrap_or(("404 Not Found", Vec::new()));
                        let header = format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        handled += 1;
                    }
                    Err(ref e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn download_for_file_writes_named_subs_and_registers() {
        let g = TempDirGuard::new("dl-for-file");
        let root = g.path.join("dl");
        fs::create_dir_all(&root).unwrap();
        let video = root.join("Movie.mp4");
        fs::write(&video, b"video").unwrap();
        let state = state_with_entry(&root);
        let store = g.path.join("downloads.json");

        let zip_body = make_zip(&[("inner.vtt", b"vtt-body", zip::CompressionMethod::Deflated)]);
        let (base, server) = start_server(vec![
            ("/one.srt".to_string(), b"one-body".to_vec()),
            ("/pack.zip".to_string(), zip_body),
        ]);

        let args = DownloadSubtitlesForFileArgs {
            file_path: Some(video.to_string_lossy().into_owned()),
            selected_subs: vec![
                SelectedSubtitle {
                    direct_url: Some(format!("{base}/one.srt")),
                    language: Some("en".to_string()),
                    ..Default::default()
                },
                SelectedSubtitle {
                    direct_url: Some(format!("{base}/pack.zip")),
                    language: Some("en".to_string()),
                    ..Default::default()
                },
            ],
        };
        let res = download_subtitles_for_file_inner(&state, &store, &args);
        server.join().unwrap();
        assert!(res.ok, "{res:?}");
        let paths = res.subtitle_paths.unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].lang, "en");
        assert_eq!(paths[0].source, "wyzie");
        assert_eq!(paths[0].path, root.join("Movie.en.srt").to_string_lossy());
        assert_eq!(fs::read(root.join("Movie.en.srt")).unwrap(), b"one-body");
        assert_eq!(paths[1].path, root.join("Movie.en.1.vtt").to_string_lossy());
        assert_eq!(fs::read(root.join("Movie.en.1.vtt")).unwrap(), b"vtt-body");

        let inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(inner.downloads[0].subtitle_paths.len(), 2);
        assert_eq!(
            inner.downloads[0].subtitle_paths[0].source.as_deref(),
            Some("wyzie")
        );
        drop(inner);
        let saved = fs::read_to_string(&store).unwrap();
        assert!(saved.contains("Movie.en.srt"), "{saved}");
        assert!(saved.contains("Movie.en.1.vtt"), "{saved}");
    }

    #[test]
    fn download_for_file_rejects_unknown_directory() {
        let g = TempDirGuard::new("dl-unknown");
        let root = g.path.join("dl");
        let outside = g.path.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let video = outside.join("Movie.mp4");
        fs::write(&video, b"video").unwrap();
        let state = state_with_entry(&root);
        let store = g.path.join("downloads.json");
        let args = DownloadSubtitlesForFileArgs {
            file_path: Some(video.to_string_lossy().into_owned()),
            selected_subs: vec![SelectedSubtitle {
                direct_url: Some("http://127.0.0.1:1/x.srt".to_string()),
                language: Some("en".to_string()),
                ..Default::default()
            }],
        };
        let res = download_subtitles_for_file_inner(&state, &store, &args);
        assert!(!res.ok);
        assert_eq!(
            res.error.as_deref(),
            Some("File is not in a known download directory")
        );
        assert!(!outside.join("Movie.en.srt").exists());
    }

    fn dummy_result(file_id: &str) -> SubtitleSearchResult {
        SubtitleSearchResult {
            file_id: file_id.to_string(),
            direct_url: None,
            file_name: "dummy".to_string(),
            language: "en".to_string(),
            release: "dummy".to_string(),
            uploader: "tester".to_string(),
            download_count: 0,
            hearing_impaired: false,
            ai_translated: false,
            machine_translated: false,
            ratings: 0,
            fps: Some(Value::Null),
            from_trusted: false,
            via_subdl: true,
            via_wyzie: false,
            original_source: None,
        }
    }

    #[test]
    fn transport_errors_never_embed_url_or_key() {
        let client = blocking_client(3).unwrap();
        let err = client
            .get("http://127.0.0.1:1/search?api_key=TOPSECRETKEY&key=TOPSECRETKEY")
            .send()
            .unwrap_err();
        let sanitized = transport_error(&err);
        assert!(!sanitized.contains("TOPSECRETKEY"), "{sanitized}");
        assert!(!sanitized.contains("127.0.0.1"), "{sanitized}");
        assert!(sanitized.starts_with("request failed"), "{sanitized}");
        assert_eq!(
            transport_error_or(&err, "unused"),
            sanitized,
            "non-timeout errors ignore the timeout message"
        );
    }

    #[test]
    fn search_orchestration_subdl_then_wyzie_fallback() {
        use std::cell::Cell;
        // SubDL fails (empty) -> Wyzie result wins.
        let res = search_with_providers(
            Some("K".to_string()),
            None,
            |_key| Err("SubDL: no results".to_string()),
            |_k| Ok(vec![dummy_result("wyzie_0_x")]),
        );
        assert!(res.ok && res.via_wyzie && !res.via_subdl);
        assert_eq!(res.results.unwrap().len(), 1);

        // SubDL succeeds -> Wyzie never queried (sequential short-circuit).
        let wyzie_called = Cell::new(false);
        let res = search_with_providers(
            Some("K".to_string()),
            Some("W".to_string()),
            |_key| Ok(vec![dummy_result("subdl_1_x")]),
            |_k| {
                wyzie_called.set(true);
                Ok(vec![dummy_result("wyzie_0_x")])
            },
        );
        assert!(res.ok && res.via_subdl);
        assert!(
            !wyzie_called.get(),
            "Wyzie must not be queried after SubDL success"
        );

        // No SubDL key -> SubDL never queried.
        let subdl_called = Cell::new(false);
        let res = search_with_providers(
            None,
            None,
            |_key| {
                subdl_called.set(true);
                Err("unreachable".to_string())
            },
            |_k| Ok(vec![dummy_result("wyzie_0_x")]),
        );
        assert!(res.ok && res.via_wyzie);
        assert!(!subdl_called.get());

        // Both fail with timeouts -> the combined timeout sentence.
        let res = search_with_providers(
            Some("K".to_string()),
            None,
            |_key| Err("SubDL timed out, server may be temporarily unavailable".to_string()),
            |_k| {
                Err((
                    "Subtitle service timed out, it may be temporarily down. Try adding a free SubDL API key in Settings for reliable results.".to_string(),
                    false,
                ))
            },
        );
        assert!(!res.ok);
        let err = res.error.unwrap();
        assert!(err.contains("timed out"), "{err}");
        assert!(err.contains("Add a free SubDL API key"), "{err}");
    }

    #[test]
    fn search_args_accept_both_casings() {
        let camel = r#"{"tmdbId":550,"mediaType":"tv","season":2,"episode":5,"languages":"en","subdlApiKey":"K1","wyzieApiKey":"K2"}"#;
        let snake = r#"{"tmdb_id":550,"media_type":"tv","season":2,"episode":5,"languages":"en","subdl_api_key":"K1","wyzie_api_key":"K2"}"#;
        let a: SearchSubtitlesArgs = serde_json::from_str(camel).unwrap();
        let b: SearchSubtitlesArgs = serde_json::from_str(snake).unwrap();
        for parsed in [&a, &b] {
            assert_eq!(parsed.tmdb_id, Some(json!(550)));
            assert_eq!(parsed.media_type.as_deref(), Some("tv"));
            assert_eq!(parsed.season, Some(json!(2)));
            assert_eq!(parsed.episode, Some(json!(5)));
            assert_eq!(parsed.languages.as_deref(), Some("en"));
            assert_eq!(parsed.subdl_api_key.as_deref(), Some("K1"));
            assert_eq!(parsed.wyzie_api_key.as_deref(), Some("K2"));
        }
    }

    #[test]
    fn zip_prefixed_payload_extracts_first_subtitle() {
        let zip_bytes = make_zip(&[("a.en.srt", b"prefixed-body", zip::CompressionMethod::Stored)]);
        let mut prefixed = b"JUNK-PREFIX-1234".to_vec();
        prefixed.extend_from_slice(&zip_bytes);
        assert!(is_zip_payload(&prefixed));
        let (data, name) = extract_first_subtitle_from_zip(&prefixed).unwrap();
        assert_eq!(name, "a.en.srt");
        assert_eq!(data, b"prefixed-body");
    }

    #[test]
    fn get_subtitle_url_subdl_branch_via_loopback() {
        let zip_body = make_zip(&[("inner.srt", b"subdl-body", zip::CompressionMethod::Stored)]);
        let (base, server) = start_server(vec![("/movie.zip".to_string(), zip_body)]);
        let file_id = format!("subdl_7_{}", encode_uri_component("/sub/en/movie.zip"));
        let res = get_subtitle_url_inner_with_base(&file_id, &base);
        server.join().unwrap();
        assert!(res.ok, "{res:?}");
        assert!(res.via_subdl);
        assert_eq!(res.file_name.as_deref(), Some("inner.srt"));
        let url = res.url.unwrap();
        let tmp = url.strip_prefix("file://").unwrap();
        assert!(fs::read(tmp).unwrap() == b"subdl-body");
        let _ = fs::remove_file(tmp);

        let (base2, server2) = start_server(vec![("/other.zip".to_string(), b"x".to_vec())]);
        let missing_id = format!("subdl_9_{}", encode_uri_component("/nope.zip"));
        let res2 = get_subtitle_url_inner_with_base(&missing_id, &base2);
        server2.join().unwrap();
        assert!(!res2.ok);
        assert_eq!(res2.error.as_deref(), Some("SubDL download error 404"));
    }

    #[test]
    fn download_for_file_rejects_non_http_schemes() {
        let g = TempDirGuard::new("scheme-gate");
        let root = g.path.join("dl");
        fs::create_dir_all(&root).unwrap();
        let video = root.join("Movie.mp4");
        fs::write(&video, b"video").unwrap();
        let state = state_with_entry(&root);
        let store = g.path.join("downloads.json");
        let args = DownloadSubtitlesForFileArgs {
            file_path: Some(video.to_string_lossy().into_owned()),
            selected_subs: vec![
                SelectedSubtitle {
                    direct_url: Some("file:///etc/passwd".to_string()),
                    language: Some("en".to_string()),
                    ..Default::default()
                },
                SelectedSubtitle {
                    url: Some("ftp://127.0.0.1/x.srt".to_string()),
                    language: Some("de".to_string()),
                    ..Default::default()
                },
            ],
        };
        let res = download_subtitles_for_file_inner(&state, &store, &args);
        assert!(res.ok, "{res:?}");
        assert_eq!(res.subtitle_paths.unwrap().len(), 0);
        assert!(!root.join("Movie.en.srt").exists());
        assert!(!root.join("Movie.de.srt").exists());
        let inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(inner.downloads[0].subtitle_paths.len(), 0);
    }

    #[test]
    fn prune_subtitle_paths_keeps_existing_and_saves() {
        let g = TempDirGuard::new("prune");
        let root = g.path.join("dl");
        fs::create_dir_all(&root).unwrap();
        let existing = root.join("Movie.en.srt");
        fs::write(&existing, b"subs").unwrap();
        let missing = root.join("Movie.de.srt");
        let state = state_with_entry(&root);
        {
            let mut inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.downloads[0].subtitle_paths = vec![
                SubtitlePathEntry {
                    lang: "en".into(),
                    path: existing.to_string_lossy().into_owned(),
                    file_id: None,
                    source: None,
                    release: None,
                },
                SubtitlePathEntry {
                    lang: "de".into(),
                    path: missing.to_string_lossy().into_owned(),
                    file_id: None,
                    source: None,
                    release: None,
                },
            ];
        }
        let store = g.path.join("downloads.json");
        let res = prune_subtitle_paths_inner(&state, &store, "d1");
        assert!(res.ok);
        assert_eq!(res.subtitle_paths.len(), 1);
        assert_eq!(res.subtitle_paths[0].path, existing.to_string_lossy());
        let inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(inner.downloads[0].subtitle_paths.len(), 1);
        drop(inner);
        let saved = fs::read_to_string(&store).unwrap();
        assert!(saved.contains("Movie.en.srt"), "{saved}");
        assert!(!saved.contains("Movie.de.srt"), "{saved}");

        // Unknown id: upstream returns ok with an empty list.
        let res2 = prune_subtitle_paths_inner(&state, &store, "nope");
        assert!(res2.ok);
        assert!(res2.subtitle_paths.is_empty());
    }

    #[test]
    fn delete_missing_registered_subtitle_prunes() {
        let g = TempDirGuard::new("delete-missing");
        let root = g.path.join("dl");
        let outside = g.path.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("Movie.mp4"), b"video").unwrap();
        let sub = root.join("Movie.en.srt");
        fs::write(&sub, b"subs").unwrap();
        let state = state_with_entry(&root);
        {
            let mut inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
            inner.downloads[0].subtitle_paths = vec![SubtitlePathEntry {
                lang: "en".into(),
                path: sub.to_string_lossy().into_owned(),
                file_id: None,
                source: None,
                release: None,
            }];
        }
        let store = g.path.join("downloads.json");

        // File and its whole root disappear: prune-only path still works
        // because the path is a registered subtitlePath.
        fs::remove_dir_all(&root).unwrap();
        let res = delete_subtitle_file_inner(
            &state,
            &store,
            &DeleteSubtitleFileArgs {
                download_id: Some("d1".to_string()),
                subtitle_path: Some(sub.to_string_lossy().into_owned()),
            },
        )
        .unwrap();
        assert!(res.ok);
        let inner = state.inner.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(inner.downloads[0].subtitle_paths.len(), 0);
        drop(inner);

        // A never-registered missing path outside the roots still Errs.
        let ghost = outside.join("ghost.srt");
        let err = delete_subtitle_file_inner(
            &state,
            &store,
            &DeleteSubtitleFileArgs {
                download_id: Some("d1".to_string()),
                subtitle_path: Some(ghost.to_string_lossy().into_owned()),
            },
        )
        .unwrap_err();
        assert!(err.contains("outside"), "{err}");
    }

    #[test]
    fn error_excerpt_bounded_and_params_stripped() {
        let long = "x".repeat(300);
        let out = sanitize_error_excerpt(&long);
        assert_eq!(out.chars().count(), 200);

        let body = "failure api_key=SECRETVALUE&other=1 Key=ABC123&tail";
        let out = sanitize_error_excerpt(body);
        assert!(!out.contains("SECRETVALUE"), "{out}");
        assert!(!out.contains("ABC123"), "{out}");
        assert!(!out.to_ascii_lowercase().contains("api_key="), "{out}");
        assert!(out.contains("failure"), "{out}");
        assert!(out.contains("tail"), "{out}");

        // A longer key-like word must not false-positive on "key=".
        let out2 = sanitize_error_excerpt("monkey=banana");
        assert!(out2.contains("monkey=banana"), "{out2}");
    }

    #[test]
    fn payload_to_subtitle_provider_semantics() {
        // SubDL raw non-zip payload: skipped, never written raw.
        assert!(payload_to_subtitle(b"plain text", true, "https://dl.subdl.com/x.zip").is_none());

        // SubDL zip payload: extracted with the entry extension.
        let zip_bytes = make_zip(&[("inner.vtt", b"vtt-body", zip::CompressionMethod::Stored)]);
        let got = payload_to_subtitle(&zip_bytes, true, "https://dl.subdl.com/x.zip").unwrap();
        assert_eq!(got.0, b"vtt-body");
        assert_eq!(got.1, "vtt");

        // Wyzie raw payload: written raw, ext from the URL allowlist.
        let got = payload_to_subtitle(b"raw-srt", false, "https://example.com/a.srt?dl=1").unwrap();
        assert_eq!(got.0, b"raw-srt");
        assert_eq!(got.1, "srt");
        let got = payload_to_subtitle(b"raw", false, "https://example.com/a.bin").unwrap();
        assert_eq!(got.1, "srt", "unknown URL ext defaults to srt");

        // Wyzie zip payload: extracted like SubDL.
        let got = payload_to_subtitle(&zip_bytes, false, "https://example.com/pack.zip").unwrap();
        assert_eq!(got.0, b"vtt-body");
        assert_eq!(got.1, "vtt");
    }

    #[test]
    fn zip_fake_signature_in_prefix_then_real_archive() {
        let zip_bytes = make_zip(&[("real.srt", b"real-body", zip::CompressionMethod::Stored)]);
        let mut buf = b"JUNK".to_vec();
        buf.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        buf.extend_from_slice(b"FAKEFAKEFAKE");
        buf.extend_from_slice(&zip_bytes);
        assert!(is_zip_payload(&buf));
        let (data, name) = extract_first_subtitle_from_zip(&buf).unwrap();
        assert_eq!(name, "real.srt");
        assert_eq!(data, b"real-body");
    }

    #[test]
    fn body_read_timeout_uses_provider_sentence() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n12345",
                );
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(700));
            }
        });
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap();
        let resp = client
            .get(format!("http://127.0.0.1:{port}/slow"))
            .send()
            .unwrap();
        let err = read_response_text(
            resp,
            "SubDL timed out, server may be temporarily unavailable",
        )
        .unwrap_err();
        assert_eq!(
            err,
            "SubDL timed out, server may be temporarily unavailable"
        );
        server.join().unwrap();
    }

    #[test]
    fn handle_variant_writes_through_open_handle() {
        let g = TempDirGuard::new("handle-variant");
        let (base, server) = start_server(vec![("/ok.srt".to_string(), b"handle-body".to_vec())]);
        let path = g.path.join("stage.srt");
        fs::write(&path, b"old-longer-content").unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(download_subtitle_file_to_handle(
            &format!("{base}/ok.srt"),
            &mut file
        ));
        drop(file);
        server.join().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"handle-body");

        // Non-http(s) rejected without touching the handle contents.
        let mut file2 = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(!download_subtitle_file_to_handle(
            "file:///etc/passwd",
            &mut file2
        ));
        drop(file2);
        assert_eq!(fs::read(&path).unwrap(), b"handle-body");
    }

    #[test]
    #[ignore = "live provider APIs need network and seeded keys in the keychain"]
    fn live_search_and_validate_with_seeded_keys() {
        let res = search_subtitles_inner(SearchSubtitlesArgs {
            tmdb_id: Some(json!(550)),
            media_type: Some("movie".to_string()),
            languages: Some("en".to_string()),
            ..Default::default()
        });
        println!("search: {}", serde_json::to_string(&res).unwrap());
        let validated = wyzie_validate_key_inner("live-probe-key".to_string());
        println!("validate: {}", serde_json::to_string(&validated).unwrap());
    }
}
