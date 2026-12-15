//! External-player commands (M3): port of upstream streambert
//! 'src/ipc/player.js' handlers "open-path-at-time" and
//! "open-stream-external", plus the path-validation and binary-resolution
//! helpers they use. Upstream source cloned at /tmp/opencode/streambert
//! (truelockmc/streambert); line citations in .nonstop/task-10-report.md.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::commands::player_webview::{PlayerState, StreamMeta};

// Extension allowlists, verbatim upstream (player.js:97-117).
pub const ALLOWED_MEDIA_EXTENSIONS: [&str; 9] = [
    ".mp4", ".mkv", ".avi", ".mov", ".webm", ".m4v", ".ts", ".m2ts", ".m3u8",
];
pub const ALLOWED_SUBTITLE_EXTENSIONS: [&str; 7] =
    [".srt", ".ass", ".ssa", ".vtt", ".sub", ".idx", ".sup"];

// Startup watch window for open-stream-external. Upstream uses 2500 ms
// (player.js tryLaunch setTimeout); mirrored exactly (see report: the task
// brief said ~1.5 s, upstream source governs).
const STREAM_WATCH: Duration = Duration::from_millis(2500);
const STREAM_POLL: Duration = Duration::from_millis(50);

// Bare-name -> resolved-path cache, mirroring upstream binCache
// (player.js:58 and 237+). Upstream only caches hits, never misses.
fn bin_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ext_lower(p: &Path) -> Option<String> {
    p.extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
}

/// Port of upstream validateMediaPath (player.js:121-134): extension
/// allowlist check on the given path, fs.realpathSync (here: canonicalize),
/// then a re-check of the extension on the resolved path.
pub fn validate_media_path(p: &str, allowed_exts: &[&str]) -> Option<PathBuf> {
    if p.is_empty() {
        return None;
    }
    let path = Path::new(p);
    let ext = ext_lower(path)?;
    if !allowed_exts.contains(&ext.as_str()) {
        return None;
    }
    let real = path.canonicalize().ok()?;
    let real_ext = ext_lower(&real)?;
    if !allowed_exts.contains(&real_ext.as_str()) {
        return None;
    }
    Some(real)
}

fn is_http_url(u: &str) -> bool {
    match tauri::Url::parse(u) {
        Ok(parsed) => {
            (parsed.scheme() == "http" || parsed.scheme() == "https") && parsed.host_str().is_some()
        }
        Err(_) => false,
    }
}

/// Title cleaner mirroring upstream: replace CR/LF with a space, cap 200
/// (player.js:232-233). JS slice counts UTF-16 units; chars are used here.
fn clean_title(title: &str) -> String {
    title
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .take(200)
        .collect()
}

// Per-platform candidate lists, verbatim upstream (player.js:172-188 and
// 333-348; identical in both handlers).
pub fn mpv_candidates() -> Vec<&'static str> {
    match std::env::consts::OS {
        "windows" => vec!["mpv", "C:\\Program Files\\mpv\\mpv.exe"],
        "macos" => vec!["/opt/homebrew/bin/mpv", "/usr/local/bin/mpv", "mpv"],
        _ => vec!["/usr/bin/mpv", "/usr/local/bin/mpv", "/snap/bin/mpv", "mpv"],
    }
}

pub fn vlc_candidates() -> Vec<&'static str> {
    match std::env::consts::OS {
        "windows" => vec![
            "C:\\Program Files\\VideoLAN\\VLC\\vlc.exe",
            "C:\\Program Files (x86)\\VideoLAN\\VLC\\vlc.exe",
            "vlc",
        ],
        "macos" => vec!["/Applications/VLC.app/Contents/MacOS/VLC", "vlc"],
        _ => vec!["/usr/bin/vlc", "/usr/local/bin/vlc", "/snap/bin/vlc", "vlc"],
    }
}

/// Port of upstream resolveBin (player.js:149-160, 237-252): absolute paths
/// are accepted only when they exist; bare names resolve through
/// which (where on Windows), first line of stdout.
fn resolve_bin(bin: &str) -> Option<String> {
    let path = Path::new(bin);
    if path.is_absolute() {
        return if path.exists() {
            Some(bin.to_string())
        } else {
            None
        };
    }
    let which_cmd = if std::env::consts::OS == "windows" {
        "where"
    } else {
        "which"
    };
    let output = Command::new(which_cmd).arg(bin).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_which_output(&stdout)
}

/// which/where stdout parsing: trim the WHOLE output first (a leading blank
/// line must not false-miss), then take the first line, trimmed.
fn parse_which_output(stdout: &str) -> Option<String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    let first = trimmed.lines().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}

/// resolveBin with the upstream binCache (open-stream-external only).
fn resolve_bin_cached(bin: &str) -> Option<String> {
    if Path::new(bin).is_absolute() {
        return resolve_bin(bin);
    }
    {
        let cache = bin_cache().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(found) = cache.get(bin) {
            return Some(found.clone());
        }
    }
    let found = resolve_bin(bin)?;
    bin_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(bin.to_string(), found.clone());
    Some(found)
}

/// Detached spawn with stdio ignored (upstream open-path-at-time tryLaunch,
/// player.js:162-171). Returns true when the spawn itself succeeded; the
/// child is NOT waited on and its handle is dropped without killing it.
fn try_launch_detached(bin: &str, args: &[String]) -> bool {
    let resolved = match resolve_bin(bin) {
        Some(r) => r,
        None => return false,
    };
    let mut cmd = Command::new(&resolved);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    match cmd.spawn() {
        Ok(child) => {
            drop(child);
            true
        }
        Err(_) => false,
    }
}

// Pure argv builders for open-path-at-time (player.js:198-218).
fn mpv_path_args(start: Option<i64>, subs: &[PathBuf], file: &Path) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if let Some(sec) = start {
        args.push(format!("--start={sec}"));
    }
    for sub in subs {
        args.push(format!("--sub-file={}", sub.display()));
    }
    args.push(file.display().to_string());
    args
}

fn vlc_path_args(start: Option<i64>, subs: &[PathBuf], file: &Path) -> Vec<String> {
    // Upstream passes VLC only the FIRST validated subtitle (player.js:199-200).
    let mut args: Vec<String> = Vec::new();
    if let Some(sec) = start {
        args.push(format!("--start-time={sec}"));
    }
    if let Some(first) = subs.first() {
        args.push(format!("--sub-file={}", first.display()));
    }
    args.push(file.display().to_string());
    args
}

/// Subtitle-path extraction mirroring upstream (player.js:193-197): each
/// entry may be a string or an object with a path field; invalid entries
/// drop out via validateMediaPath.
fn validated_subtitle_paths(subtitle_paths: Option<&Value>) -> Vec<PathBuf> {
    let arr = match subtitle_paths.and_then(|v| v.as_array()) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for item in arr {
        let raw: Option<&str> = match item {
            Value::String(s) => Some(s.as_str()),
            Value::Object(_) => item.get("path").and_then(|v| v.as_str()),
            _ => None,
        };
        if let Some(raw) = raw {
            if let Some(p) = validate_media_path(raw, &ALLOWED_SUBTITLE_EXTENSIONS) {
                out.push(p);
            }
        }
    }
    out
}

/// Port of upstream "open-path-at-time" (player.js:136-223).
/// Invalid media path -> Ok(()) silently (upstream returns undefined).
/// Runs on a blocking thread (which spawns + opener fallback must not block
/// the Tauri main thread), same pattern as open_stream_external.
#[tauri::command]
pub async fn open_path_at_time(
    app: AppHandle,
    file_path: String,
    seconds: Option<f64>,
    subtitle_paths: Option<Value>,
) -> Result<(), String> {
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        open_path_at_time_blocking(&app_clone, file_path, seconds, subtitle_paths)
    })
    .await
    .map_err(|e| format!("open_path_at_time thread failed: {e}"))?
}

fn open_path_at_time_blocking(
    app: &AppHandle,
    file_path: String,
    seconds: Option<f64>,
    subtitle_paths: Option<Value>,
) -> Result<(), String> {
    let safe = match validate_media_path(&file_path, &ALLOWED_MEDIA_EXTENSIONS) {
        Some(p) => p,
        None => return Ok(()),
    };
    // Math.floor(seconds || 0): NaN -> 0, non-finite positive saturates.
    let sec_raw = seconds.unwrap_or(0.0);
    let sec: i64 = if sec_raw.is_nan() {
        0
    } else if sec_raw == f64::INFINITY {
        i64::MAX
    } else if sec_raw == f64::NEG_INFINITY {
        i64::MIN
    } else {
        sec_raw.floor() as i64
    };
    let subs = validated_subtitle_paths(subtitle_paths.as_ref());

    if sec > 0 {
        let mpv_args = mpv_path_args(Some(sec), &subs, &safe);
        for bin in mpv_candidates() {
            if try_launch_detached(bin, &mpv_args) {
                return Ok(());
            }
        }
        let vlc_args = vlc_path_args(Some(sec), &subs, &safe);
        for bin in vlc_candidates() {
            if try_launch_detached(bin, &vlc_args) {
                return Ok(());
            }
        }
    } else if !subs.is_empty() {
        let mpv_args = mpv_path_args(None, &subs, &safe);
        for bin in mpv_candidates() {
            if try_launch_detached(bin, &mpv_args) {
                return Ok(());
            }
        }
        let vlc_args = vlc_path_args(None, &subs, &safe);
        for bin in vlc_candidates() {
            if try_launch_detached(bin, &vlc_args) {
                return Ok(());
            }
        }
    }
    // Fallback: shell.openPath upstream. OpenerExt verified in
    // tauri-plugin-opener 2.7.3 (app.opener().open_path(path, None)).
    // Upstream ignores the openPath result; mirrored (best-effort).
    let _ = app
        .opener()
        .open_path(safe.display().to_string(), None::<&str>);
    Ok(())
}

// open-stream-external

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenStreamExternalArgs {
    pub url: String,
    #[serde(default)]
    pub title: Option<Value>,
    #[serde(default)]
    pub subtitles: Option<Value>,
}

/// Return shape mirrors upstream exactly: success is { ok: true, player },
/// failure is { ok: false, error }. Absent fields are omitted.
#[derive(Debug, Clone, Serialize)]
pub struct StreamLaunchResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// Pure argv builders (player.js:350-363). Cookies are NEVER forwarded:
// StreamMeta carries only referer/origin/user_agent by construction.
fn mpv_stream_args(
    url: &str,
    meta: Option<&StreamMeta>,
    safe_title: &str,
    sub_urls: &[String],
) -> Vec<String> {
    let empty = StreamMeta {
        referer: String::new(),
        origin: String::new(),
        user_agent: String::new(),
    };
    let meta = meta.unwrap_or(&empty);
    let mut args: Vec<String> = vec!["--ytdl=no".to_string(), "--msg-level=all=warn".to_string()];
    if !meta.referer.is_empty() {
        args.push(format!("--referrer={}", meta.referer));
    }
    if !meta.user_agent.is_empty() {
        args.push(format!("--user-agent={}", meta.user_agent));
    }
    if !meta.origin.is_empty() {
        args.push(format!("--http-header-fields=Origin: {}", meta.origin));
    }
    if !safe_title.is_empty() {
        args.push(format!("--force-media-title={safe_title}"));
    }
    for u in sub_urls {
        args.push(format!("--sub-file={u}"));
    }
    args.push("--".to_string());
    args.push(url.to_string());
    args
}

fn vlc_stream_args(url: &str, meta: Option<&StreamMeta>, safe_title: &str) -> Vec<String> {
    // Upstream: VLC cannot load remote subtitle files via CLI, so subtitles
    // are skipped entirely for VLC (player.js:358).
    let empty = StreamMeta {
        referer: String::new(),
        origin: String::new(),
        user_agent: String::new(),
    };
    let meta = meta.unwrap_or(&empty);
    let mut args: Vec<String> = Vec::new();
    if !meta.referer.is_empty() {
        args.push(format!("--http-referrer={}", meta.referer));
    }
    if !meta.user_agent.is_empty() {
        args.push(format!("--http-user-agent={}", meta.user_agent));
    }
    if !safe_title.is_empty() {
        args.push(format!("--meta-title={safe_title}"));
    }
    args.push(url.to_string());
    args
}

/// Subtitle extraction mirroring upstream (player.js:234-236): string or
/// { url } entries, http(s) only.
fn stream_sub_urls(subtitles: Option<&Value>) -> Vec<String> {
    let arr = match subtitles.and_then(|v| v.as_array()) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut out: Vec<String> = Vec::new();
    for item in arr {
        let raw: Option<&str> = match item {
            Value::String(s) => Some(s.as_str()),
            Value::Object(_) => item.get("url").and_then(|v| v.as_str()),
            _ => None,
        };
        if let Some(u) = raw {
            if is_http_url(u) {
                out.push(u.to_string());
            }
        }
    }
    out
}

// Exact upstream keyword set (player.js exit handler regex).
const ERROR_KEYWORDS: [&str; 7] = [
    "error",
    "failed",
    "forbidden",
    "denied",
    "unable",
    "invalid",
    "unknown option",
];

/// Log-tail excerpt mirroring upstream exit handling (player.js:299-315):
/// last 4000 chars, trimmed non-empty lines, last error-keyword line,
/// last 3 lines joined with " | ", detail capped at 400 chars.
fn format_exit_error(log_text: &str, exit_desc: &str) -> String {
    let tail_src: String = {
        let total = log_text.chars().count();
        if total > 4000 {
            log_text.chars().skip(total - 4000).collect()
        } else {
            log_text.to_string()
        }
    };
    let lines: Vec<&str> = tail_src
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let key = lines.iter().rev().find(|l| {
        let lower = l.to_ascii_lowercase();
        ERROR_KEYWORDS.iter().any(|k| lower.contains(k))
    });
    let tail = lines
        .iter()
        .rev()
        .take(3)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    let detail = match key {
        Some(k) if !tail.contains(*k) => format!("{k} | {tail}"),
        _ => tail,
    };
    let detail = if detail.is_empty() {
        "No output".to_string()
    } else {
        detail
    };
    let full = format!("{detail} (exit {exit_desc})");
    full.chars().take(400).collect()
}

fn exit_description(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => code.to_string(),
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                match status.signal() {
                    Some(sig) => sig.to_string(),
                    None => "unknown".to_string(),
                }
            }
            #[cfg(not(unix))]
            {
                "unknown".to_string()
            }
        }
    }
}

/// Create the per-launch player log WITHOUT following a pre-planted symlink
/// at a predictable temp path: create_new(true) (O_EXCL) + a uuid-random
/// suffix, retrying up to 8 collisions with a fresh suffix. Append semantics
/// are preserved by the single handle shared (try_clone) for stdout/stderr.
fn create_log_with_name(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Retry wrapper over generated candidate names: create_new per name, up to
/// 8 AlreadyExists collisions, other errors abort. Production generates
/// uuid names; tests inject a colliding (symlink-planted) name first.
fn create_log_retrying<F: FnMut() -> PathBuf>(
    mut next_name: F,
) -> Option<(PathBuf, std::fs::File)> {
    for _ in 0..8 {
        let path = next_name();
        match create_log_with_name(&path) {
            Ok(f) => return Some((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

fn create_player_log() -> Option<(PathBuf, std::fs::File)> {
    create_log_retrying(|| {
        std::env::temp_dir().join(format!(
            "streambert_player_{}_{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ))
    })
}

/// Port of upstream tryLaunch for streams (player.js:255-331).
/// None -> binary unresolved or spawn failed (caller tries the next
/// candidate). Some(None) -> still running at the watch deadline (success;
/// child detached, a waiter thread only reaps the log file when the player
/// eventually exits). Some(Some(error)) -> early exit with formatted error.
fn try_launch_and_watch(bin: &str, args: &[String]) -> Option<Option<String>> {
    let resolved = resolve_bin_cached(bin)?;
    let (log_path, log_file) = match create_player_log() {
        Some(v) => v,
        None => return None,
    };
    let (out_file, err_file) = match (log_file.try_clone(), log_file.try_clone()) {
        (Ok(a), Ok(b)) => (a, b),
        _ => {
            let _ = std::fs::remove_file(&log_path);
            return None;
        }
    };
    let mut cmd = Command::new(&resolved);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(out_file)
        .stderr(err_file);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            let _ = std::fs::remove_file(&log_path);
            return None;
        }
    };
    let deadline = Instant::now() + STREAM_WATCH;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut text = String::new();
                if let Ok(mut f) = std::fs::File::open(&log_path) {
                    // Bytes + lossy decode: invalid UTF-8 in player output
                    // must not discard the whole log (read_to_string would).
                    let mut bytes: Vec<u8> = Vec::new();
                    if f.read_to_end(&mut bytes).is_ok() {
                        text = String::from_utf8_lossy(&bytes).into_owned();
                    }
                }
                let _ = std::fs::remove_file(&log_path);
                let err = format_exit_error(&text, &exit_description(&status));
                return Some(Some(err));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(STREAM_POLL);
            }
            Err(_) => {
                let _ = std::fs::remove_file(&log_path);
                return None;
            }
        }
    }
    // Still running: success. Hand the Child to a waiter that only reaps
    // the log file on eventual exit (upstream exit handler removes it);
    // the player itself is independent of this app.
    let cleanup_path = log_path.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        let _ = std::fs::remove_file(&cleanup_path);
    });
    Some(None)
}

fn open_stream_external_blocking(
    state: &PlayerState,
    args: OpenStreamExternalArgs,
) -> StreamLaunchResult {
    let url = args.url;
    if !is_http_url(&url) {
        return StreamLaunchResult {
            ok: false,
            player: None,
            error: Some("Invalid stream URL".to_string()),
        };
    }
    let meta = state.get_stream_meta(&url);
    let title_raw: &str = args.title.as_ref().and_then(|v| v.as_str()).unwrap_or("");
    let safe_title = clean_title(title_raw);
    let sub_urls = stream_sub_urls(args.subtitles.as_ref());

    let mpv_args = mpv_stream_args(&url, meta.as_ref(), &safe_title, &sub_urls);
    let mut last_error: Option<String> = None;
    for bin in mpv_candidates() {
        match try_launch_and_watch(bin, &mpv_args) {
            None => continue,
            Some(None) => {
                return StreamLaunchResult {
                    ok: true,
                    player: Some("mpv".to_string()),
                    error: None,
                };
            }
            Some(Some(err)) => {
                last_error = Some(err);
                break; // mpv exists but failed; same stream would fail in VLC too
            }
        }
    }
    if last_error.is_none() {
        let vlc_args = vlc_stream_args(&url, meta.as_ref(), &safe_title);
        for bin in vlc_candidates() {
            match try_launch_and_watch(bin, &vlc_args) {
                None => continue,
                Some(None) => {
                    return StreamLaunchResult {
                        ok: true,
                        player: Some("vlc".to_string()),
                        error: None,
                    };
                }
                Some(Some(err)) => {
                    last_error = Some(err);
                    break;
                }
            }
        }
    }
    match last_error {
        Some(err) => {
            let (referer, origin, user_agent) = match &meta {
                Some(m) => (m.referer.clone(), m.origin.clone(), m.user_agent.clone()),
                None => (String::new(), String::new(), String::new()),
            };
            let sent: Vec<&str> = [
                (!referer.is_empty()).then_some("Referer"),
                (!origin.is_empty()).then_some("Origin"),
                (!user_agent.is_empty()).then_some("User-Agent"),
            ]
            .into_iter()
            .flatten()
            .collect();
            let sent_text = if sent.is_empty() {
                "no captured headers".to_string()
            } else {
                sent.join(", ")
            };
            StreamLaunchResult {
                ok: false,
                player: None,
                error: Some(format!("{err} [sent: {sent_text}]")),
            }
        }
        None => StreamLaunchResult {
            ok: false,
            player: None,
            error: Some("No external player found. Install mpv or VLC and try again.".to_string()),
        },
    }
}

/// Port of upstream "open-stream-external" (player.js:226-399). Runs on a
/// blocking thread because the launch watch sleeps (same pattern as
/// player_open).
#[tauri::command]
pub async fn open_stream_external(
    app: AppHandle,
    args: OpenStreamExternalArgs,
) -> Result<StreamLaunchResult, String> {
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app_clone.state::<PlayerState>();
        open_stream_external_blocking(&state, args)
    })
    .await
    .map_err(|e| format!("open_stream_external thread failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "streambert_ext_{}_{}_{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn extension_sets_match_upstream() {
        assert_eq!(
            ALLOWED_MEDIA_EXTENSIONS,
            [
                ".mp4", ".mkv", ".avi", ".mov", ".webm", ".m4v", ".ts", ".m2ts", ".m3u8"
            ]
        );
        assert_eq!(
            ALLOWED_SUBTITLE_EXTENSIONS,
            [".srt", ".ass", ".ssa", ".vtt", ".sub", ".idx", ".sup"]
        );
    }

    #[test]
    fn validate_media_path_accepts_valid_and_rejects_bad() {
        let dir = test_dir("validate");
        let good = dir.join("movie.mp4");
        std::fs::write(&good, b"x").unwrap();
        let resolved = validate_media_path(good.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS);
        assert_eq!(resolved, good.canonicalize().ok());
        let exe = dir.join("evil.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert_eq!(
            validate_media_path(exe.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS),
            None
        );
        let missing = dir.join("nope.mkv");
        assert_eq!(
            validate_media_path(missing.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS),
            None
        );
        assert_eq!(validate_media_path("", &ALLOWED_MEDIA_EXTENSIONS), None);
        let noext = dir.join("movie");
        std::fs::write(&noext, b"x").unwrap();
        assert_eq!(
            validate_media_path(noext.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS),
            None
        );
        let upper = dir.join("CLIP.MKV");
        std::fs::write(&upper, b"x").unwrap();
        assert!(validate_media_path(upper.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS).is_some());
        let srt = dir.join("movie.en.srt");
        std::fs::write(&srt, b"x").unwrap();
        assert!(validate_media_path(srt.to_str().unwrap(), &ALLOWED_SUBTITLE_EXTENSIONS).is_some());
        assert_eq!(
            validate_media_path(good.to_str().unwrap(), &ALLOWED_SUBTITLE_EXTENSIONS),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn validate_rechecks_extension_after_symlink_resolution() {
        let dir = test_dir("symlink");
        let target = dir.join("payload.txt");
        std::fs::write(&target, b"x").unwrap();
        let link = dir.join("movie.mp4");
        // On unix this test must not vacuously pass: symlink failure is a
        // hard failure (the cfg gate above is the only skip, for non-unix).
        std::os::unix::fs::symlink(&target, &link).expect("symlink creation must succeed on unix");
        assert_eq!(
            validate_media_path(link.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS),
            None
        );
        let real = dir.join("real.mkv");
        std::fs::write(&real, b"x").unwrap();
        let link2 = dir.join("alias.webm");
        std::os::unix::fs::symlink(&real, &link2).expect("symlink creation must succeed on unix");
        assert_eq!(
            validate_media_path(link2.to_str().unwrap(), &ALLOWED_MEDIA_EXTENSIONS),
            real.canonicalize().ok()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn title_sanitizer_strips_crlf_and_caps() {
        assert_eq!(clean_title("a\rb\nc"), "a b c");
        let long = "x".repeat(300);
        assert_eq!(clean_title(&long).chars().count(), 200);
        assert_eq!(clean_title(""), "");
    }

    #[test]
    fn http_url_validation_cases() {
        assert!(is_http_url("https://cdn.example.com/a.m3u8?tok=1"));
        assert!(is_http_url("http://127.0.0.1:8080/f/x"));
        assert!(!is_http_url("ftp://example.com/a.m3u8"));
        assert!(!is_http_url("file:///etc/passwd"));
        assert!(!is_http_url("javascript:alert(1)"));
        assert!(!is_http_url(""));
        assert!(!is_http_url("not a url"));
        assert!(!is_http_url("http://"));
    }

    #[test]
    fn which_output_trimmed_before_first_line() {
        // Leading blank lines must not false-miss (whole-stdout trim first).
        assert_eq!(
            parse_which_output("\n\n/usr/bin/mpv\n/usr/local/bin/mpv\n").as_deref(),
            Some("/usr/bin/mpv")
        );
        assert_eq!(
            parse_which_output("  /opt/homebrew/bin/mpv  \r\n").as_deref(),
            Some("/opt/homebrew/bin/mpv")
        );
        assert_eq!(
            parse_which_output("C:\\Program Files\\mpv\\mpv.exe\r\n"),
            Some("C:\\Program Files\\mpv\\mpv.exe".to_string())
        );
        assert_eq!(parse_which_output(""), None);
        assert_eq!(parse_which_output("  \n \n"), None);
    }

    #[test]
    fn player_log_created_fresh_never_symlink() {
        let (path_a, _file_a) = create_player_log().expect("log a");
        let (path_b, _file_b) = create_player_log().expect("log b");
        assert_ne!(path_a, path_b);
        for path in [&path_a, &path_b] {
            let meta = std::fs::symlink_metadata(path).expect("log metadata");
            assert!(meta.is_file());
            assert!(
                !meta.file_type().is_symlink(),
                "log must never be a symlink"
            );
            let _ = std::fs::remove_file(path);
        }
    }

    #[cfg(unix)]
    #[test]
    fn player_log_collision_never_follows_planted_symlink() {
        // Plant a symlink at the first generated name pointing at a victim
        // file; the retry helper must refuse (O_EXCL), move to the fresh
        // name, and leave the victim byte-for-byte untouched.
        let dir = test_dir("logcollision");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"do-not-touch").unwrap();
        let planted = dir.join("planted.log");
        std::os::unix::fs::symlink(&victim, &planted).expect("plant symlink");
        // Direct create at the planted name fails AlreadyExists (no follow).
        let direct =
            create_log_with_name(&planted).expect_err("O_EXCL must refuse planted symlink");
        assert_eq!(direct.kind(), std::io::ErrorKind::AlreadyExists);
        let fresh = dir.join("fresh.log");
        let planted_for_gen = planted.clone();
        let fresh_for_gen = fresh.clone();
        let mut calls = 0usize;
        let next_name = move || {
            calls += 1;
            if calls == 1 {
                planted_for_gen.clone()
            } else {
                fresh_for_gen.clone()
            }
        };
        let (path, mut file) = create_log_retrying(next_name).expect("retry lands on fresh name");
        assert_eq!(path, fresh);
        use std::io::Write as _;
        file.write_all(b"player output").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-touch");
        assert!(
            std::fs::symlink_metadata(&planted)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&fresh).unwrap(), b"player output");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_subtitle_extraction_filters_http_only() {
        let subs = json!([
            "https://x.example.com/en.vtt",
            {"url": "https://x.example.com/fr.vtt"},
            {"url": "file:///etc/passwd"},
            "ftp://x.example.com/de.vtt",
            42,
            {"path": "/tmp/nope.srt"},
            null
        ]);
        assert_eq!(
            stream_sub_urls(Some(&subs)),
            vec![
                "https://x.example.com/en.vtt".to_string(),
                "https://x.example.com/fr.vtt".to_string()
            ]
        );
        assert_eq!(stream_sub_urls(None), Vec::<String>::new());
        assert_eq!(stream_sub_urls(Some(&json!("nope"))), Vec::<String>::new());
    }

    #[test]
    fn path_subtitle_validation_mixed_entries() {
        let dir = test_dir("subs");
        let srt = dir.join("a.en.srt");
        std::fs::write(&srt, b"x").unwrap();
        let mp4 = dir.join("b.mp4");
        std::fs::write(&mp4, b"x").unwrap();
        let subs = json!([srt.to_str().unwrap(), {"path": mp4.to_str().unwrap()}, {"path": srt.to_str().unwrap()}, 7]);
        let got = validated_subtitle_paths(Some(&subs));
        assert_eq!(got.len(), 2);
        assert_eq!(validated_subtitle_paths(None), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_arg_builders_replay_meta_headers() {
        let meta = StreamMeta {
            referer: "https://embed.example.com/watch/1".to_string(),
            origin: "https://embed.example.com".to_string(),
            user_agent: "TestUA/1.0".to_string(),
        };
        let subs = vec!["https://x.example.com/en.vtt".to_string()];
        let mpv = mpv_stream_args(
            "https://cdn.example.com/m.m3u8",
            Some(&meta),
            "My Title",
            &subs,
        );
        assert_eq!(
            mpv,
            vec![
                "--ytdl=no",
                "--msg-level=all=warn",
                "--referrer=https://embed.example.com/watch/1",
                "--user-agent=TestUA/1.0",
                "--http-header-fields=Origin: https://embed.example.com",
                "--force-media-title=My Title",
                "--sub-file=https://x.example.com/en.vtt",
                "--",
                "https://cdn.example.com/m.m3u8",
            ]
        );
        let vlc = vlc_stream_args("https://cdn.example.com/m.m3u8", Some(&meta), "My Title");
        assert_eq!(
            vlc,
            vec![
                "--http-referrer=https://embed.example.com/watch/1",
                "--http-user-agent=TestUA/1.0",
                "--meta-title=My Title",
                "https://cdn.example.com/m.m3u8",
            ]
        );
        for arg in mpv.iter().chain(vlc.iter()) {
            assert!(
                !arg.to_ascii_lowercase().contains("cookie"),
                "unexpected cookie arg: {arg}"
            );
        }
    }

    #[test]
    fn stream_arg_builders_without_meta_omit_headers() {
        let mpv = mpv_stream_args("https://cdn.example.com/m.m3u8", None, "", &[]);
        assert_eq!(
            mpv,
            vec![
                "--ytdl=no",
                "--msg-level=all=warn",
                "--",
                "https://cdn.example.com/m.m3u8"
            ]
        );
        let vlc = vlc_stream_args("https://cdn.example.com/m.m3u8", None, "");
        assert_eq!(vlc, vec!["https://cdn.example.com/m.m3u8"]);
        let partial = StreamMeta {
            referer: String::new(),
            origin: String::new(),
            user_agent: "OnlyUA".to_string(),
        };
        let mpv2 = mpv_stream_args("https://cdn.example.com/m.m3u8", Some(&partial), "", &[]);
        assert!(mpv2.contains(&"--user-agent=OnlyUA".to_string()));
        assert!(!mpv2.iter().any(|a| a.starts_with("--referrer")));
        assert!(!mpv2.iter().any(|a| a.contains("http-header-fields")));
    }

    #[test]
    fn path_arg_builders_start_and_subtitles() {
        let file = PathBuf::from("/dl/movie.mkv");
        let subs = vec![PathBuf::from("/dl/a.en.srt"), PathBuf::from("/dl/a.fr.srt")];
        assert_eq!(
            mpv_path_args(Some(42), &subs, &file),
            vec![
                "--start=42",
                "--sub-file=/dl/a.en.srt",
                "--sub-file=/dl/a.fr.srt",
                "/dl/movie.mkv"
            ]
        );
        assert_eq!(
            vlc_path_args(Some(42), &subs, &file),
            vec![
                "--start-time=42",
                "--sub-file=/dl/a.en.srt",
                "/dl/movie.mkv"
            ]
        );
        assert_eq!(
            mpv_path_args(None, &subs, &file),
            vec![
                "--sub-file=/dl/a.en.srt",
                "--sub-file=/dl/a.fr.srt",
                "/dl/movie.mkv"
            ]
        );
        assert_eq!(vlc_path_args(None, &[], &file), vec!["/dl/movie.mkv"]);
    }

    #[test]
    fn exit_error_formatting_matches_upstream_shape() {
        let log = "mpv started\nFailed to open stream\nsome info line\ndecoding error occurred\n";
        let err = format_exit_error(log, "1");
        assert!(err.ends_with(" (exit 1)"), "got: {err}");
        assert!(err.contains("decoding error occurred"), "got: {err}");
        assert_eq!(format_exit_error("", "2"), "No output (exit 2)");
        let long = format_exit_error(&"x".repeat(5000), "9");
        assert_eq!(long.chars().count(), 400);
    }

    #[test]
    fn stream_result_serializes_upstream_shapes() {
        let ok = StreamLaunchResult {
            ok: true,
            player: Some("mpv".to_string()),
            error: None,
        };
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            json!({"ok": true, "player": "mpv"})
        );
        let bad = StreamLaunchResult {
            ok: false,
            player: None,
            error: Some("Invalid stream URL".to_string()),
        };
        assert_eq!(
            serde_json::to_value(&bad).unwrap(),
            json!({"ok": false, "error": "Invalid stream URL"})
        );
    }

    #[test]
    fn invalid_stream_url_rejected_without_meta() {
        let state = PlayerState::new();
        let result = open_stream_external_blocking(
            &state,
            OpenStreamExternalArgs {
                url: "file:///etc/passwd".to_string(),
                title: None,
                subtitles: None,
            },
        );
        assert!(!result.ok);
        assert_eq!(result.error.as_deref(), Some("Invalid stream URL"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_candidate_lists_match_upstream() {
        assert_eq!(
            mpv_candidates(),
            vec!["/usr/bin/mpv", "/usr/local/bin/mpv", "/snap/bin/mpv", "mpv"]
        );
        assert_eq!(
            vlc_candidates(),
            vec!["/usr/bin/vlc", "/usr/local/bin/vlc", "/snap/bin/vlc", "vlc"]
        );
    }
}
