//! HiAnime local player proxy server (M4-2): std-only loopback HTTP server
//! ported from upstream streambert src/ipc/hianime.js local-player half
//! (getPlayerServer / buildPlayerHtml / rewritePlaylist / proxyRequest,
//! upstream lines ~500-800). Electron ipcMain.handle("set-player-video")
//! (upstream lines ~870-883) becomes the hianime_player_url command here.
//!
//! Deviations from upstream, all deliberate and documented in the M4-2
//! report: token is a uuid v4 (brief) instead of 24 random bytes hex;
//! the player URL carries an extra short session-generation param s=
//! (cache-busting / stale-page rejection on /player when s is present;
//! missing s is accepted for upstream-shaped URLs, unknown params are
//! otherwise ignored); failure results ride in the Ok payload as
//! ok:false (Task 12 convention) instead of rejecting; the resolver
//! subtitle list becomes one track element per subtitle (upstream had a
//! single hardcoded-en track); hls.js is vendored and embedded with
//! include_bytes instead of read from node_modules at runtime.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::State;

use super::hianime::{
    BASE_URL, MAX_TEXT_BYTES, PublicUrlHost, SubtitleOut, USER_AGENT, assert_public_url,
    classify_public_url_host, validate_public_url_parts,
};

/// Vendored hls.js 1.5.17 (upstream package.json pin), copied from
/// node_modules/hls.js/dist/hls.min.js at vendor time; see assets/HLS-LICENSE.txt.
/// Path is relative to this file (src/commands/): ../../assets is src-tauri/assets.
static HLS_JS: &[u8] = include_bytes!("../../assets/hls.min.js");

const MAX_CONCURRENT_HANDLERS: usize = 16;
const MAX_HEADER_BYTES: usize = 8192;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_DEADLINE: Duration = Duration::from_secs(5);
const PROXY_TIMEOUT: Duration = Duration::from_secs(20);
/// Generous total-request guard for proxied fetches (see the timeout
/// scheme note on build_blocking_client).
const PROXY_TOTAL_TIMEOUT: Duration = Duration::from_secs(300);
/// Upper bound on redirect-body bytes drained before following a hop.
const REDIRECT_DRAIN_CAP: usize = 64 * 1024;
const MAX_REDIRECT_HOPS: usize = 8;
const DNS_TIMEOUT: Duration = Duration::from_secs(8);

type GuardFn = fn(&str) -> Result<reqwest::Url, String>;

const PASSTHROUGH_HEADERS: [(&str, &str); 6] = [
    ("content-type", "Content-Type"),
    ("content-length", "Content-Length"),
    ("content-range", "Content-Range"),
    ("accept-ranges", "Accept-Ranges"),
    ("last-modified", "Last-Modified"),
    ("etag", "ETag"),
];

// ── Encoding helpers (upstream encodeURIComponent / URLSearchParams) ─────────

/// JS encodeURIComponent: leaves A-Z a-z 0-9 - _ . ! ~ * ' ( ) unescaped,
/// percent-encodes every other UTF-8 byte with uppercase hex.
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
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
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// URLSearchParams component decoding: percent-decode, '+' becomes space.
/// Invalid percent sequences pass through literally (URL parser behaviour).
fn decode_query_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a query string the way URLSearchParams does: split on '&',
/// first '=' separates key/value, missing '=' means empty value.
fn parse_query(query: &str) -> Vec<(String, String)> {
    if query.is_empty() {
        return Vec::new();
    }
    query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (decode_query_component(k), decode_query_component(v)),
            None => (decode_query_component(pair), String::new()),
        })
        .collect()
}

fn query_get<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Upstream proxied(u) (hianime.js:513-515).
fn proxied_url(token: &str, target: &str) -> String {
    format!("/proxy?t={}&url={}", token, encode_uri_component(target))
}

/// Upstream escapeHtmlAttr (hianime.js:517-523), order matters (& first).
fn escape_html_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Upstream jsonForScript (hianime.js:526-530): JSON string with '<'
/// escaped as \u003c and U+2028/U+2029 stripped, safe in an inline script.
fn json_for_script(v: &str) -> String {
    let s = serde_json::to_string(v).unwrap_or_else(|_| "\"\"".to_string());
    s.replace('<', "\\u003c")
        .chars()
        .filter(|c| *c != '\u{2028}' && *c != '\u{2029}')
        .collect()
}

/// Length-checked constant-time-ish equality (upstream timingSafeEqual).
fn token_eq(given: &str, want: &str) -> bool {
    let (g, w) = (given.as_bytes(), want.as_bytes());
    if g.len() != w.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for i in 0..g.len() {
        diff |= g[i] ^ w[i];
    }
    diff == 0
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn truncate_error(s: &str) -> String {
    s.chars().take(200).collect()
}

/// Format a finite start time the way JS template interpolation would for
/// the validated range (2.0 -> "2", 1.5 -> "1.5").
fn format_start_time(v: f64) -> String {
    if !v.is_finite() || v < 0.0 || v >= 100000.0 {
        return "0".to_string();
    }
    format!("{}", v)
}

fn parse_start_time(v: &Option<Value>) -> f64 {
    let n: Option<f64> = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    match n {
        Some(n) if n.is_finite() && n >= 0.0 && n < 100000.0 => n,
        _ => 0.0,
    }
}

// ── Playlist rewriting (upstream rewritePlaylist, hianime.js:532-546) ────────

fn rewrite_uri_attrs(line: &str, base: &reqwest::Url, token: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut segment_start = 0usize;
    let mut scan_from = 0usize;
    while let Some(rel) = line[scan_from..].find("URI=\"") {
        let val_start = scan_from + rel + 5;
        let end_rel = match line[val_start..].find('"') {
            Some(e) => e,
            None => break,
        };
        let end = val_start + end_rel;
        let uri = &line[val_start..end];
        if uri.is_empty() {
            // upstream regex URI="([^"]+)" needs at least one char; an
            // empty URI is left verbatim and scanning continues after it.
            scan_from = end + 1;
            continue;
        }
        let abs = base.join(uri).map_err(|_| "Invalid url".to_string())?;
        out.push_str(&line[segment_start..val_start]);
        out.push_str(&proxied_url(token, abs.as_str()));
        out.push('"');
        segment_start = end + 1;
        scan_from = segment_start;
    }
    out.push_str(&line[segment_start..]);
    Ok(out)
}

/// Port of upstream rewritePlaylist: split on CRLF-or-LF and rejoin with LF;
/// blank lines verbatim; comment lines get every URI="..." rewritten;
/// every other trimmed line is resolved against the playlist URL and
/// replaced by its proxied URL. Returns Err on a URL that cannot be
/// resolved (upstream throws inside the handler and answers 502).
fn rewrite_playlist(text: &str, playlist_url: &str, token: &str) -> Result<String, String> {
    let base = reqwest::Url::parse(playlist_url).map_err(|_| "Invalid url".to_string())?;
    let raw_lines: Vec<&str> = text.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(raw_lines.len());
    for (idx, raw) in raw_lines.iter().enumerate() {
        let is_last = idx + 1 == raw_lines.len();
        let line = if is_last {
            *raw
        } else {
            raw.strip_suffix('\r').unwrap_or(raw)
        };
        let t = line.trim();
        if t.is_empty() {
            out_lines.push(line.to_string());
            continue;
        }
        if t.starts_with('#') {
            out_lines.push(rewrite_uri_attrs(line, &base, token)?);
        } else {
            let abs = base.join(t).map_err(|_| "Invalid url".to_string())?;
            out_lines.push(proxied_url(token, abs.as_str()));
        }
    }
    Ok(out_lines.join("\n"))
}

/// Upstream playlist body handling: rewrite only when the body (after
/// leading whitespace) starts with #EXTM3U; anything else passes through
/// unchanged (it is still served as a playlist by the caller).
fn process_playlist_text(text: &str, playlist_url: &str, token: &str) -> Result<String, String> {
    if text.trim_start().starts_with("#EXTM3U") {
        rewrite_playlist(text, playlist_url, token)
    } else {
        Ok(text.to_string())
    }
}

/// Upstream isPlaylist (hianime.js:641-643): /\.m3u8(\?|$)/i against
/// pathname+search, or /mpegurl/i against the content type.
fn is_playlist(target: &reqwest::Url, content_type: &str) -> bool {
    if content_type.to_lowercase().contains("mpegurl") {
        return true;
    }
    let mut hay = target.path().to_string();
    if let Some(q) = target.query() {
        hay.push('?');
        hay.push_str(q);
    }
    let lower = hay.to_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(".m3u8") {
        let after = from + rel + 5;
        if after >= bytes.len() || bytes[after] == b'?' {
            return true;
        }
        from = after;
    }
    false
}

/// Upstream pass-through whitelist (hianime.js:690-708), in upstream order.
/// The caller adds Cache-Control: no-store and X-Content-Type-Options:
/// nosniff exactly as upstream does.
fn passthrough_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (lower_name, canonical) in PASSTHROUGH_HEADERS {
        if let Some(v) = headers.get(lower_name).and_then(|v| v.to_str().ok()) {
            out.push((canonical.to_string(), v.to_string()));
        }
    }
    out
}

// ── SSRF guard (blocking twin of hianime.rs assert_public_url) ──────────────

/// Blocking version of the resolver SSRF guard for use on proxy handler
/// threads (no async runtime there). Same rules and error strings as
/// hianime.rs assert_public_url: http(s) only, no private/reserved IP
/// literals, no localhost names, and every DNS answer must be public
/// (lookup bounded to ~3s like the resolver guard).
fn assert_public_url_blocking(url_str: &str) -> Result<reqwest::Url, String> {
    let u = reqwest::Url::parse(url_str).map_err(|_| "Invalid url".to_string())?;
    // Same shared core as the async resolver guard; only the DNS
    // mechanism differs (detached std thread + channel here).
    let host = match classify_public_url_host(&u)? {
        PublicUrlHost::IpLiteral(_) | PublicUrlHost::Localhost => {
            validate_public_url_parts(&u, &[])?;
            return Ok(u);
        }
        PublicUrlHost::Name(host) => host,
    };
    let port = u.port_or_known_default().unwrap_or(443);
    let host_owned = host.to_string();
    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<std::net::SocketAddr>, String>>();
    // Detached resolver thread, mirroring hianime.rs: on timeout it lives
    // until the OS resolver returns and its result is discarded.
    let _ = std::thread::spawn(move || {
        let result = (host_owned.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| "Blocked address".to_string())
            .map(|it| it.collect::<Vec<std::net::SocketAddr>>());
        let _ = tx.send(result);
    });
    let addrs: Vec<std::net::SocketAddr> = match rx.recv_timeout(DNS_TIMEOUT) {
        Ok(Ok(addrs)) => addrs,
        _ => return Err("Blocked address".to_string()),
    };
    let ips: Vec<IpAddr> = addrs.iter().map(|a| a.ip()).collect();
    validate_public_url_parts(&u, &ips)?;
    Ok(u)
}

fn build_blocking_client() -> Result<reqwest::blocking::Client, String> {
    // Mirrors downloads.rs blocking client plus upstream proxyRequest:
    // rustls, manual redirects (Policy::none; hops handled in code with a
    // per-hop SSRF re-check).
    // Timeout scheme (documented deviation): the reqwest 0.13 blocking
    // builder exposes connect_timeout plus a total timeout, but NO
    // read_timeout (read_timeout exists only on the async builder in
    // reqwest 0.13.5), so upstream 20s idle-socket semantics cannot be
    // expressed on this client without a per-connection runtime.
    // Chosen compromise: connect_timeout 20s (upstream parity during
    // connect) plus a generous 300s total guard so a handler thread
    // can never hang forever; idle stalls are bounded by that total
    // and abandoned handlers are reclaimed promptly via the
    // client-disconnect peek in handle_proxy.
    // MUST only be called from a plain std thread (serve_loop entry).
    // reqwest::blocking panics when built/sent from within an async
    // runtime (docs: "This method panics if called from within an async
    // runtime"); the async hianime_player_url command must therefore
    // never construct, send on, or drop a blocking Client.
    reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .connect_timeout(PROXY_TIMEOUT)
        .timeout(PROXY_TOTAL_TIMEOUT)
        .build()
        .map_err(|_| "proxy client build failed".to_string())
}

// ── Session / args / result ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Session {
    pub stream_url: String,
    pub subtitles: Vec<SubtitleOut>,
    pub referer: String,
    pub user_agent: String,
    /// Upstream _currentVideoStartTime (set-player-video startTime).
    pub start_time: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubtitleArg {
    pub url: String,
    pub label: Option<String>,
    pub lang: Option<String>,
}

/// Input for hianime_player_url. streamUrl (alias url) is the resolver
/// master URL; subtitles are the resolver subtitle list (scalar subtitle
/// is accepted as a fallback when the list is empty); referer is the
/// resolver embed-origin referer (default https://hianime.at/ like
/// upstream); startTime mirrors upstream set-player-video.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HianimePlayerArgs {
    #[serde(alias = "url")]
    pub stream_url: Option<String>,
    pub subtitles: Vec<SubtitleArg>,
    pub subtitle: Option<String>,
    pub referer: Option<String>,
    pub start_time: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HianimePlayerUrl {
    pub ok: bool,
    #[serde(rename = "playerUrl")]
    pub player_url: Option<String>,
    pub error: Option<String>,
}

fn player_error(msg: &str) -> HianimePlayerUrl {
    HianimePlayerUrl {
        ok: false,
        player_url: None,
        error: Some(truncate_error(msg)),
    }
}

/// Synchronous pre-validation mirroring upstream set-player-video field
/// handling (hianime.js:871-876): URLs truncated (stream/subtitle 4096,
/// referer 2048 chars), referer defaults to BASE_URL + "/", startTime via
/// asPosInt semantics. Scheme/parse validation here; the command adds the
/// full async SSRF assert_public_url before storing anything, exactly as
/// upstream awaits it before assigning its globals.
fn prepare_session(args: &HianimePlayerArgs) -> Result<Session, String> {
    let stream_url = truncate_chars(args.stream_url.as_deref().unwrap_or(""), 4096);
    let u = reqwest::Url::parse(&stream_url).map_err(|_| "Invalid url".to_string())?;
    if u.scheme() != "https" && u.scheme() != "http" {
        return Err("Blocked protocol".to_string());
    }
    if stream_url.is_empty() {
        return Err("Invalid url".to_string());
    }

    let referer_raw = truncate_chars(args.referer.as_deref().unwrap_or(""), 2048);
    let referer = if referer_raw.is_empty() {
        format!("{}/", BASE_URL)
    } else {
        referer_raw
    };

    let mut subtitles: Vec<SubtitleOut> = Vec::new();
    for s in &args.subtitles {
        let url = truncate_chars(&s.url, 4096);
        if url.is_empty() {
            continue;
        }
        let label = match &s.label {
            Some(l) if !l.is_empty() => truncate_chars(l, 300),
            _ => "Subtitles".to_string(),
        };
        let lang = s
            .lang
            .as_ref()
            .filter(|l| !l.is_empty())
            .map(|l| truncate_chars(l, 64));
        subtitles.push(SubtitleOut { url, label, lang });
    }
    if subtitles.is_empty() {
        if let Some(scalar) = &args.subtitle {
            let url = truncate_chars(scalar, 4096);
            if !url.is_empty() {
                subtitles.push(SubtitleOut {
                    url,
                    label: "Subtitles".to_string(),
                    lang: None,
                });
            }
        }
    }

    Ok(Session {
        stream_url,
        subtitles,
        referer,
        user_agent: USER_AGENT.to_string(),
        start_time: parse_start_time(&args.start_time),
    })
}

// ── Player page (upstream buildPlayerHtml, hianime.js:548-578) ──────────────

fn player_page_html(session: Option<&Session>, token: &str, nonce: &str) -> String {
    // Upstream emitted one hardcoded-en track for its single default
    // subtitle, via the proxy. Here the resolver list becomes one track
    // per subtitle (first carries default); a lone SubtitleOut with
    // label Subtitles and no lang renders byte-identical to upstream.
    // Labels/langs go through escape_html_attr exactly like upstream.
    let mut tracks = String::new();
    if let Some(sess) = session {
        for (i, sub) in sess.subtitles.iter().enumerate() {
            let label = if sub.label.is_empty() {
                "Subtitles"
            } else {
                sub.label.as_str()
            };
            let lang = match &sub.lang {
                Some(l) if !l.is_empty() => l.as_str(),
                _ => "en",
            };
            tracks.push_str("<track kind=\"subtitles\" src=\"");
            tracks.push_str(&escape_html_attr(&proxied_url(token, &sub.url)));
            tracks.push_str("\" srclang=\"");
            tracks.push_str(&escape_html_attr(lang));
            tracks.push_str("\" label=\"");
            tracks.push_str(&escape_html_attr(label));
            tracks.push('"');
            if i == 0 {
                tracks.push_str(" default");
            }
            tracks.push('>');
        }
    }
    let video_url = session.map(|s| s.stream_url.as_str()).unwrap_or("");
    let start = session.map(|s| s.start_time).unwrap_or(0.0);
    let src_json = json_for_script(&proxied_url(token, video_url));

    let mut html = String::new();
    html.push_str("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\">\n");
    html.push_str("<style>*{margin:0;padding:0;box-sizing:border-box}html,body{width:100%;height:100%;background:#000;overflow:hidden}video{width:100%;height:100%;object-fit:contain;display:block}</style>\n");
    html.push_str("</head><body>\n<video id=\"v\" controls playsinline autoplay>");
    html.push_str(&tracks);
    html.push_str("</video>\n<script nonce=\"");
    html.push_str(nonce);
    html.push_str("\" src=\"/hls.js?t=");
    html.push_str(token);
    html.push_str("\"></script>\n<script nonce=\"");
    html.push_str(nonce);
    html.push_str("\">\n");
    html.push_str("  const video=document.getElementById('v');\n");
    html.push_str("  const src=");
    html.push_str(&src_json);
    html.push_str(";\n  const startTime=");
    html.push_str(&format_start_time(start));
    html.push_str(";\n");
    html.push_str(
        "  if(window.Hls&&Hls.isSupported()){\n    const hls=new Hls({autoStartLoad:false});\n    hls.loadSource(src);hls.attachMedia(video);\n    hls.on(Hls.Events.MANIFEST_PARSED,()=>{\n      // start on the best quality (like ani-cli); ABR may still adapt downwards\n      hls.startLevel=hls.levels.length-1;\n      hls.startLoad(startTime>0?startTime:-1);\n      video.play().catch(()=>{});\n    });\n  }else if(video.canPlayType('application/vnd.apple.mpegurl')){\n    video.src=src;\n    if(startTime>0)video.addEventListener('loadedmetadata',()=>{video.currentTime=startTime;},{once:true});\n  }\n",
    );
    html.push_str("</script>\n</body></html>");
    html
}

fn generate_nonce() -> String {
    // Upstream: crypto.randomBytes(16) base64. uuid v4 supplies 16 bytes
    // with 122 random bits; STANDARD base64 keeps the same alphabet.
    STANDARD.encode(uuid::Uuid::new_v4().as_bytes())
}

// ── Server state ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct ServerInfo {
    port: u16,
}

struct HandlerShared {
    token: String,
    port: u16,
    current: Arc<Mutex<Option<Session>>>,
    generation: Arc<AtomicU64>,
    /// Built on the serve_loop std thread (never on a tokio worker) and
    /// stored here before the accept loop starts; None only if the
    /// build failed, in which case proxied requests answer 502.
    client: Arc<Mutex<Option<Arc<reqwest::blocking::Client>>>>,
    guard: GuardFn,
}

pub struct HianimeServerState {
    pub server_token: String,
    current: Arc<Mutex<Option<Session>>>,
    generation: Arc<AtomicU64>,
    server: OnceLock<ServerInfo>,
    start_lock: Mutex<()>,
    guard: GuardFn,
}

impl HianimeServerState {
    pub fn new() -> Self {
        Self {
            server_token: uuid::Uuid::new_v4().to_string(),
            current: Arc::new(Mutex::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
            server: OnceLock::new(),
            start_lock: Mutex::new(()),
            guard: assert_public_url_blocking,
        }
    }

    fn lock_current(&self) -> std::sync::MutexGuard<'_, Option<Session>> {
        self.current.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Replace the current session (upstream assigns its globals); the
    /// generation increments once per successful store, first store is 1.
    fn store_session(&self, session: Session) -> u64 {
        *self.lock_current() = Some(session);
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Mint core shared by the async command and tests: store the
    /// session, ensure the server, format the player URL. Deliberately
    /// touches no reqwest::blocking value (no build/clone/send/drop),
    /// so it is safe to call from a tokio worker thread: the blocking
    /// proxy client is built and owned on the serve thread instead.
    /// Returns the Task 12 shape (ok:false payload on server-start
    /// failure) rather than Err.
    fn mint_player_url(&self, session: Session) -> HianimePlayerUrl {
        let generation = self.store_session(session);
        match self.ensure_server() {
            Ok(port) => HianimePlayerUrl {
                ok: true,
                player_url: Some(format!(
                    "http://127.0.0.1:{}/player?t={}&s={}",
                    port, self.server_token, generation
                )),
                error: None,
            },
            Err(e) => player_error(&e),
        }
    }

    /// Start the loopback server on first use (lazy bind 127.0.0.1:0 once,
    /// mirroring local_media.rs); subsequent calls reuse the bound port.
    /// Bind failure leaves the OnceLock unset so a later call may retry.
    pub fn ensure_server(&self) -> Result<u16, String> {
        self.ensure_server_on(0)
    }

    fn ensure_server_on(&self, bind_port: u16) -> Result<u16, String> {
        if let Some(info) = self.server.get() {
            return Ok(info.port);
        }
        let _guard = self.start_lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(info) = self.server.get() {
            return Ok(info.port);
        }
        // No blocking reqwest Client is built, cloned, or dropped here:
        // ensure_server is called from the async hianime_player_url
        // command (a tokio worker), where reqwest::blocking panics.
        // The client is built on the serve thread in serve_loop.
        let listener = TcpListener::bind(("127.0.0.1", bind_port))
            .map_err(|e| format!("hianime player server bind failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("hianime player server addr failed: {e}"))?
            .port();
        let shared = Arc::new(HandlerShared {
            token: self.server_token.clone(),
            port,
            current: Arc::clone(&self.current),
            generation: Arc::clone(&self.generation),
            client: Arc::new(Mutex::new(None)),
            guard: self.guard,
        });
        std::thread::spawn(move || serve_loop(listener, shared));
        match self.server.set(ServerInfo { port }) {
            Ok(()) => Ok(port),
            Err(_) => Ok(self.server.get().map(|i| i.port).unwrap_or(port)),
        }
    }
}

impl Default for HianimeServerState {
    fn default() -> Self {
        Self::new()
    }
}

// ── Command ──────────────────────────────────────────────────────────────────

/// Mirrors upstream set-player-video (hianime.js:870-883) under Task 12
/// conventions: expected failures return Ok with ok:false and no server
/// start (validation, including the full async SSRF assert on stream,
/// referer and every subtitle, runs before the session is stored).
/// On success the session replaces the previous one and the returned URL
/// is http://127.0.0.1:{port}/player?t={token}&s={generation}; the extra
/// s param is ours (upstream used only ?t=): it busts any cached player
/// page and lets /player reject a stale page that names an older
/// generation. A /player request without s keeps upstream behaviour.
#[tauri::command]
pub async fn hianime_player_url(
    state: State<'_, HianimeServerState>,
    args: Option<HianimePlayerArgs>,
) -> Result<HianimePlayerUrl, String> {
    let args = args.unwrap_or_default();
    let session = match prepare_session(&args) {
        Ok(s) => s,
        Err(e) => return Ok(player_error(&e)),
    };
    // Upstream awaits assertPublicUrl(url), (referer), (subtitle) before
    // assigning globals; keep that order so a rejected call starts no
    // server and leaves the previous session untouched.
    let mut to_assert: Vec<&str> = vec![session.stream_url.as_str(), session.referer.as_str()];
    for sub in &session.subtitles {
        to_assert.push(sub.url.as_str());
    }
    for url in to_assert {
        if let Err(e) = assert_public_url(url).await {
            return Ok(player_error(&e));
        }
    }
    Ok(state.mint_player_url(session))
}

// ── HTTP serving (mirrors local_media.rs std-server hardening) ───────────────

struct ConnGuard(Arc<AtomicUsize>);

impl ConnGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        if counter.fetch_add(1, Ordering::SeqCst) >= MAX_CONCURRENT_HANDLERS {
            counter.fetch_sub(1, Ordering::SeqCst);
            None
        } else {
            Some(Self(Arc::clone(counter)))
        }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve_loop(listener: TcpListener, shared: Arc<HandlerShared>) {
    // Build the blocking proxy client HERE, on this dedicated std
    // thread, before accepting any connection. ensure_server (called
    // from the async command on a tokio worker) only binds/spawns;
    // reqwest::blocking panics if built from an async context, and
    // dropping it there is equally unsafe. Handler threads clone the
    // Arc out of the slot and use/drop their clones on std threads.
    let built = build_blocking_client().map(Arc::new).ok();
    *shared.client.lock().unwrap_or_else(|p| p.into_inner()) = built;
    let counter = Arc::new(AtomicUsize::new(0));
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                // Cap BEFORE spawn (single check point, like local_media):
                // excess connections are closed without a handler thread.
                let guard = match ConnGuard::try_acquire(&counter) {
                    Some(g) => g,
                    None => continue,
                };
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || {
                    let _guard = guard;
                    handle_conn(stream, &shared);
                });
            }
            Err(_) => continue,
        }
    }
}

/// Read until the header terminator (bounded), returning the header text.
/// The deadline is ABSOLUTE (from accept): each read gets only the time
/// remaining, so trickling bytes cannot extend the header window.
fn read_headers(stream: &mut TcpStream, deadline: Instant) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let _ = stream.set_read_timeout(Some(deadline.duration_since(now)));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_HEADER_BYTES {
                    break;
                }
            }
            Err(_) => return None,
        }
    }
    if buf.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn reason_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "",
    }
}

fn build_head(status_line: &str, headers: &[(String, String)]) -> String {
    let mut head = String::new();
    head.push_str("HTTP/1.1 ");
    head.push_str(status_line);
    head.push_str("\r\n");
    for (k, v) in headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    head
}

fn write_all(stream: &mut TcpStream, bytes: &[u8]) {
    let _ = stream.write_all(bytes);
    let _ = stream.flush();
}

/// Empty-body status reply (upstream res.writeHead(code); res.end()).
fn write_empty(stream: &mut TcpStream, code: u16) {
    let reason = reason_phrase(code);
    let status_line = if reason.is_empty() {
        format!("{}", code)
    } else {
        format!("{} {}", code, reason)
    };
    let head = build_head(
        &status_line,
        &[("Content-Length".to_string(), "0".to_string())],
    );
    write_all(stream, head.as_bytes());
}

fn snapshot_session(shared: &HandlerShared) -> Option<Session> {
    shared
        .current
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn parse_request_headers(text: &str) -> (String, String, HashMap<String, String>) {
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut rl = request_line.split_whitespace();
    let method = rl.next().unwrap_or("").to_string();
    let target = rl.next().unwrap_or("").to_string();
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            if !headers.contains_key(&key) {
                headers.insert(key, value.trim().to_string());
            }
        }
    }
    (method, target, headers)
}

fn handle_conn(mut stream: TcpStream, shared: &HandlerShared) {
    let header_deadline = Instant::now() + HEADER_DEADLINE;
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let headers_text = match read_headers(&mut stream, header_deadline) {
        Some(h) => h,
        None => return,
    };
    let (method, target, headers) = parse_request_headers(&headers_text);

    // Upstream guard order (hianime.js:757-761): method/host first, a
    // single 403 covers non-GET (HEAD included) and any Host mismatch.
    let expected_host = format!("127.0.0.1:{}", shared.port);
    if method != "GET" || headers.get("host").map(|h| h.as_str()) != Some(expected_host.as_str()) {
        write_empty(&mut stream, 403);
        return;
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let params = parse_query(&query);
    let given_token = query_get(&params, "t").unwrap_or("");
    if !token_eq(given_token, &shared.token) {
        write_empty(&mut stream, 403);
        return;
    }

    match path.as_str() {
        "/player" => handle_player(&mut stream, shared, &params),
        "/hls.js" => handle_hls_js(&mut stream),
        "/proxy" => {
            let target_url = query_get(&params, "url").unwrap_or("");
            if target_url.is_empty() {
                write_empty(&mut stream, 400);
                return;
            }
            let range = headers.get("range").cloned();
            handle_proxy(&mut stream, shared, target_url, range.as_deref());
        }
        _ => write_empty(&mut stream, 404),
    }
}

fn handle_player(stream: &mut TcpStream, shared: &HandlerShared, params: &[(String, String)]) {
    // Our s= addition: when present it must name the current session
    // generation, so a page minted for a replaced session is rejected
    // instead of silently serving the new stream. Missing s keeps the
    // upstream ?t=-only behaviour. Unknown params are otherwise ignored.
    if let Some(s) = query_get(params, "s") {
        let wanted = shared.generation.load(Ordering::SeqCst);
        match s.parse::<u64>() {
            Ok(g) if g == wanted => {}
            _ => {
                write_empty(stream, 403);
                return;
            }
        }
    }
    let session = snapshot_session(shared);
    let nonce = generate_nonce();
    let html = player_page_html(session.as_ref(), &shared.token, &nonce);
    let csp = format!(
        "default-src 'none'; script-src 'self' 'nonce-{}'; style-src 'unsafe-inline'; media-src 'self' blob:; connect-src 'self'; worker-src blob:; img-src 'self' data:",
        nonce
    );
    let headers = vec![
        (
            "Content-Type".to_string(),
            "text/html; charset=utf-8".to_string(),
        ),
        ("Cache-Control".to_string(), "no-store".to_string()),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Referrer-Policy".to_string(), "no-referrer".to_string()),
        ("Content-Security-Policy".to_string(), csp),
        ("Content-Length".to_string(), html.len().to_string()),
    ];
    write_all(stream, build_head("200 OK", &headers).as_bytes());
    write_all(stream, html.as_bytes());
}

fn handle_hls_js(stream: &mut TcpStream) {
    // Upstream could 500 when hls.js was missing from node_modules; the
    // vendored bytes are embedded at compile time, so that branch cannot
    // occur here.
    let headers = vec![
        (
            "Content-Type".to_string(),
            "application/javascript".to_string(),
        ),
        (
            "Cache-Control".to_string(),
            "private, max-age=86400".to_string(),
        ),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Content-Length".to_string(), HLS_JS.len().to_string()),
    ];
    write_all(stream, build_head("200 OK", &headers).as_bytes());
    write_all(stream, HLS_JS);
}

/// Classify a nonblocking peek result: true means the client is gone.
/// Ok(0) is a clean EOF (peer sent FIN), a hard error such as
/// ConnectionReset also means gone, while WouldBlock (no data pending
/// on a still-open socket) and Ok(n>0) (unexpected pipelined bytes)
/// mean the client is alive. Factored pure for unit tests.
fn peek_is_disconnected(result: &std::io::Result<usize>) -> bool {
    match result {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
        Err(_) => true,
    }
}

/// Prompt client-disconnect check between streamed chunks (upstream
/// destroys the upstream request on res close immediately; a handler
/// otherwise only notices at the next write). Uses a try_clone of the
/// client socket: set nonblocking, peek 1 byte, then ALWAYS restore
/// blocking mode because O_NONBLOCK is a property of the shared open
/// file description across dup/clone, so leaving it set would make
/// subsequent writes on the original stream nonblocking. On Linux a
/// closed loopback peer yields Ok(0) (FIN) or a reset error; an open
/// idle peer yields WouldBlock. Caveat, accepted: a client that
/// half-closes its write side while still reading would peek as EOF
/// and be treated as gone; HTTP fetch/XHR clients (the only clients
/// of this server) do not half-close before the response completes.
/// If the toggle itself fails we report alive and fall back to the
/// bounded write-error detection in the chunk loops.
fn client_disconnected(peek_stream: &TcpStream) -> bool {
    if peek_stream.set_nonblocking(true).is_err() {
        return false;
    }
    let result = peek_stream.peek(&mut [0u8; 1]);
    let _ = peek_stream.set_nonblocking(false);
    peek_is_disconnected(&result)
}

/// Drain up to cap bytes from a reader, returning how many were read.
/// Used to discard redirect bodies before following the hop (upstream
/// proxyRes.resume() parity, for connection reuse); stops early at
/// EOF, on error, or once cap is reached (a chunk may overshoot the
/// cap by less than one buffer).
fn drain_bounded<R: Read>(reader: &mut R, cap: usize) -> usize {
    let mut buf = [0u8; 8192];
    let mut total: usize = 0;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if total >= cap {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    total
}

fn drain_redirect_body(resp: &mut reqwest::blocking::Response) {
    let _ = drain_bounded(resp, REDIRECT_DRAIN_CAP);
}

fn handle_proxy(
    stream: &mut TcpStream,
    shared: &HandlerShared,
    target: &str,
    range_header: Option<&str>,
) {
    // Clone the serve-thread-built client Arc out of the slot; this
    // handler runs on a dedicated std thread, so send/drop here are
    // outside any async runtime. None means the serve-thread build
    // failed at startup: answer 502 like an upstream connect failure.
    let client = {
        let slot = shared.client.lock().unwrap_or_else(|p| p.into_inner());
        slot.clone()
    };
    let client = match client {
        Some(c) => c,
        None => {
            write_empty(stream, 502);
            return;
        }
    };
    // Clone for disconnect peeks between chunks; None disables the
    // peek (write-error detection still applies, bounded by the
    // proxy total timeout).
    let peek_stream = stream.try_clone().ok();
    let mut current = target.to_string();
    let mut hops: usize = 0;
    loop {
        let validated = match (shared.guard)(&current) {
            Ok(u) => u,
            Err(_) => {
                write_empty(stream, 403);
                return;
            }
        };
        // Snapshot per hop like upstream re-reading its globals in the
        // recursive proxyRequest call.
        let (referer, user_agent) = match snapshot_session(shared) {
            Some(s) => (s.referer, s.user_agent),
            None => (format!("{}/", BASE_URL), USER_AGENT.to_string()),
        };
        let mut req = client
            .get(validated.clone())
            .header("User-Agent", user_agent)
            .header("Referer", referer)
            .header("Accept", "*/*")
            .header("Accept-Encoding", "identity");
        if let Some(r) = range_header {
            if !r.is_empty() {
                req = req.header("Range", r);
            }
        }
        let mut resp = match req.send() {
            Ok(r) => r,
            Err(_) => {
                write_empty(stream, 502);
                return;
            }
        };
        let status = resp.status().as_u16();

        if (300..400).contains(&status) && hops < MAX_REDIRECT_HOPS {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_string());
            if let Some(loc) = location {
                match validated.join(&loc) {
                    Ok(next) => {
                        // Discard the redirect body (bounded) before
                        // following, mirroring upstream resume() so the
                        // connection can return to the pool for reuse.
                        drain_redirect_body(&mut resp);
                        current = next.to_string();
                        hops += 1;
                        continue;
                    }
                    Err(_) => {
                        write_empty(stream, 502);
                        return;
                    }
                }
            }
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let playlist = is_playlist(&validated, &content_type);

        if playlist && status == 200 {
            // Buffer with the upstream cumulative cap before any header
            // is sent, so oversize/failed reads still answer a clean 502.
            let mut bytes: Vec<u8> = Vec::new();
            let mut buf = [0u8; 16384];
            loop {
                match resp.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if bytes.len() + n > MAX_TEXT_BYTES {
                            write_empty(stream, 502);
                            return;
                        }
                        bytes.extend_from_slice(&buf[..n]);
                        // Abandon promptly if the client went away
                        // mid-buffer (resp drops with this return).
                        if peek_stream.as_ref().is_some_and(|s| client_disconnected(s)) {
                            return;
                        }
                    }
                    Err(_) => {
                        write_empty(stream, 502);
                        return;
                    }
                }
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let out = match process_playlist_text(&text, &current, &shared.token) {
                Ok(o) => o,
                Err(_) => {
                    write_empty(stream, 502);
                    return;
                }
            };
            let headers = vec![
                (
                    "Content-Type".to_string(),
                    "application/vnd.apple.mpegurl".to_string(),
                ),
                ("Cache-Control".to_string(), "no-store".to_string()),
                ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                ("Content-Length".to_string(), out.len().to_string()),
            ];
            write_all(stream, build_head("200 OK", &headers).as_bytes());
            write_all(stream, out.as_bytes());
            return;
        }

        // Non-playlist: whitelisted pass-through headers only, upstream
        // status preserved, body streamed through.
        let mut headers = passthrough_headers(resp.headers());
        headers.push(("Cache-Control".to_string(), "no-store".to_string()));
        headers.push(("X-Content-Type-Options".to_string(), "nosniff".to_string()));
        let reason = resp.status().canonical_reason().unwrap_or("");
        let status_line = if reason.is_empty() {
            format!("{}", status)
        } else {
            format!("{} {}", status, reason)
        };
        write_all(stream, build_head(&status_line, &headers).as_bytes());
        let mut buf = [0u8; 16384];
        loop {
            match resp.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    // Between chunks: notice a vanished client now
                    // instead of at the next write (or the total
                    // timeout), dropping resp promptly like upstream
                    // destroying the upstream request on res close.
                    if peek_stream.as_ref().is_some_and(|s| client_disconnected(s)) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = stream.flush();
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn allow_any_http_url(url_str: &str) -> Result<reqwest::Url, String> {
        let u = reqwest::Url::parse(url_str).map_err(|_| "Invalid url".to_string())?;
        if u.scheme() != "https" && u.scheme() != "http" {
            return Err("Blocked protocol".to_string());
        }
        Ok(u)
    }

    fn raw_http(port: u16, request: &str) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).expect("read response");
        out
    }

    fn split_head_body(resp: &[u8]) -> (String, &[u8]) {
        let pos = resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header terminator");
        (
            String::from_utf8_lossy(&resp[..pos]).into_owned(),
            &resp[pos + 4..],
        )
    }

    struct StubUpstream {
        port: u16,
        captured: Arc<Mutex<Vec<String>>>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl StubUpstream {
        fn stop(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn start_stub_upstream() -> StubUpstream {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = captured.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = stop.clone();
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut handled = 0;
            while !stop_srv.load(Ordering::SeqCst) && handled < 24 && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut req_bytes: Vec<u8> = Vec::new();
                        let mut buf = [0u8; 4096];
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    req_bytes.extend_from_slice(&buf[..n]);
                                    if req_bytes.windows(4).any(|w| w == [13, 10, 13, 10]) {
                                        break;
                                    }
                                }
                            }
                        }
                        // Drain pipelined bytes briefly so closing cannot
                        // RST away the reply (downloads.rs stub pattern).
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => continue,
                            }
                        }
                        let req = String::from_utf8_lossy(&req_bytes).into_owned();
                        captured_srv.lock().unwrap().push(req.clone());
                        let path = req
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("")
                            .split('?')
                            .next()
                            .unwrap_or("")
                            .to_string();
                        let respond = |status_line: &str,
                                       headers: &[(String, String)],
                                       body: &[u8]|
                         -> Vec<u8> {
                            let mut resp: Vec<u8> = Vec::new();
                            resp.extend_from_slice(
                                format!("HTTP/1.1 {}\r\n", status_line).as_bytes(),
                            );
                            for (k, v) in headers {
                                resp.extend_from_slice(format!("{}: {}\r\n", k, v).as_bytes());
                            }
                            resp.extend_from_slice(
                                format!("Content-Length: {}\r\n", body.len()).as_bytes(),
                            );
                            resp.extend_from_slice(b"Connection: close\r\n\r\n");
                            resp.extend_from_slice(body);
                            resp
                        };
                        let resp: Vec<u8> = if path.starts_with("/redir") {
                            respond(
                                "302 Found",
                                &[("Location".to_string(), "/master.m3u8".to_string())],
                                b"",
                            )
                        } else if path == "/master.m3u8" {
                            let body = concat!(
                                "#EXTM3U\n",
                                "#EXT-X-VERSION:3\n",
                                "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin?kid=1&x=2\"\n",
                                "#EXT-X-STREAM-INF:BANDWIDTH=800000\n",
                                "variant/low.m3u8?token=abc&exp=9\n",
                                "#EXTINF:8.0,\n",
                                "seg-1.ts?token=abc&exp=9\n",
                                "https://cdn.example.com/abs/seg-2.ts?token=z\n",
                                "../shared/seg-3.ts\n",
                                "\n",
                                "#EXT-X-ENDLIST\n"
                            );
                            respond(
                                "200 OK",
                                &[
                                    (
                                        "Content-Type".to_string(),
                                        "application/vnd.apple.mpegurl".to_string(),
                                    ),
                                    ("X-Upstream-Secret".to_string(), "nope".to_string()),
                                ],
                                body.as_bytes(),
                            )
                        } else if path == "/variant/low.m3u8" {
                            respond(
                                "200 OK",
                                &[(
                                    "Content-Type".to_string(),
                                    "application/x-mpegURL".to_string(),
                                )],
                                b"#EXTM3U\nseg-1.ts\n",
                            )
                        } else if path == "/plain.m3u8" {
                            respond(
                                "200 OK",
                                &[(
                                    "Content-Type".to_string(),
                                    "application/vnd.apple.mpegurl".to_string(),
                                )],
                                b"not a playlist\nseg-1.ts\n",
                            )
                        } else if path == "/key.bin" {
                            respond(
                                "200 OK",
                                &[(
                                    "Content-Type".to_string(),
                                    "application/octet-stream".to_string(),
                                )],
                                b"KEYBYTES",
                            )
                        } else {
                            // Segment endpoint; honours a simple Range when present.
                            let body: &[u8] = b"SEGMENT-BYTES!";
                            let range_pos = req.to_lowercase().find("range: bytes=");
                            let mut hdrs: Vec<(String, String)> = vec![
                                ("Content-Type".to_string(), "video/MP2T".to_string()),
                                ("ETag".to_string(), "\"abc123\"".to_string()),
                                (
                                    "Last-Modified".to_string(),
                                    "Wed, 01 Jan 2025 00:00:00 GMT".to_string(),
                                ),
                                ("X-Secret".to_string(), "leak-me".to_string()),
                                (
                                    "Cache-Control".to_string(),
                                    "public, max-age=999".to_string(),
                                ),
                            ];
                            match range_pos {
                                Some(p) => {
                                    let spec = &req[p + "range: bytes=".len()..];
                                    let spec = spec.lines().next().unwrap_or("");
                                    let parts: Vec<&str> = spec.split('-').collect();
                                    let start: usize = parts[0].trim().parse().unwrap_or(0);
                                    let end: usize = parts
                                        .get(1)
                                        .and_then(|e| e.trim().parse().ok())
                                        .unwrap_or(body.len() - 1);
                                    let slice = &body[start..=end.min(body.len() - 1)];
                                    hdrs.push((
                                        "Content-Range".to_string(),
                                        format!("bytes {}-{}/{}", start, end, body.len()),
                                    ));
                                    hdrs.push(("Accept-Ranges".to_string(), "bytes".to_string()));
                                    respond("206 Partial Content", &hdrs, slice)
                                }
                                None => respond("200 OK", &hdrs, body),
                            }
                        };
                        let _ = stream.write_all(&resp);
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
        StubUpstream {
            port,
            captured,
            stop,
            handle: Some(handle),
        }
    }

    #[test]
    fn proxy_path_encode_decode_roundtrip() {
        let target = "https://cdn.example.com/a b/seg.ts?token=a+b&x=1&y=%2F#frag";
        let proxied = proxied_url("tok123", target);
        assert!(
            proxied.starts_with("/proxy?t=tok123&url="),
            "got: {proxied}"
        );
        let query = proxied.split('?').nth(1).unwrap();
        let params = parse_query(query);
        assert_eq!(query_get(&params, "t"), Some("tok123"));
        assert_eq!(query_get(&params, "url"), Some(target));
        // JS encodeURIComponent unreserved set passes through untouched.
        assert_eq!(encode_uri_component("!'()*~-_.aZ09"), "!'()*~-_.aZ09");
        assert_eq!(
            encode_uri_component("https://x/y?z=1&w=2"),
            "https%3A%2F%2Fx%2Fy%3Fz%3D1%26w%3D2"
        );
        // URLSearchParams semantics: raw '+' decodes to space.
        assert_eq!(decode_query_component("a+b"), "a b");
        assert_eq!(decode_query_component("a%2Bb"), "a+b");
        // Non-ASCII: UTF-8 bytes percent-encoded, roundtrips exactly.
        let e_acute = "\u{00e9}";
        assert_eq!(encode_uri_component(e_acute), "%C3%A9");
        assert_eq!(decode_query_component("%C3%A9"), e_acute);
        let uni_target = format!("https://x/caf{}/seg.ts?x={}", e_acute, e_acute);
        let uni_query = proxied_url("tok123", &uni_target)
            .split('?')
            .nth(1)
            .unwrap()
            .to_string();
        assert!(uni_query.contains("%C3%A9"), "got: {uni_query}");
        assert_eq!(
            query_get(&parse_query(&uni_query), "url"),
            Some(uni_target.as_str())
        );
    }

    #[test]
    fn rewrite_playlist_cases() {
        let tok = "TOK";
        let base = "https://cdn.example.com/hls/master.m3u8?exp=9";
        let enc = |abs: &str| proxied_url(tok, abs);

        // Relative segment.
        let out = rewrite_playlist("#EXTM3U\nseg-1.ts\n", base, tok).unwrap();
        assert_eq!(
            out,
            format!("#EXTM3U\n{}\n", enc("https://cdn.example.com/hls/seg-1.ts"))
        );

        // Nested path and parent traversal.
        let out = rewrite_playlist("sub/v.m3u8\n../shared/s.ts\n", base, tok).unwrap();
        assert_eq!(
            out,
            format!(
                "{}\n{}\n",
                enc("https://cdn.example.com/hls/sub/v.m3u8"),
                enc("https://cdn.example.com/shared/s.ts")
            )
        );

        // Absolute URL.
        let out = rewrite_playlist("https://other.net/x.ts?a=1&b=2\n", base, tok).unwrap();
        assert_eq!(out, format!("{}\n", enc("https://other.net/x.ts?a=1&b=2")));

        // Query strings preserved inside the encoded target.
        let out = rewrite_playlist("seg.ts?token=abc&exp=9\n", base, tok).unwrap();
        assert_eq!(
            out,
            format!(
                "{}\n",
                enc("https://cdn.example.com/hls/seg.ts?token=abc&exp=9")
            )
        );
        let params = parse_query(out.trim().split('?').nth(1).unwrap());
        assert_eq!(
            query_get(&params, "url"),
            Some("https://cdn.example.com/hls/seg.ts?token=abc&exp=9")
        );

        // EXT-X-KEY URI=, plus another URI= tag on the same line.
        let line = "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin?kid=1\",IV=0x1\n#EXT-X-MEDIA:URI=\"audio.m3u8\",NAME=\"a\"\n";
        let out = rewrite_playlist(line, base, tok).unwrap();
        assert!(
            out.contains(&format!(
                "URI=\"{}\"",
                enc("https://cdn.example.com/hls/key.bin?kid=1")
            )),
            "got: {out}"
        );
        assert!(
            out.contains(&format!(
                "URI=\"{}\"",
                enc("https://cdn.example.com/hls/audio.m3u8")
            )),
            "got: {out}"
        );

        // Empty URI="" is not rewritten (upstream regex needs 1+ chars).
        let out = rewrite_playlist("#EXT-X-KEY:URI=\"\"\n", base, tok).unwrap();
        assert_eq!(out, "#EXT-X-KEY:URI=\"\"\n");

        // Comments without URI, blank lines, CRLF normalisation.
        let out = rewrite_playlist("#EXTM3U\r\n\r\n#EXTINF:8.0,\r\nseg.ts\r\n", base, tok).unwrap();
        assert_eq!(
            out,
            format!(
                "#EXTM3U\n\n#EXTINF:8.0,\n{}\n",
                enc("https://cdn.example.com/hls/seg.ts")
            )
        );
        assert!(!out.contains('\r'));

        // Whitespace-only line preserved; segment line trimmed before resolving.
        let out = rewrite_playlist("  \n  seg.ts \n", base, tok).unwrap();
        assert_eq!(
            out,
            format!("  \n{}\n", enc("https://cdn.example.com/hls/seg.ts"))
        );

        // Unresolvable base fails (caller answers 502).
        assert!(rewrite_playlist("seg.ts\n", "not a url", tok).is_err());
    }

    #[test]
    fn process_playlist_text_non_extm3u_passthrough() {
        let text = "not a playlist\nseg-1.ts\n";
        assert_eq!(
            process_playlist_text(text, "https://x/master.m3u8", "T").unwrap(),
            text
        );
        // Leading whitespace before #EXTM3U still rewrites (upstream trimStart).
        let out =
            process_playlist_text("  #EXTM3U\nseg.ts\n", "https://x/master.m3u8", "T").unwrap();
        assert!(out.contains("/proxy?t=T&url="), "got: {out}");
    }

    #[test]
    fn is_playlist_detection_cases() {
        let u = |s: &str| reqwest::Url::parse(s).unwrap();
        assert!(is_playlist(&u("https://x/master.m3u8"), ""));
        assert!(is_playlist(&u("https://x/master.M3U8?token=1"), ""));
        assert!(is_playlist(&u("https://x/seg.ts?next=.m3u8?"), ""));
        assert!(!is_playlist(&u("https://x/master.m3u8foo"), ""));
        assert!(!is_playlist(&u("https://x/seg.ts"), ""));
        assert!(is_playlist(
            &u("https://x/seg.ts"),
            "application/vnd.apple.mpegURL"
        ));
        assert!(!is_playlist(&u("https://x/seg.ts"), "video/mp2t"));
    }

    #[test]
    fn passthrough_headers_whitelist_only() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("content-type", "video/mp2t".parse().unwrap());
        h.insert("content-length", "14".parse().unwrap());
        h.insert("content-range", "bytes 0-1/14".parse().unwrap());
        h.insert("accept-ranges", "bytes".parse().unwrap());
        h.insert(
            "last-modified",
            "Wed, 01 Jan 2025 00:00:00 GMT".parse().unwrap(),
        );
        h.insert("etag", "\"e1\"".parse().unwrap());
        h.insert("x-secret", "leak-me".parse().unwrap());
        h.insert("set-cookie", "a=b".parse().unwrap());
        h.insert("cache-control", "public".parse().unwrap());
        h.insert("location", "https://evil.example/".parse().unwrap());
        let got = passthrough_headers(&h);
        assert_eq!(
            got,
            vec![
                ("Content-Type".to_string(), "video/mp2t".to_string()),
                ("Content-Length".to_string(), "14".to_string()),
                ("Content-Range".to_string(), "bytes 0-1/14".to_string()),
                ("Accept-Ranges".to_string(), "bytes".to_string()),
                (
                    "Last-Modified".to_string(),
                    "Wed, 01 Jan 2025 00:00:00 GMT".to_string()
                ),
                ("ETag".to_string(), "\"e1\"".to_string()),
            ]
        );
    }

    #[test]
    fn blocking_ssrf_guard_cases() {
        assert_eq!(
            assert_public_url_blocking("https://127.0.0.1/x.m3u8").unwrap_err(),
            "Blocked address"
        );
        assert_eq!(
            assert_public_url_blocking("https://[::1]/x").unwrap_err(),
            "Blocked address"
        );
        assert_eq!(
            assert_public_url_blocking("https://10.0.0.5/x").unwrap_err(),
            "Blocked address"
        );
        assert_eq!(
            assert_public_url_blocking("https://localhost/x").unwrap_err(),
            "Blocked address"
        );
        assert_eq!(
            assert_public_url_blocking("https://sub.localhost/x").unwrap_err(),
            "Blocked address"
        );
        assert_eq!(
            assert_public_url_blocking("ftp://8.8.8.8/x").unwrap_err(),
            "Blocked protocol"
        );
        assert_eq!(
            assert_public_url_blocking("not a url").unwrap_err(),
            "Invalid url"
        );
        // Public IP literal: allowed without any DNS lookup.
        assert!(assert_public_url_blocking("https://8.8.8.8/master.m3u8").is_ok());
    }

    #[test]
    fn prepare_session_validation_and_defaults() {
        // Empty and non-http(s) stream URLs rejected before anything starts.
        let empty = HianimePlayerArgs::default();
        assert_eq!(prepare_session(&empty).unwrap_err(), "Invalid url");
        let ftp = HianimePlayerArgs {
            stream_url: Some("ftp://x/y.m3u8".to_string()),
            ..Default::default()
        };
        assert_eq!(prepare_session(&ftp).unwrap_err(), "Blocked protocol");

        let ok = HianimePlayerArgs {
            stream_url: Some("https://cdn.example.com/master.m3u8".to_string()),
            subtitles: vec![SubtitleArg {
                url: "https://cdn.example.com/en.vtt".to_string(),
                label: None,
                lang: None,
            }],
            subtitle: Some("https://cdn.example.com/ignored.vtt".to_string()),
            referer: None,
            start_time: Some(serde_json::json!(12.5)),
        };
        let s = prepare_session(&ok).unwrap();
        assert_eq!(s.referer, "https://hianime.at/");
        assert_eq!(s.user_agent, USER_AGENT);
        assert_eq!(s.start_time, 12.5);
        // Vec subtitles win over the scalar fallback; label defaults.
        assert_eq!(s.subtitles.len(), 1);
        assert_eq!(s.subtitles[0].label, "Subtitles");
        assert_eq!(s.subtitles[0].lang, None);

        // Scalar subtitle synthesises one entry when the list is empty.
        let scalar = HianimePlayerArgs {
            stream_url: Some("https://cdn.example.com/m.m3u8".to_string()),
            subtitle: Some("https://cdn.example.com/one.vtt".to_string()),
            ..Default::default()
        };
        let s = prepare_session(&scalar).unwrap();
        assert_eq!(s.subtitles.len(), 1);
        assert_eq!(s.subtitles[0].url, "https://cdn.example.com/one.vtt");
        assert_eq!(s.start_time, 0.0);

        // Out-of-range startTime falls back to 0 (upstream asPosInt).
        let bad_start = HianimePlayerArgs {
            stream_url: Some("https://cdn.example.com/m.m3u8".to_string()),
            start_time: Some(serde_json::json!(-5)),
            ..Default::default()
        };
        assert_eq!(prepare_session(&bad_start).unwrap().start_time, 0.0);
    }

    #[test]
    fn player_html_escaping_and_shape() {
        let session = Session {
            stream_url: "https://cdn.example.com/m.m3u8?x=</script><script>alert(1)</script>"
                .to_string(),
            subtitles: vec![
                SubtitleOut {
                    url: "https://cdn.example.com/a.vtt".to_string(),
                    label: "Bad\"><script>alert(2)</script>".to_string(),
                    lang: Some("e\"n".to_string()),
                },
                SubtitleOut {
                    url: "https://cdn.example.com/b.vtt".to_string(),
                    label: "Second".to_string(),
                    lang: None,
                },
            ],
            referer: "https://embed.example/".to_string(),
            user_agent: USER_AGENT.to_string(),
            start_time: 7.0,
        };
        let html = player_page_html(Some(&session), "TOK", "NONCE123");
        // Video element + vendored script + inline hls bootstrap, upstream shape.
        assert!(
            html.contains("<video id=\"v\" controls playsinline autoplay>"),
            "got: {html}"
        );
        assert!(html.contains("<script nonce=\"NONCE123\" src=\"/hls.js?t=TOK\"></script>"));
        assert!(html.contains("new Hls({autoStartLoad:false})"));
        assert!(html.contains("Hls.Events.MANIFEST_PARSED"));
        assert!(html.contains("hls.startLevel=hls.levels.length-1;"));
        assert!(html.contains("hls.startLoad(startTime>0?startTime:-1);"));
        assert!(html.contains("const startTime=7;"));
        // No script breakout from the hostile stream URL or label: the
        // JSON source escapes '<' and attribute values escape quotes.
        assert!(!html.contains("</script><script>alert(1)"));
        assert!(!html.contains("alert(2)</script>"));
        // The stream URL reaches the page only as an encodeURIComponent
        // proxy target, so its angle brackets arrive percent-encoded.
        assert!(html.contains("%3C%2Fscript%3E%3Cscript%3E"));
        assert!(html.contains("Bad&quot;&gt;&lt;script&gt;"));
        assert!(html.contains("srclang=\"e&quot;n\""));
        // Subtitle tracks via proxy; only the first is default.
        assert_eq!(html.matches("kind=\"subtitles\"").count(), 2);
        assert_eq!(html.matches("default>").count(), 1);
        assert!(html.contains(&escape_html_attr(&proxied_url(
            "TOK",
            "https://cdn.example.com/b.vtt"
        ))));

        // No session: upstream served an empty src page.
        let bare = player_page_html(None, "TOK", "N");
        assert!(bare.contains("const src=\"/proxy?t=TOK&url=\";"));
        assert!(!bare.contains("<track"));
    }

    #[test]
    fn token_eq_cases() {
        assert!(token_eq("abc-123", "abc-123"));
        assert!(!token_eq("abc-123", "abc-124"));
        assert!(!token_eq("short", "shorter"));
        assert!(!token_eq("", "x"));
        assert!(token_eq("", ""));
    }

    #[test]
    fn mint_inner_twice_inside_async_runtime_does_not_touch_blocking_client() {
        // Regression for the live tokio-worker panic: hianime_player_url
        // is an async command, and building a reqwest::blocking Client
        // on its worker thread panicked (debug builds) leaving the
        // invoke unsettled. The mint core (store + ensure + URL) must
        // be tokio-safe; the blocking client is built on the serve
        // thread. Honest coverage: this exercises mint_player_url
        // twice inside a runtime context and dropping the state there.
        // It does not exercise the command's async SSRF asserts (those
        // run before mint in the live command; the async guard is
        // covered by the resolver tests) nor a proxied fetch (covered
        // by the integration test below via the serve-thread client).
        let player_url = tauri::async_runtime::block_on(async move {
            let state = HianimeServerState::new();
            let mut urls = Vec::new();
            for _ in 0..2 {
                let session = prepare_session(&HianimePlayerArgs {
                    stream_url: Some("https://example.com/master.m3u8".to_string()),
                    ..Default::default()
                })
                .expect("prepare example session");
                let out = state.mint_player_url(session);
                assert!(out.ok, "mint failed: {:?}", out.error);
                urls.push(out.player_url.expect("playerUrl"));
            }
            assert!(urls[0].contains("&s=1"), "{}", urls[0]);
            assert!(urls[1].contains("&s=2"), "{}", urls[1]);
            let authority_of = |u: &str| u.split("/player").next().unwrap().to_string();
            assert_eq!(authority_of(&urls[0]), authority_of(&urls[1]));
            // Dropping the whole state on this async thread must not
            // panic or hang: the state holds no blocking Client (the
            // serve thread owns the client slot via HandlerShared).
            drop(state);
            urls[1].clone()
        });
        // The serve thread survives the state drop on the async thread
        // (it owns HandlerShared including the client slot), so the
        // generation-2 player page still serves.
        let rest = player_url.strip_prefix("http://").expect("http player url");
        let (authority, path_query) = rest.split_once('/').expect("player path");
        let resp = raw_http(
            authority
                .rsplit(':')
                .next()
                .unwrap()
                .parse::<u16>()
                .unwrap(),
            &format!(
                "GET /{} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                path_query, authority
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 200"),
            "player after async drop: {}",
            String::from_utf8_lossy(&resp)
        );
        assert!(String::from_utf8_lossy(&resp).contains("<video id=\"v\""));
    }

    #[test]
    fn peek_classification_and_redirect_drain_pure_logic() {
        use std::io::{Cursor, ErrorKind};
        // Peek verdicts: EOF/reset gone, WouldBlock/data alive.
        assert!(peek_is_disconnected(&Ok(0)));
        assert!(!peek_is_disconnected(&Ok(1)));
        assert!(!peek_is_disconnected(&Err(std::io::Error::from(
            ErrorKind::WouldBlock
        ))));
        assert!(peek_is_disconnected(&Err(std::io::Error::from(
            ErrorKind::ConnectionReset
        ))));
        assert!(peek_is_disconnected(&Err(std::io::Error::from(
            ErrorKind::BrokenPipe
        ))));
        // Bounded drain: short body drains fully to EOF.
        let mut short = Cursor::new(vec![7u8; 100]);
        assert_eq!(drain_bounded(&mut short, REDIRECT_DRAIN_CAP), 100);
        assert_eq!(short.position(), 100);
        //exactly at cap drains to cap (in 8K chunks 65536 is a multiple).
        let mut exact = Cursor::new(vec![7u8; REDIRECT_DRAIN_CAP]);
        assert_eq!(
            drain_bounded(&mut exact, REDIRECT_DRAIN_CAP),
            REDIRECT_DRAIN_CAP
        );
        // Over cap: stops at >= cap (overshoot < one 8K buffer), leaving bytes.
        let mut long = Cursor::new(vec![7u8; 200_000]);
        let drained = drain_bounded(&mut long, REDIRECT_DRAIN_CAP);
        assert!(drained >= REDIRECT_DRAIN_CAP, "drained={drained}");
        assert!(drained < REDIRECT_DRAIN_CAP + 8192, "drained={drained}");
        assert_eq!(long.position() as usize, drained);
        assert!(long.position() < 200_000, "must stop at cap, not EOF");
    }

    #[test]
    fn integration_player_hls_and_proxy_over_stub_upstream() {
        let stub = start_stub_upstream();
        let mut state = HianimeServerState::new();
        // The stub lives on loopback, which the production guard rejects;
        // inject the scheme-only guard for this test server only.
        state.guard = allow_any_http_url;
        let master = format!("http://127.0.0.1:{}/master.m3u8?token=master", stub.port);
        let session = Session {
            stream_url: master.clone(),
            subtitles: vec![SubtitleOut {
                url: format!("http://127.0.0.1:{}/subs.vtt", stub.port),
                label: "English".to_string(),
                lang: Some("en".to_string()),
            }],
            referer: format!("http://127.0.0.1:{}/embed/", stub.port),
            user_agent: USER_AGENT.to_string(),
            start_time: 0.0,
        };
        let generation = state.store_session(session);
        assert_eq!(generation, 1);
        let port = state
            .ensure_server()
            .expect("server starts on ephemeral port");
        assert!(port > 0);
        let token = state.server_token.clone();
        let host = format!("127.0.0.1:{}", port);

        // No token -> upstream 403 with empty body.
        let resp = raw_http(
            port,
            &format!(
                "GET /player HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                host
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 403"),
            "got: {}",
            String::from_utf8_lossy(&resp)
        );
        let (_, body) = split_head_body(&resp);
        assert!(body.is_empty());

        // Wrong Host (DNS-rebinding shape) -> 403 even with the token.
        let resp = raw_http(
            port,
            &format!(
                "GET /player?t={} HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n",
                token
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 403"),
            "got: {}",
            String::from_utf8_lossy(&resp)
        );

        // Non-GET (HEAD) -> upstream 403 as well.
        let resp = raw_http(
            port,
            &format!(
                "HEAD /player?t={} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                token, host
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 403"),
            "got: {}",
            String::from_utf8_lossy(&resp)
        );

        // Stale session generation -> 403; current generation -> 200 page.
        let resp = raw_http(
            port,
            &format!(
                "GET /player?t={}&s=99 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                token, host
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 403"),
            "stale s: {}",
            String::from_utf8_lossy(&resp)
        );

        let resp = raw_http(
            port,
            &format!(
                "GET /player?t={}&s={} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                token, generation, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        let head_lower = head.to_lowercase();
        assert!(head.starts_with("HTTP/1.1 200"), "got: {head}");
        assert!(
            head_lower.contains("content-type: text/html; charset=utf-8"),
            "got: {head}"
        );
        assert!(
            head_lower.contains("cache-control: no-store"),
            "got: {head}"
        );
        assert!(
            head_lower.contains("content-security-policy:"),
            "got: {head}"
        );
        let html = String::from_utf8_lossy(body).into_owned();
        assert!(html.contains("<video id=\"v\""), "got: {html}");
        assert!(
            html.contains(&format!("src=\"/hls.js?t={}\"", token)),
            "got: {html}"
        );
        assert!(html.contains("label=\"English\""), "got: {html}");
        assert!(html.contains(&encode_uri_component(&master)), "got: {html}");
        // CSP nonce in the header matches the nonce in the page scripts.
        let nonce_marker = "'nonce-";
        let nstart = head.find(nonce_marker).expect("csp nonce") + nonce_marker.len();
        let nonce_end = head[nstart..].find('\'').expect("nonce end") + nstart;
        let nonce = &head[nstart..nonce_end];
        assert!(
            html.contains(&format!("nonce=\"{}\"", nonce)),
            "got: {html}"
        );

        // /hls.js serves the vendored bytes verbatim with upstream headers.
        let resp = raw_http(
            port,
            &format!(
                "GET /hls.js?t={} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                token, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        assert!(head.starts_with("HTTP/1.1 200"), "got: {head}");
        assert!(
            head.to_lowercase()
                .contains("content-type: application/javascript"),
            "got: {head}"
        );
        assert!(
            head.to_lowercase()
                .contains("cache-control: private, max-age=86400"),
            "got: {head}"
        );
        assert_eq!(body, HLS_JS);
        assert!(body.len() > 100_000, "vendored hls.js unexpectedly small");

        // /proxy without url -> upstream 400.
        let resp = raw_http(
            port,
            &format!(
                "GET /proxy?t={} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                token, host
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 400"),
            "got: {}",
            String::from_utf8_lossy(&resp)
        );

        // Unknown route -> 404; SSRF-blocked target goes through the
        // injected guard here, so use the scheme check via ftp target.
        let resp = raw_http(
            port,
            &format!(
                "GET /nope?t={} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                token, host
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 404"),
            "got: {}",
            String::from_utf8_lossy(&resp)
        );
        let ftp = proxied_url(&token, "ftp://127.0.0.1/x.ts");
        let resp = raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                ftp, host
            ),
        );
        assert!(
            resp.starts_with(b"HTTP/1.1 403"),
            "got: {}",
            String::from_utf8_lossy(&resp)
        );

        // Playlist through the proxy: rewritten to local proxy URLs.
        let playlist_path = proxied_url(&token, &master);
        let resp = raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                playlist_path, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        assert!(head.starts_with("HTTP/1.1 200"), "got: {head}");
        assert!(
            head.to_lowercase()
                .contains("content-type: application/vnd.apple.mpegurl"),
            "got: {head}"
        );
        assert!(
            head.to_lowercase().contains("cache-control: no-store"),
            "got: {head}"
        );
        assert!(
            !head.to_lowercase().contains("x-upstream-secret"),
            "got: {head}"
        );
        let playlist = String::from_utf8_lossy(body).into_owned();
        let expect_abs = [
            format!("http://127.0.0.1:{}/key.bin?kid=1&x=2", stub.port),
            format!(
                "http://127.0.0.1:{}/variant/low.m3u8?token=abc&exp=9",
                stub.port
            ),
            format!("http://127.0.0.1:{}/seg-1.ts?token=abc&exp=9", stub.port),
            "https://cdn.example.com/abs/seg-2.ts?token=z".to_string(),
            format!("http://127.0.0.1:{}/shared/seg-3.ts", stub.port),
        ];
        for abs in &expect_abs {
            assert!(
                playlist.contains(&proxied_url(&token, abs)),
                "playlist missing proxied {abs}: {playlist}"
            );
        }
        assert!(
            !playlist.contains("\nseg-1.ts"),
            "raw segment line leaked: {playlist}"
        );
        assert!(
            !playlist.contains("\nvariant/low.m3u8"),
            "raw variant line leaked: {playlist}"
        );

        // Fetch the rewritten segment URL exactly as a player would.
        let seg_line = playlist
            .lines()
            .find(|l| l.contains(&encode_uri_component("seg-1.ts")))
            .expect("segment line")
            .to_string();
        let resp = raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                seg_line, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        assert!(head.starts_with("HTTP/1.1 200"), "got: {head}");
        assert_eq!(body, b"SEGMENT-BYTES!");
        let head_lower = head.to_lowercase();
        assert!(
            head_lower.contains("content-type: video/mp2t"),
            "got: {head}"
        );
        assert!(head_lower.contains("etag:"), "got: {head}");
        assert!(
            head_lower.contains("cache-control: no-store"),
            "got: {head}"
        );
        assert!(!head_lower.contains("x-secret"), "whitelist leak: {head}");
        assert!(!head_lower.contains("leak-me"), "whitelist leak: {head}");

        // Range is forwarded to the upstream and 206 passes through.
        let range_path = proxied_url(&token, &format!("http://127.0.0.1:{}/seg-1.ts", stub.port));
        let resp = raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\nRange: bytes=2-5\r\nConnection: close\r\n\r\n",
                range_path, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        assert!(head.starts_with("HTTP/1.1 206"), "got: {head}");
        assert_eq!(body, b"GMEN");
        assert!(
            head.to_lowercase().contains("content-range: bytes 2-5/14"),
            "got: {head}"
        );

        // Redirect hop is followed (302 -> master) and then rewritten.
        let redir_path = proxied_url(
            &token,
            &format!("http://127.0.0.1:{}/redir.m3u8", stub.port),
        );
        let resp = raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                redir_path, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        assert!(head.starts_with("HTTP/1.1 200"), "got: {head}");
        let playlist = String::from_utf8_lossy(body).into_owned();
        assert!(
            playlist.contains(&proxied_url(&token, &expect_abs[2])),
            "got: {playlist}"
        );

        // Non-#EXTM3U playlist body passes through unchanged (still mpegurl).
        let plain_path = proxied_url(
            &token,
            &format!("http://127.0.0.1:{}/plain.m3u8", stub.port),
        );
        let resp = raw_http(
            port,
            &format!(
                "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                plain_path, host
            ),
        );
        let (head, body) = split_head_body(&resp);
        assert!(head.starts_with("HTTP/1.1 200"), "got: {head}");
        assert!(
            head.to_lowercase()
                .contains("content-type: application/vnd.apple.mpegurl"),
            "got: {head}"
        );
        assert_eq!(body, b"not a playlist\nseg-1.ts\n");

        // Upstream saw the spoofing header set on its requests.
        let captured = stub.captured.lock().unwrap().clone();
        assert!(!captured.is_empty());
        let joined = captured.join("\n---\n").to_lowercase();
        assert!(
            joined.contains("user-agent: mozilla/5.0"),
            "ua not forwarded: {joined}"
        );
        assert!(
            joined.contains("chrome/124.0.0.0"),
            "ua not forwarded: {joined}"
        );
        assert!(
            joined.contains(&format!("referer: http://127.0.0.1:{}/embed/", stub.port)),
            "referer not forwarded: {joined}"
        );
        assert!(
            joined.contains("accept-encoding: identity"),
            "encoding not forwarded: {joined}"
        );
        assert!(
            joined.contains("range: bytes=2-5"),
            "range not forwarded: {joined}"
        );

        stub.stop();
    }
}
