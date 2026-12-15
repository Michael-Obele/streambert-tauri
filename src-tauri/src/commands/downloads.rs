//! Downloads backend core (M3): port of upstream `src/ipc/downloads.js`
//! (store load/save/dedupe, downloader validation, spawn+progress parsing,
//! subtitle download on completion, kill/cleanup) plus the close-confirm
//! flow from upstream `index.js` and `get-video-duration` from
//! `src/ipc/player.js`.
//!
//! Progress events are emitted to the main window as `download-progress`
//! with the upstream payload shapes. The binary path never leaves the
//! backend: `check_downloader` returns only an opaque token.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State, Window, WindowEvent};
use tauri_plugin_opener::OpenerExt;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

static CLOSE_RESPONSE_PENDING: AtomicBool = AtomicBool::new(false);

const VIDEO_EXTS_FINALIZE: [&str; 6] = [".mp4", ".mkv", ".webm", ".avi", ".ts", ".m4v"];
const VIDEO_EXTS_SCAN: [&str; 7] = [".mp4", ".mkv", ".webm", ".avi", ".mov", ".m4v", ".ts"];
const KNOWN_SUB_EXTS: [&str; 6] = [".vtt", ".srt", ".ass", ".ssa", ".sub", ".idx"];
const SUBTITLE_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:109.0) Gecko/20100101 Firefox/121.0";

// ── Data model (mirrors upstream downloads.json fields exactly) ─────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubtitleEntry {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub file_id: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubtitlePathEntry {
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub file_id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DownloadEntry {
    pub id: String,
    pub name: String,
    #[serde(rename = "m3u8Url")]
    pub m3u8_url: String,
    #[serde(rename = "downloadPath")]
    pub download_path: String,
    #[serde(rename = "filePath")]
    pub file_path: Option<String>,
    pub status: String,
    pub progress: f64,
    pub speed: String,
    pub size: String,
    #[serde(rename = "totalFragments")]
    pub total_fragments: u64,
    #[serde(rename = "completedFragments")]
    pub completed_fragments: u64,
    #[serde(rename = "lastMessage")]
    pub last_message: String,
    #[serde(rename = "startedAt")]
    pub started_at: i64,
    #[serde(rename = "completedAt")]
    pub completed_at: Option<i64>,
    #[serde(rename = "mediaId")]
    pub media_id: Option<Value>,
    #[serde(rename = "mediaType")]
    pub media_type: Option<Value>,
    pub season: Option<Value>,
    pub episode: Option<Value>,
    #[serde(rename = "posterPath")]
    pub poster_path: Option<String>,
    #[serde(rename = "tmdbId")]
    pub tmdb_id: Option<Value>,
    pub subtitles: Vec<SubtitleEntry>,
    #[serde(rename = "subtitlePaths")]
    pub subtitle_paths: Vec<SubtitlePathEntry>,
    #[serde(rename = "logPath")]
    pub log_path: Option<String>,
    /// Upstream sets `_ffmpegTotalSecs` dynamically on the entry object.
    /// Kept in-memory only (never serialized into downloads.json).
    #[serde(skip)]
    pub ffmpeg_total_secs: f64,
}

#[derive(Debug, Default)]
pub struct DownloadsInner {
    pub downloads: Vec<DownloadEntry>,
    pub procs: HashMap<String, Child>,
    pub tokens: HashMap<String, PathBuf>,
    /// Bumped by kill paths (kill_all_downloads/kill_and_clear). A download
    /// captures it at entry push; attach re-checks it so a kill landing in
    /// the spawn/store window cannot leave an orphan proc running.
    pub generation: u64,
}

pub struct DownloadsState {
    pub inner: Arc<Mutex<DownloadsInner>>,
}

impl DownloadsState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(DownloadsInner::default())),
        }
    }

    /// Canonicalized, deduplicated download-folder roots: every entry's
    /// downloadPath ONLY (no parent-dir widening from file/subtitle paths).
    /// Non-existent candidates are skipped (canonicalize fails). Consumed
    /// by the local media server's containment check; exact known files
    /// outside these roots are allowed separately via known_download_files.
    pub fn known_download_roots(&self) -> Vec<PathBuf> {
        fn add_root(roots: &mut Vec<PathBuf>, candidate: &Path) {
            if candidate.as_os_str().is_empty() {
                return;
            }
            if let Ok(canon) = candidate.canonicalize() {
                if !roots.contains(&canon) {
                    roots.push(canon);
                }
            }
        }
        let inner = lock_inner(&self.inner);
        let mut roots: Vec<PathBuf> = Vec::new();
        for entry in &inner.downloads {
            add_root(&mut roots, Path::new(&entry.download_path));
        }
        roots
    }

    /// Canonicalized exact known files: every entry's filePath plus each
    /// subtitlePaths[].path, deduplicated. Only files that exist (canonicalize
    /// succeeds) are returned. The local media server may mint a URL for one
    /// of these exact files even when it lies outside known_download_roots.
    pub fn known_download_files(&self) -> Vec<PathBuf> {
        fn add_file(files: &mut Vec<PathBuf>, candidate: &Path) {
            if candidate.as_os_str().is_empty() {
                return;
            }
            if let Ok(canon) = candidate.canonicalize() {
                if canon.is_file() && !files.contains(&canon) {
                    files.push(canon);
                }
            }
        }
        let inner = lock_inner(&self.inner);
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in &inner.downloads {
            if let Some(fp) = &entry.file_path {
                add_file(&mut files, Path::new(fp));
            }
            for sp in &entry.subtitle_paths {
                add_file(&mut files, Path::new(&sp.path));
            }
        }
        files
    }
}

pub(crate) fn lock_inner(m: &Mutex<DownloadsInner>) -> MutexGuard<'_, DownloadsInner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ── Small helpers ────────────────────────────────────────────────────────────

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// ISO-8601 UTC with milliseconds, JS `new Date(ms).toISOString()` shape.
fn format_iso8601_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (hour, min, sec) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

fn js_string_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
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

fn js_string_opt(v: &Option<Value>) -> String {
    v.as_ref().map(js_string_value).unwrap_or_default()
}

fn js_truthy_value(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn js_truthy_opt(v: &Option<Value>) -> bool {
    v.as_ref().map(js_truthy_value).unwrap_or(false)
}

fn truthy_or_none(v: Option<Value>) -> Option<Value> {
    match &v {
        Some(val) if js_truthy_value(val) => v,
        _ => None,
    }
}

/// JS `bytes > 1e9 ? GB : > 1e6 ? MB : > 1e3 ? KB : B` formatting.
fn format_bytes_js(bytes: u64) -> String {
    if bytes > 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1e9)
    } else if bytes > 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else if bytes > 1_000 {
        format!("{:.1} KB", bytes as f64 / 1e3)
    } else {
        format!("{bytes} B")
    }
}

fn append_log(log_path: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "{line}");
    }
}

// ── Store: load / dedupe / save (upstream loadDownloads/saveDownloads) ───────

pub(crate) fn sort_ts(d: &DownloadEntry) -> i64 {
    // JS: (completedAt || startedAt || 0)
    match d.completed_at {
        Some(x) if x != 0 => x,
        _ => d.started_at,
    }
}

pub(crate) fn dedupe_key(d: &DownloadEntry) -> String {
    if js_truthy_opt(&d.tmdb_id) && js_truthy_opt(&d.media_type) {
        format!(
            "{}|{}|{}|{}",
            js_string_opt(&d.tmdb_id),
            js_string_opt(&d.media_type),
            js_string_opt(&d.season),
            js_string_opt(&d.episode)
        )
    } else {
        d.id.clone()
    }
}

pub(crate) fn dedupe_downloads(mut entries: Vec<DownloadEntry>) -> Vec<DownloadEntry> {
    entries.sort_by(|a, b| sort_ts(b).cmp(&sort_ts(a)));
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<DownloadEntry> = Vec::new();
    for d in entries {
        let key = dedupe_key(&d);
        if seen.insert(key) {
            out.push(d);
        }
    }
    out
}

/// Lossy store parse shared by load_store and legacy migration: returns the
/// good entries (pre-dedupe) and the count of entries that failed to parse.
/// None when the text is not a JSON array at all (corrupt / wrong shape).
pub(crate) fn parse_store_entries(raw: &str) -> Option<(Vec<DownloadEntry>, usize)> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let arr = parsed.as_array()?;
    let mut entries: Vec<DownloadEntry> = Vec::new();
    let mut bad = 0usize;
    for value in arr {
        match serde_json::from_value(value.clone()) {
            Ok(entry) => entries.push(entry),
            Err(_) => bad += 1,
        }
    }
    Some((entries, bad))
}

/// Newest-wins merge of legacy (Electron) entries into the current store.
/// Existing entries win a dedupe-key tie; a legacy entry replaces an
/// existing one only when strictly newer by (completedAt || startedAt).
/// Returns (merged deduped entries newest-first, imported, skipped) where
/// imported counts legacy entries that landed (added or replaced an older
/// existing entry) and skipped counts legacy entries that did not land
/// (intra-legacy dedupe losers, existing-wins losers, unparseable entries).
pub(crate) fn merge_download_entries(
    existing: Vec<DownloadEntry>,
    legacy: Vec<DownloadEntry>,
    legacy_bad: usize,
) -> (Vec<DownloadEntry>, usize, usize) {
    let legacy_good = legacy.len();
    let legacy_deduped = dedupe_downloads(legacy);
    let mut skipped = legacy_bad + (legacy_good - legacy_deduped.len());
    let mut result = existing;
    let mut imported = 0usize;
    for leg in legacy_deduped {
        let key = dedupe_key(&leg);
        match result.iter().position(|e| dedupe_key(e) == key) {
            None => {
                result.push(leg);
                imported += 1;
            }
            Some(idx) => {
                if sort_ts(&leg) > sort_ts(&result[idx]) {
                    result[idx] = leg;
                    imported += 1;
                } else {
                    skipped += 1;
                }
            }
        }
    }
    (dedupe_downloads(result), imported, skipped)
}

pub(crate) fn downloads_store_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("downloads.json"))
}

pub(crate) fn load_store(path: &Path) -> Vec<DownloadEntry> {
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let (entries, skipped) = match parse_store_entries(&raw) {
        Some(pair) => pair,
        None => return Vec::new(),
    };
    if skipped > 0 {
        eprintln!(
            "downloads store: skipped {} unreadable entries in {}",
            skipped,
            path.display()
        );
    }
    dedupe_downloads(entries)
}

pub(crate) fn save_store_locked(inner: &DownloadsInner, path: &Path) {
    // Upstream saveDownloads: filter downloading|error, write pretty JSON,
    // swallow all errors. Ours is atomic-ish: temp file in same dir + rename.
    let to_save: Vec<&DownloadEntry> = inner
        .downloads
        .iter()
        .filter(|d| d.status != "downloading" && d.status != "error")
        .collect();
    let Ok(text) = serde_json::to_string_pretty(&to_save) else {
        return;
    };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "downloads.json".to_string());
    let tmp_path = path.with_file_name(format!("{file_name}.tmp"));
    let write_tmp = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if write_tmp.is_err() {
        return;
    }
    if fs::rename(&tmp_path, path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return;
    }
    // Best-effort durability: sync the parent directory so the rename
    // itself survives a crash (silently ignored where unsupported).
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
}

// ── Temp-file cleanup (upstream TEMP_PATTERNS) ───────────────────────────────

fn digits_tail(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_temp_file(name: &str) -> bool {
    if name.ends_with(".part")
        || name.ends_with(".part.tmp")
        || name.ends_with(".tmp")
        || name.ends_with(".ytdl")
    {
        return true;
    }
    for marker in [".part.", ".part-Frag"] {
        let mut from = 0;
        while let Some(idx) = name[from..].find(marker) {
            let tail_start = from + idx + marker.len();
            if digits_tail(&name[tail_start..]) {
                return true;
            }
            from = tail_start;
        }
    }
    false
}

fn cleanup_temp_files(download_path: &Path) {
    let Ok(entries) = fs::read_dir(download_path) else {
        return;
    };
    for entry in entries.flatten() {
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if is_file && is_temp_file(&entry.file_name().to_string_lossy()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

// ── check_downloader ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct CheckDownloaderResult {
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

fn check_downloader_inner(state: &DownloadsState, folder_path: &str) -> CheckDownloaderResult {
    let fail = |reason: &str| CheckDownloaderResult {
        exists: false,
        reason: Some(reason.to_string()),
        token: None,
    };
    if folder_path.is_empty() {
        return fail("no_folder");
    }
    let read_dir = match fs::read_dir(folder_path) {
        Ok(rd) => rd,
        Err(e) => {
            return fail(if e.kind() == std::io::ErrorKind::PermissionDenied {
                "folder_permission"
            } else {
                "folder_unreadable"
            });
        }
    };
    let mut has_internal = false;
    let mut binary: Option<PathBuf> = None;
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "_internal" {
            has_internal = true;
            continue;
        }
        if binary.is_some() {
            continue;
        }
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let is_exec = if cfg!(windows) {
            name.ends_with(".exe")
        } else if cfg!(unix) {
            #[cfg(unix)]
            {
                meta.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                true
            }
        } else {
            true
        };
        if is_exec {
            binary = Some(path);
        }
    }
    if !has_internal {
        return fail("no_internal");
    }
    let Some(binary) = binary else {
        return fail("no_executable");
    };
    let token = uuid::Uuid::new_v4().to_string();
    let abs_path = fs::canonicalize(&binary)
        .unwrap_or_else(|_| std::path::absolute(&binary).unwrap_or(binary));
    lock_inner(&state.inner)
        .tokens
        .insert(token.clone(), abs_path);
    CheckDownloaderResult {
        exists: true,
        reason: None,
        token: Some(token),
    }
}

#[tauri::command]
pub fn check_downloader(
    state: State<'_, DownloadsState>,
    folder_path: String,
) -> CheckDownloaderResult {
    check_downloader_inner(&state, &folder_path)
}

fn resolve_binary(state: &DownloadsState, token: &str) -> Result<PathBuf, String> {
    lock_inner(&state.inner)
        .tokens
        .get(token)
        .cloned()
        .ok_or_else(|| "Invalid or unknown downloader token".to_string())
}

// ── run_download ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunDownloadArgs {
    pub token: String,
    pub m3u8_url: String,
    pub name: Option<String>,
    pub download_path: String,
    pub media_id: Option<Value>,
    pub media_type: Option<Value>,
    pub season: Option<Value>,
    pub episode: Option<Value>,
    pub poster_path: Option<String>,
    pub tmdb_id: Option<Value>,
    pub subtitles: Vec<SubtitleEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunDownloadResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Upstream argv, exactly: --cli <url> -f "mp4 (with Audio)" -r best -b 320 -n <name> -d <path>
fn downloader_args(m3u8_url: &str, name: &str, download_path: &str) -> Vec<String> {
    vec![
        "--cli".into(),
        m3u8_url.into(),
        "-f".into(),
        "mp4 (with Audio)".into(),
        "-r".into(),
        "best".into(),
        "-b".into(),
        "320".into(),
        "-n".into(),
        name.into(),
        "-d".into(),
        download_path.into(),
    ]
}

#[derive(Clone)]
struct SubtitleJob {
    url: String,
    dest: String,
    lang: String,
    file_id: Option<Value>,
}

/// Sink for `download-progress` events. Production uses the AppHandle;
/// tests substitute a collector so the production `run_download_inner`
/// path is exercised headlessly through the same code.
pub(crate) trait ProgressSink: Send + Sync {
    fn emit_progress(&self, payload: Value);
}

struct AppProgressSink(AppHandle);

impl ProgressSink for AppProgressSink {
    fn emit_progress(&self, payload: Value) {
        let _ = self.0.emit("download-progress", payload);
    }
}

enum Poll {
    Running,
    Gone,
    Exited(Option<i32>),
}

/// Split a byte stream on \r\n|\r|\n (upstream stdout handling), invoking
/// `on_line` per complete line and once for a trailing remainder at EOF.
fn spawn_line_reader<R: Read + Send + 'static>(
    mut reader: R,
    on_line: impl Fn(String) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut pending: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    pending.extend_from_slice(&chunk[..n]);
                    loop {
                        let pos = pending.iter().position(|b| *b == b'\r' || *b == b'\n');
                        let Some(idx) = pos else { break };
                        let line_bytes: Vec<u8> = pending.drain(..idx).collect();
                        // consume separator (\r\n counts as one)
                        if pending.first() == Some(&b'\r') {
                            pending.remove(0);
                            if pending.first() == Some(&b'\n') {
                                pending.remove(0);
                            }
                        } else if pending.first() == Some(&b'\n') {
                            pending.remove(0);
                        }
                        on_line(String::from_utf8_lossy(&line_bytes).into_owned());
                    }
                }
                Err(_) => break,
            }
        }
        if !pending.is_empty() {
            on_line(String::from_utf8_lossy(&pending).into_owned());
        }
    })
}

/// Wire a spawned child: store the proc (killing and reaping it
/// immediately if the entry disappeared or went terminal in the
/// spawn/store window), drain stdout+stderr through `handle_line`
/// (logging every line like upstream), poll for exit, then finalize and
/// download subtitles, emitting `download-progress` events through the
/// sink. Reader handles are joined on natural exit; on the kill/delete
/// Gone path they are detached instead (see waiter).
fn attach_allowed(entry_status: Option<&str>, generation: u64, captured_generation: u64) -> bool {
    generation == captured_generation && entry_status == Some("downloading")
}

fn attach_child(
    child: Child,
    id: String,
    log_path: PathBuf,
    store_path: PathBuf,
    captured_generation: u64,
    inner_arc: Arc<Mutex<DownloadsInner>>,
    sink: Arc<dyn ProgressSink>,
) {
    let mut child = child;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let mut child_opt = Some(child);
    {
        let mut inner = lock_inner(&inner_arc);
        let status = inner
            .downloads
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.status.clone());
        if attach_allowed(status.as_deref(), inner.generation, captured_generation) {
            inner.procs.insert(id.clone(), child_opt.take().unwrap());
        } else if status.as_deref() == Some("downloading") {
            // A kill path bumped the generation after our push but could
            // not mark this entry (no proc was registered yet): mark it
            // terminal here so it never stays "downloading".
            if let Some(entry) = inner.downloads.iter_mut().find(|d| d.id == id) {
                entry.status = "error".to_string();
                entry.last_message = "Cancelled on exit".to_string();
            }
        }
    }
    if let Some(mut orphan) = child_opt {
        let _ = orphan.kill();
        let _ = orphan.wait();
        return;
    }

    let sink_out = sink.clone();
    let inner_out = inner_arc.clone();
    let id_out = id.clone();
    let log_out = log_path.clone();
    let stdout_handle = stdout_pipe.map(|pipe| {
        spawn_line_reader(pipe, move |line: String| {
            append_log(&log_out, &line);
            if let Some(payload) = handle_line(&inner_out, &id_out, &line) {
                sink_out.emit_progress(payload);
            }
        })
    });

    let stderr_buf = Arc::new(Mutex::new(String::new()));
    let sink_err = sink.clone();
    let inner_err = inner_arc.clone();
    let id_err = id.clone();
    let log_err = log_path.clone();
    let buf_err = stderr_buf.clone();
    let stderr_handle = stderr_pipe.map(|pipe| {
        spawn_line_reader(pipe, move |line: String| {
            {
                let mut b = buf_err.lock().unwrap_or_else(|e| e.into_inner());
                b.push_str(&line);
                b.push('\n');
            }
            append_log(&log_err, &line);
            if let Some(payload) = handle_line(&inner_err, &id_err, &line) {
                sink_err.emit_progress(payload);
            }
        })
    });

    let inner_wait = inner_arc.clone();
    let sink_wait = sink.clone();
    let id_wait = id.clone();
    let store_wait = store_path;
    std::thread::spawn(move || {
        let outcome = loop {
            let poll = {
                let mut inner = lock_inner(&inner_wait);
                match inner.procs.get_mut(&id_wait) {
                    None => Poll::Gone,
                    Some(child) => match child.try_wait() {
                        Ok(Some(status)) => {
                            let code = status.code();
                            inner.procs.remove(&id_wait);
                            Poll::Exited(code)
                        }
                        Ok(None) => Poll::Running,
                        Err(_) => {
                            inner.procs.remove(&id_wait);
                            Poll::Exited(None)
                        }
                    },
                }
            };
            match poll {
                Poll::Running => std::thread::sleep(Duration::from_millis(50)),
                Poll::Gone => break None,
                Poll::Exited(code) => break Some(code),
            }
        };
        let Some(code) = outcome else {
            // Gone (killed/deleted): detach readers instead of joining.
            // A grandchild inheriting stdout/stderr could hold the pipes
            // open indefinitely and hang this thread forever; dropping
            // the handles detaches the reader threads, which end when
            // the pipes eventually close. Terminal suppression in
            // handle_line already prevents any late emits.
            return;
        };
        if let Some(h) = stdout_handle {
            let _ = h.join();
        }
        if let Some(h) = stderr_handle {
            let _ = h.join();
        }
        let stderr_text = stderr_buf
            .lock()
            .map(|b| b.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        if let Some((payload, jobs)) =
            finalize_download(&inner_wait, &id_wait, code, &stderr_text, &store_wait)
        {
            sink_wait.emit_progress(payload);
            if !jobs.is_empty() {
                if let Some(sub_payload) =
                    complete_subtitles(&inner_wait, &id_wait, &jobs, &store_wait)
                {
                    sink_wait.emit_progress(sub_payload);
                }
            }
        }
    });
}

fn run_download_inner(
    state: &DownloadsState,
    sink: Arc<dyn ProgressSink>,
    store_path: &Path,
    args: RunDownloadArgs,
) -> RunDownloadResult {
    let binary_path = match resolve_binary(state, &args.token) {
        Ok(p) => p,
        Err(e) => {
            return RunDownloadResult {
                ok: false,
                error: Some(e),
                id: None,
            };
        }
    };

    let id = uuid::Uuid::new_v4().to_string();
    let log_path = std::env::temp_dir().join(format!("streambert_dl_{id}.log"));
    let name = args.name.clone().unwrap_or_default();
    let started_at = now_ms();

    // upstream: tmdbId || mediaId || null; other fields `|| null`
    let tmdb_id = if js_truthy_opt(&args.tmdb_id) {
        args.tmdb_id.clone()
    } else if js_truthy_opt(&args.media_id) {
        args.media_id.clone()
    } else {
        args.tmdb_id.clone().or_else(|| args.media_id.clone())
    };
    let entry = DownloadEntry {
        id: id.clone(),
        name: name.clone(),
        m3u8_url: args.m3u8_url.clone(),
        download_path: args.download_path.clone(),
        file_path: None,
        status: "downloading".to_string(),
        progress: 0.0,
        speed: String::new(),
        size: String::new(),
        total_fragments: 0,
        completed_fragments: 0,
        last_message: "Starting…".to_string(),
        started_at,
        completed_at: None,
        media_id: truthy_or_none(args.media_id.clone()),
        media_type: truthy_or_none(args.media_type.clone()),
        season: truthy_or_none(args.season.clone()),
        episode: truthy_or_none(args.episode.clone()),
        poster_path: args.poster_path.clone().filter(|s| !s.is_empty()),
        tmdb_id: truthy_or_none(tmdb_id),
        subtitles: args.subtitles.clone(),
        subtitle_paths: Vec::new(),
        log_path: Some(log_path.to_string_lossy().into_owned()),
        ffmpeg_total_secs: 0.0,
    };

    let sep = "─".repeat(60);
    let header = format!(
        "Streambert Download Log\nName: {}\nURL: {}\nStarted: {}\n{sep}\n",
        entry.name,
        entry.m3u8_url,
        format_iso8601_utc(started_at)
    );
    let _ = fs::write(&log_path, header);

    let captured_generation = {
        let mut inner = lock_inner(&state.inner);
        inner.downloads.push(entry.clone());
        // Remove stale entries for the same media (upstream isSameMedia).
        let entry_id = entry.id.clone();
        let entry_tmdb = entry.tmdb_id.clone();
        let entry_season = js_string_opt(&entry.season);
        let entry_episode = js_string_opt(&entry.episode);
        inner.downloads.retain(|d| {
            let same = d.id != entry_id
                && js_truthy_opt(&d.tmdb_id)
                && d.tmdb_id == entry_tmdb
                && d.media_type == entry.media_type
                && js_string_opt(&d.season) == entry_season
                && js_string_opt(&d.episode) == entry_episode;
            !same
        });
        inner.generation
    };

    let argv = downloader_args(&args.m3u8_url, &name, &args.download_path);
    let spawn_result = Command::new(&binary_path)
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();

    let child = match spawn_result {
        Err(_e) => {
            // Upstream handles this via proc.on("error") asynchronously and
            // still returns {ok:true,id}; mirror that. The stored/emitted/
            // logged message is generic only: the binary path and OS error
            // detail never reach the entry, event, log, or frontend.
            let msg = "Failed to start downloader".to_string();
            {
                let mut inner = lock_inner(&state.inner);
                if let Some(en) = inner.downloads.iter_mut().find(|d| d.id == id) {
                    en.status = "error".to_string();
                    en.completed_at = Some(now_ms());
                    en.last_message = msg.clone();
                }
            }
            append_log(&log_path, &msg);
            sink.emit_progress(json!({"id": id, "status": "error", "lastMessage": msg}));
            return RunDownloadResult {
                ok: true,
                error: None,
                id: Some(id),
            };
        }
        Ok(c) => c,
    };

    attach_child(
        child,
        id.clone(),
        log_path,
        store_path.to_path_buf(),
        captured_generation,
        state.inner.clone(),
        sink,
    );

    RunDownloadResult {
        ok: true,
        error: None,
        id: Some(id),
    }
}

#[tauri::command]
pub fn run_download(
    state: State<'_, DownloadsState>,
    app: AppHandle,
    args: RunDownloadArgs,
) -> RunDownloadResult {
    let store_path = downloads_store_path(&app).unwrap_or_else(|| PathBuf::from("downloads.json"));
    let sink: Arc<dyn ProgressSink> = Arc::new(AppProgressSink(app.clone()));
    run_download_inner(&state, sink, &store_path, args)
}

// ── Progress line parsing (upstream handleLine, manual regex equivalents) ────

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    h.find(&n)
}

fn skip_ws(s: &str) -> &str {
    s.trim_start_matches(|c: char| c.is_whitespace())
}

fn parse_digits_full(s: &str) -> Option<(u64, &str)> {
    if s.is_empty() {
        return None;
    }
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let (num, rest) = s.split_at(end);
    num.parse::<u64>().ok().map(|v| (v, rest))
}

/// Leading `[\d.]+` with at least one digit. Returns (value, raw, rest).
fn parse_number_raw(s: &str) -> Option<(f64, &str, &str)> {
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let raw = &s[..end];
    if !raw.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: f64 = raw.parse().ok()?;
    Some((val, raw, &s[end..]))
}

/// Upstream size token `([\d.]+\s*(?:[KMGT]i?B|B))`. Returns captured text
/// (trimmed, internal spacing preserved) and the remainder.
fn parse_size_token(s: &str) -> Option<(String, &str)> {
    let (_, _, rest0) = parse_number_raw(s)?;
    let consumed_num = s.len() - rest0.len();
    let rest = skip_ws(rest0);
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    let upper = first.to_ascii_uppercase();
    let mut unit_len = first.len_utf8();
    if matches!(upper, 'K' | 'M' | 'G' | 'T') {
        // optional I, then required B
        let mut it = rest[unit_len..].char_indices();
        if let Some((pos, second)) = it.next() {
            if second.eq_ignore_ascii_case(&'i') {
                unit_len += pos + second.len_utf8();
                if let Some((pos2, third)) = rest[unit_len..].char_indices().next() {
                    if !third.eq_ignore_ascii_case(&'b') {
                        return None;
                    }
                    unit_len += pos2 + third.len_utf8();
                } else {
                    return None;
                }
            } else if second.eq_ignore_ascii_case(&'b') {
                unit_len += pos + second.len_utf8();
            } else {
                return None;
            }
        } else {
            return None;
        }
    } else if upper == 'B' {
        // single B
    } else {
        return None;
    }
    let total = consumed_num + (rest0.len() - rest.len()) + unit_len;
    Some((s[..total].trim().to_string(), &s[total..]))
}

fn parse_frag(s: &str) -> Option<(u64, u64)> {
    let idx = s.find("(frag")?;
    let rest = skip_ws(&s[idx + 5..]);
    let (cur, rest) = parse_digits_full(rest)?;
    let rest = rest.strip_prefix('/')?;
    let (total, rest) = parse_digits_full(rest)?;
    if !rest.starts_with(')') {
        return None;
    }
    Some((cur, total))
}

fn parse_download_pct(s: &str) -> Option<(f64, String, Option<String>)> {
    let rest = s.strip_prefix("[download]")?;
    if !rest.starts_with(|c: char| c.is_whitespace()) {
        return None;
    }
    let rest = skip_ws(rest);
    let (pct, _, rest) = parse_number_raw(rest)?;
    let rest = rest.strip_prefix('%')?;
    let rest = skip_ws(rest);
    if !rest
        .get(..2)
        .map(|p| p.eq_ignore_ascii_case("of"))
        .unwrap_or(false)
    {
        return None;
    }
    let mut rest = &rest[2..];
    rest = skip_ws(rest);
    if let Some(r) = rest.strip_prefix('~') {
        rest = skip_ws(r);
    }
    let (size, rest) = parse_size_token(rest)?;
    let speed = find_speed_at(rest);
    Some((pct, size, speed))
}

fn parse_hms(s: &str) -> Option<(f64, &str)> {
    let (h, rest) = parse_digits_full(s)?;
    let rest = rest.strip_prefix(':')?;
    let (m, rest) = parse_digits_full(rest)?;
    let rest = rest.strip_prefix(':')?;
    let (sec, _, rest) = parse_number_raw(rest)?;
    Some((h as f64 * 3600.0 + m as f64 * 60.0 + sec, rest))
}

fn parse_duration_line(s: &str) -> Option<f64> {
    let idx = s.find("Duration:")?;
    let rest = skip_ws(&s[idx + "Duration:".len()..]);
    let (total, _) = parse_hms(rest)?;
    Some(total)
}

struct FfmpegMatch {
    size_raw: String,
    elapsed_secs: f64,
}

fn parse_ffmpeg_line(s: &str) -> Option<FfmpegMatch> {
    let idx = find_ci(s, "size=")?;
    let rest = skip_ws(&s[idx + 5..]);
    let (_, _, rest0) = parse_number_raw(rest)?;
    let after_num_ws = skip_ws(rest0);
    // word \w+
    let word_end = after_num_ws
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after_num_ws.len());
    if word_end == 0 {
        return None;
    }
    let size_raw = rest[..rest.len() - after_num_ws.len() + word_end].to_string();
    let rest = skip_ws(&after_num_ws[word_end..]);
    let rest = rest
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("time="))
        .and_then(|_| rest.get(5..))?;
    let (elapsed, _) = parse_hms(rest)?;
    Some(FfmpegMatch {
        size_raw: size_raw.trim().to_string(),
        elapsed_secs: elapsed,
    })
}

fn parse_speed_x(s: &str) -> Option<String> {
    let idx = find_ci(s, "speed=")?;
    let rest = skip_ws(&s[idx + 6..]);
    let (_val, raw, rest) = parse_number_raw(rest)?;
    if !rest.starts_with(|c: char| c.eq_ignore_ascii_case(&'x')) {
        return None;
    }
    Some(format!("{raw}x"))
}

fn timeout_at_start_ws(s: &str) -> bool {
    // `timed?\s*out` at the start of `s` (upstream Got-error form).
    let Some(r) = s.strip_prefix("time") else {
        return false;
    };
    let r = r.strip_prefix('d').unwrap_or(r);
    let r = r.trim_start_matches(|c: char| c.is_whitespace());
    r.starts_with("out")
}

fn contains_timed_out(s: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = s[from..].find("time") {
        if timeout_at_start_ws(&s[from + rel..]) {
            return true;
        }
        from += rel + 4;
    }
    false
}

fn retry_message(s: &str) -> Option<String> {
    // Upstream (downloads.js retry branch):
    //   /Retrying\s+\(\d+\/\d+\)/i
    //   | /Got error:.*timed?\s*out/i
    //   | /Read timed? out/i        (single spaces are literal)
    if let Some(idx) = find_ci(s, "retrying") {
        let after = &s[idx + "retrying".len()..];
        if after.starts_with(|c: char| c.is_whitespace()) {
            let rest = skip_ws(after);
            if let Some(r) = rest.strip_prefix('(') {
                if let Some((a, r2)) = parse_digits_full(r) {
                    if let Some(r3) = r2.strip_prefix('/') {
                        if let Some((b, r4)) = parse_digits_full(r3) {
                            if r4.starts_with(')') {
                                return Some(format!("Retrying… ({a}/{b})"));
                            }
                        }
                    }
                }
            }
        }
    }
    let lower = s.to_ascii_lowercase();
    if let Some(idx) = lower.find("got error:") {
        if contains_timed_out(&lower[idx + "got error:".len()..]) {
            return Some("Retrying…".to_string());
        }
    }
    let mut from = 0;
    while let Some(rel) = lower[from..].find("read ") {
        let start = from + rel + "read ".len();
        let tail = &lower[start..];
        if let Some(r) = tail.strip_prefix("time") {
            let r = r.strip_prefix('d').unwrap_or(r);
            if let Some(r2) = r.strip_prefix(' ') {
                if r2.starts_with("out") {
                    return Some("Retrying…".to_string());
                }
            }
        }
        from = start;
    }
    None
}

/// `\bat\s+(size/s)` case-insensitive.
fn find_speed_at(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find("at") {
        let idx = from + rel;
        let before_ok = idx == 0
            || !lower.as_bytes()[idx - 1].is_ascii_alphanumeric()
                && lower.as_bytes()[idx - 1] != b'_';
        let after = &s[idx + 2..];
        let ws_ok = after.starts_with(|c: char| c.is_whitespace());
        if before_ok && ws_ok {
            let rest = skip_ws(after);
            if let Some((size, rest2)) = parse_size_token(rest) {
                if let Some(slash_s) = rest2.get(..2) {
                    if slash_s.eq_ignore_ascii_case("/s") {
                        return Some(format!("{size}{slash_s}"));
                    }
                }
            }
        }
        from = idx + 2;
    }
    None
}

/// `\bof\s+~?\s*(size)\b` case-insensitive.
fn find_size_of(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find("of") {
        let idx = from + rel;
        let before_ok = idx == 0
            || !lower.as_bytes()[idx - 1].is_ascii_alphanumeric()
                && lower.as_bytes()[idx - 1] != b'_';
        let after = &s[idx + 2..];
        let ws_ok = after.starts_with(|c: char| c.is_whitespace());
        if before_ok && ws_ok {
            let mut rest = skip_ws(after);
            if let Some(r) = rest.strip_prefix('~') {
                rest = skip_ws(r);
            }
            if let Some((size, rest2)) = parse_size_token(rest) {
                let boundary = rest2
                    .chars()
                    .next()
                    .map(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(true);
                if boundary {
                    return Some(size);
                }
            }
        }
        from = idx + 2;
    }
    None
}

fn parse_total_fragments(s: &str) -> Option<u64> {
    let idx = s.find("Total fragments:")?;
    let rest = skip_ws(&s[idx + "Total fragments:".len()..]);
    parse_digits_full(rest).map(|(v, _)| v)
}

fn parse_destination(s: &str) -> Option<String> {
    let rest = s.strip_prefix("[download] Destination:")?;
    let rest = skip_ws(rest);
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_merger(s: &str) -> Option<String> {
    let marker = "[Merger] Merging formats into \"";
    let idx = s.find(marker)?;
    let rest = &s[idx + marker.len()..];
    let last_q = rest.rfind('"')?;
    let captured = &rest[..last_q];
    if captured.is_empty() {
        None
    } else {
        Some(captured.to_string())
    }
}

fn is_suppressed(s: &str, last_message: &str) -> bool {
    if last_message.starts_with("Fragment") || last_message.starts_with("Retrying") {
        return true;
    }
    if let Some(idx) = find_ci(s, "Sleeping") {
        let rest = skip_ws(&s[idx + "Sleeping".len()..]);
        if let Some((_, _, r)) = parse_number_raw(rest) {
            let r = skip_ws(r);
            if r.get(..7)
                .map(|p| p.eq_ignore_ascii_case("seconds"))
                .unwrap_or(false)
            {
                return true;
            }
        }
    }
    let lower_start = s.to_ascii_lowercase();
    lower_start.starts_with("[yt-dlp debug]") || lower_start.starts_with("[debug]")
}

fn apply_update(entry: &mut DownloadEntry, update: &Map<String, Value>) {
    for (key, val) in update {
        match key.as_str() {
            "progress" => entry.progress = val.as_f64().unwrap_or(entry.progress),
            "speed" => {
                if let Some(v) = val.as_str() {
                    entry.speed = v.to_string();
                }
            }
            "size" => {
                if let Some(v) = val.as_str() {
                    entry.size = v.to_string();
                }
            }
            "lastMessage" => {
                if let Some(v) = val.as_str() {
                    entry.last_message = v.to_string();
                }
            }
            "filePath" => {
                entry.file_path = val.as_str().map(|s| s.to_string());
            }
            "totalFragments" => {
                entry.total_fragments = val.as_u64().unwrap_or(entry.total_fragments)
            }
            "completedFragments" => {
                entry.completed_fragments = val.as_u64().unwrap_or(entry.completed_fragments)
            }
            _ => {}
        }
    }
}

fn make_payload(id: &str, update: &Map<String, Value>, status: &str) -> Value {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(id));
    for (k, v) in update {
        obj.insert(k.clone(), v.clone());
    }
    obj.insert("status".into(), json!(status));
    Value::Object(obj)
}

/// Upstream `handleLine`: parse one output line, update the entry, and
/// return the `download-progress` payload to emit (if any).
fn handle_line(inner_m: &Mutex<DownloadsInner>, id: &str, raw_line: &str) -> Option<Value> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut inner = lock_inner(inner_m);
    let idx = inner.downloads.iter().position(|d| d.id == id)?;
    if inner.downloads[idx].status != "downloading" {
        // Terminal (completed/error/cancelled): suppress late lines so a
        // killed or finished entry is never mutated or re-emitted.
        return None;
    }
    let total_snapshot = inner.downloads[idx].total_fragments;
    let last_snapshot = inner.downloads[idx].last_message.clone();
    let ffmpeg_total_snapshot = inner.downloads[idx].ffmpeg_total_secs;

    let frag = parse_frag(trimmed);
    let mut update: Map<String, Value> = Map::new();

    if let Some((cur, total)) = frag {
        update.insert("completedFragments".into(), json!(cur));
        update.insert("totalFragments".into(), json!(total));
        if total > 0 {
            let progress = (((cur as f64 / total as f64) * 100.0).round() as i64).min(99);
            update.insert("progress".into(), json!(progress));
        }
        update.insert(
            "lastMessage".into(),
            json!(format!("Fragment {cur} / {total}")),
        );
    }

    if frag.is_none() && total_snapshot == 0 {
        if let Some((pct, size, speed)) = parse_download_pct(trimmed) {
            let progress = (pct.round() as i64).min(99);
            update.insert("progress".into(), json!(progress));
            update.insert("size".into(), json!(size));
            if let Some(sp) = speed {
                update.insert("speed".into(), json!(sp));
            }
            update.insert(
                "lastMessage".into(),
                json!(format!("{}% of {size}", pct.round() as i64)),
            );
        }
    }

    if let Some(total_secs) = parse_duration_line(trimmed) {
        if total_secs > 0.0 {
            inner.downloads[idx].ffmpeg_total_secs = total_secs;
        }
        return None;
    }

    if let Some(fm) = parse_ffmpeg_line(trimmed) {
        if ffmpeg_total_snapshot > 0.0 {
            let progress =
                (((fm.elapsed_secs / ffmpeg_total_snapshot) * 100.0).round() as i64).min(99);
            update.insert("progress".into(), json!(progress));
        }
        let size_str = match fm.size_raw.to_ascii_lowercase().find("kb") {
            _ => {
                // `([\d.]+)\s*kB` conversion
                let parsed: Option<f64> = parse_number_raw(fm.size_raw.trim()).map(|(v, _, _)| v);
                if fm.size_raw.to_ascii_lowercase().contains("kb") {
                    if let Some(kb) = parsed {
                        let mb = kb / 1024.0;
                        if mb >= 1024.0 {
                            format!("{:.1} GiB", mb / 1024.0)
                        } else {
                            format!("{mb:.1} MiB")
                        }
                    } else {
                        fm.size_raw.trim().to_string()
                    }
                } else {
                    fm.size_raw.trim().to_string()
                }
            }
        };
        update.insert("size".into(), json!(size_str));
        if let Some(sp) = parse_speed_x(trimmed) {
            update.insert("speed".into(), json!(sp));
        }
        let size_now = update
            .get("size")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let speed_now = update
            .get("speed")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let msg = if speed_now.is_empty() {
            format!("Processing… {size_now}")
        } else {
            format!("Processing… {size_now} at {speed_now}")
        };
        update.insert("lastMessage".into(), json!(msg));
    }

    if let Some(msg) = retry_message(trimmed) {
        update.insert("speed".into(), json!("0 MB/s"));
        update.insert("lastMessage".into(), json!(msg));
        apply_update(&mut inner.downloads[idx], &update);
        let status = inner.downloads[idx].status.clone();
        return Some(make_payload(id, &update, &status));
    }

    if let Some(sp) = find_speed_at(trimmed) {
        update.insert("speed".into(), json!(sp));
    }
    if let Some(sz) = find_size_of(trimmed) {
        update.insert("size".into(), json!(sz));
    }

    if let Some(total) = parse_total_fragments(trimmed) {
        let mut u: Map<String, Value> = Map::new();
        u.insert("totalFragments".into(), json!(total));
        u.insert("completedFragments".into(), json!(0));
        u.insert(
            "lastMessage".into(),
            json!(format!("HLS: {total} fragments")),
        );
        apply_update(&mut inner.downloads[idx], &u);
        let status = inner.downloads[idx].status.clone();
        return Some(make_payload(id, &u, &status));
    }

    if let Some(dest) = parse_destination(trimmed) {
        let mut u: Map<String, Value> = Map::new();
        u.insert("filePath".into(), json!(dest));
        u.insert("lastMessage".into(), json!("Downloading…"));
        apply_update(&mut inner.downloads[idx], &u);
        let status = inner.downloads[idx].status.clone();
        return Some(make_payload(id, &u, &status));
    }

    if let Some(merged) = parse_merger(trimmed) {
        let mut u: Map<String, Value> = Map::new();
        u.insert("filePath".into(), json!(merged));
        u.insert("lastMessage".into(), json!("Merging…"));
        u.insert("progress".into(), json!(99));
        apply_update(&mut inner.downloads[idx], &u);
        let status = inner.downloads[idx].status.clone();
        return Some(make_payload(id, &u, &status));
    }

    if update.is_empty() {
        if !is_suppressed(trimmed, &last_snapshot) {
            update.insert("lastMessage".into(), json!(trimmed));
        }
    }

    if update.is_empty() {
        None
    } else {
        apply_update(&mut inner.downloads[idx], &update);
        let status = inner.downloads[idx].status.clone();
        Some(make_payload(id, &update, &status))
    }
}

// ── Completion (upstream proc.on("close")) ───────────────────────────────────

fn js_extname(path_str: &str) -> String {
    let sep = path_str.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
    match path_str[sep..].rfind('.') {
        Some(dot_rel) => {
            let dot = sep + dot_rel;
            if dot == sep {
                String::new()
            } else {
                path_str[dot..].to_string()
            }
        }
        None => String::new(),
    }
}

fn strip_extension(path_str: &str) -> String {
    let ext = js_extname(path_str);
    if ext.is_empty() {
        path_str.to_string()
    } else {
        path_str[..path_str.len() - ext.len()].to_string()
    }
}

fn sanitize_media_name(name: &str) -> String {
    let bad = |c: char| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20
    };
    let mut out = String::new();
    let mut last_ws = true; // also trims leading
    for c in name.chars() {
        if bad(c) {
            continue;
        }
        if c.is_whitespace() {
            if !last_ws {
                out.push(' ');
                last_ws = true;
            }
            continue;
        }
        out.push(c);
        last_ws = false;
    }
    out.trim().to_string()
}

fn finalize_download(
    inner_m: &Mutex<DownloadsInner>,
    id: &str,
    code: Option<i32>,
    stderr_buf: &str,
    store_path: &Path,
) -> Option<(Value, Vec<SubtitleJob>)> {
    let mut inner = lock_inner(inner_m);
    let idx = inner.downloads.iter().position(|d| d.id == id)?;
    if inner.downloads[idx].status == "completed" || inner.downloads[idx].status == "error" {
        return None;
    }
    let completed_at = now_ms();
    let code_str = code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "null".to_string());
    let entry = &mut inner.downloads[idx];

    let status = if code == Some(0) {
        "completed"
    } else {
        "error"
    };
    entry.status = status.to_string();
    entry.completed_at = Some(completed_at);

    if code == Some(0) {
        entry.progress = 100.0;
        if let Some(log) = entry.log_path.take() {
            let _ = fs::remove_file(&log);
        }
    } else {
        if let Some(log) = &entry.log_path {
            let sep = "─".repeat(60);
            let footer = format!(
                "{sep}\nFailed: exit code {code_str}\nFinished: {}\n",
                format_iso8601_utc(completed_at)
            );
            if let Ok(mut f) = OpenOptions::new().append(true).open(log) {
                let _ = write!(f, "{footer}");
            }
        }
        let error_line = stderr_buf
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .rev()
            .find(|l| {
                let low = l.to_ascii_lowercase();
                low.contains("error")
                    || low.contains("failed")
                    || low.contains("unable")
                    || low.contains("cannot")
                    || low.contains("denied")
            })
            .unwrap_or("")
            .to_string();
        let prev = entry.last_message.clone();
        let base = if !error_line.is_empty() {
            error_line
        } else {
            prev
        };
        entry.last_message = if !base.is_empty() {
            format!("{base} (exit {code_str})")
        } else {
            format!("Download failed (exit code {code_str})")
        };
    }

    // Detect output file if destination line wasn't caught.
    if code == Some(0) && entry.file_path.is_none() {
        let dl = entry.download_path.clone();
        if let Ok(rd) = fs::read_dir(&dl) {
            let mut candidates: Vec<(PathBuf, u128)> = Vec::new();
            for e in rd.flatten() {
                let fname = e.file_name().to_string_lossy().into_owned();
                let lower = fname.to_ascii_lowercase();
                if VIDEO_EXTS_FINALIZE.iter().any(|ext| lower.ends_with(ext)) {
                    if let Ok(meta) = e.metadata() {
                        let mtime = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        candidates.push((e.path(), mtime));
                    }
                }
            }
            candidates.sort_by(|a, b| b.1.cmp(&a.1));
            if let Some((p, _)) = candidates.into_iter().next() {
                entry.file_path = Some(p.to_string_lossy().into_owned());
            }
        }
    }

    // Rename file to proper media name.
    if code == Some(0) {
        if let Some(fp) = entry.file_path.clone() {
            let ext = {
                let e = js_extname(&fp);
                if e.is_empty() { ".mp4".to_string() } else { e }
            };
            let safe_name = sanitize_media_name(&entry.name);
            if !safe_name.is_empty() {
                let new_path = Path::new(&entry.download_path).join(format!("{safe_name}{ext}"));
                let new_str = new_path.to_string_lossy().into_owned();
                if new_str != fp {
                    if fs::rename(&fp, &new_path).is_ok() {
                        entry.file_path = Some(new_str);
                    }
                }
            }
        }
    }

    // Real file size from disk.
    if let Some(fp) = entry.file_path.clone() {
        if let Ok(meta) = fs::metadata(&fp) {
            entry.size = format_bytes_js(meta.len());
        }
    }

    // Subtitle jobs (upstream naming), downloaded after final event by caller.
    let jobs = if code == Some(0) && !entry.subtitles.is_empty() && entry.file_path.is_some() {
        let video_base = strip_extension(entry.file_path.as_deref().unwrap_or(""));
        let mut lang_counter: HashMap<String, usize> = HashMap::new();
        let mut jobs: Vec<SubtitleJob> = Vec::new();
        for sub in &entry.subtitles.clone() {
            let url_clean = sub
                .url
                .split('?')
                .next()
                .unwrap_or("")
                .split('#')
                .next()
                .unwrap_or("")
                .to_string();
            let url_ext_clean = js_extname(&url_clean)
                .to_ascii_lowercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
                .collect::<String>();
            let name_ext_clean = sub
                .name
                .as_deref()
                .map(|n| {
                    js_extname(n)
                        .to_ascii_lowercase()
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
                        .collect::<String>()
                })
                .unwrap_or_default();
            let sub_ext = if KNOWN_SUB_EXTS.contains(&url_ext_clean.as_str()) {
                url_ext_clean.clone()
            } else if KNOWN_SUB_EXTS.contains(&name_ext_clean.as_str()) {
                name_ext_clean.clone()
            } else {
                ".srt".to_string()
            };
            // Upstream: safeLang = (lang || "unknown") with [^a-z0-9_-]
            // stripped and NO empty fallback ("!!!" -> "" -> "video..srt").
            let lang_for_naming = match &sub.lang {
                Some(s) if !s.is_empty() => s.clone(),
                _ => "unknown".to_string(),
            };
            let safe_lang = subtitle_safe_lang(&lang_for_naming);
            let dest = subtitle_dest_path(&video_base, &safe_lang, &sub_ext, &mut lang_counter);
            jobs.push(SubtitleJob {
                url: sub.url.clone(),
                dest,
                lang: lang_for_naming,
                file_id: sub.file_id.clone(),
            });
        }
        jobs
    } else {
        Vec::new()
    };

    let entry = &inner.downloads[idx];
    let mut obj = Map::new();
    obj.insert("id".into(), json!(id));
    obj.insert("name".into(), json!(entry.name));
    obj.insert("status".into(), json!(entry.status));
    obj.insert("progress".into(), json!(entry.progress));
    obj.insert("completedAt".into(), json!(entry.completed_at));
    obj.insert("filePath".into(), json!(entry.file_path));
    obj.insert("size".into(), json!(entry.size));
    obj.insert(
        "completedFragments".into(),
        json!(entry.completed_fragments),
    );
    obj.insert("totalFragments".into(), json!(entry.total_fragments));
    obj.insert("lastMessage".into(), json!(entry.last_message));
    obj.insert("logPath".into(), json!(entry.log_path));
    let payload = Value::Object(obj);

    save_store_locked(&inner, store_path);
    Some((payload, jobs))
}

/// Upstream safeLang: strip every char outside [a-z0-9_-] (the JS regex
/// class is ASCII; an all-stripped input yields empty with NO fallback).
pub(crate) fn subtitle_safe_lang(lang_for_naming: &str) -> String {
    lang_for_naming
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

/// Shared subtitle destination naming: base.safeLang + suffix + ext with
/// a per-safeLang counter (first use no suffix, then .1, .2).
pub(crate) fn subtitle_dest_path(
    video_base: &str,
    safe_lang: &str,
    sub_ext: &str,
    lang_counter: &mut HashMap<String, usize>,
) -> String {
    let counter = lang_counter.entry(safe_lang.to_string()).or_insert(0);
    let l_idx = *counter;
    *counter += 1;
    let suffix = if l_idx > 0 {
        format!(".{l_idx}")
    } else {
        String::new()
    };
    let ext = if sub_ext.starts_with('.') {
        sub_ext.to_string()
    } else {
        format!(".{sub_ext}")
    };
    format!("{video_base}.{safe_lang}{suffix}{ext}")
}

fn complete_subtitles(
    inner_m: &Mutex<DownloadsInner>,
    id: &str,
    jobs: &[SubtitleJob],
    store_path: &Path,
) -> Option<Value> {
    let mut results: Vec<SubtitlePathEntry> = Vec::new();
    for job in jobs {
        if download_subtitle_file(&job.url, &job.dest) {
            results.push(SubtitlePathEntry {
                lang: job.lang.clone(),
                path: job.dest.clone(),
                file_id: job.file_id.clone(),
                source: None,
                release: None,
            });
        }
    }
    let mut inner = lock_inner(inner_m);
    let entry = inner.downloads.iter_mut().find(|d| d.id == id)?;
    entry.subtitle_paths = results;
    let payload = json!({
        "id": id,
        "subtitlePaths": entry.subtitle_paths,
    });
    save_store_locked(&inner, store_path);
    Some(payload)
}

/// Merge newly downloaded subtitle paths into the registry entry whose
/// filePath matches (exact string or canonical), deduping by file_id
/// against existing entries exactly like upstream download-subtitles-for-file,
/// then save the store. No matching entry = no-op (upstream behaviour).
pub(crate) fn register_subtitle_paths(
    state: &DownloadsState,
    store_path: &Path,
    file_path: &str,
    new_paths: Vec<SubtitlePathEntry>,
) {
    if new_paths.is_empty() {
        return;
    }
    let mut inner = lock_inner(&state.inner);
    let target = canonicalize_path(Path::new(file_path));
    let Some(entry) = inner.downloads.iter_mut().find(|d| {
        d.file_path.as_deref().map_or(false, |fp| {
            fp == file_path || canonicalize_path(Path::new(fp)) == target
        })
    }) else {
        return;
    };
    let existing_file_ids: HashSet<String> = entry
        .subtitle_paths
        .iter()
        .filter_map(|sp| sp.file_id.as_ref())
        .filter(|v| js_truthy_value(v))
        .map(js_string_value)
        .collect();
    entry
        .subtitle_paths
        .extend(new_paths.into_iter().filter(|r| match &r.file_id {
            None => true,
            Some(v) if !js_truthy_value(v) => true,
            Some(v) => !existing_file_ids.contains(&js_string_value(v)),
        }));
    save_store_locked(&inner, store_path);
}

/// Remove one subtitle path from a registry entry (exact or canonical path
/// match) and save the store, mirroring upstream delete-subtitle-file.
pub(crate) fn prune_subtitle_path(
    state: &DownloadsState,
    store_path: &Path,
    download_id: &str,
    subtitle_path: &str,
) {
    let mut inner = lock_inner(&state.inner);
    let target = if subtitle_path.is_empty() {
        None
    } else {
        Some(canonicalize_path(Path::new(subtitle_path)))
    };
    let Some(entry) = inner.downloads.iter_mut().find(|d| d.id == download_id) else {
        return;
    };
    entry.subtitle_paths.retain(|sp| {
        if sp.path == subtitle_path {
            return false;
        }
        match &target {
            Some(t) => canonicalize_path(Path::new(&sp.path)) != *t,
            None => true,
        }
    });
    save_store_locked(&inner, store_path);
}

// ── Subtitle file download (upstream downloadSubtitleFile) ───────────────────

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn url_origin(url: &str) -> String {
    // Parsed origin serialization: scheme + host, non-default port only,
    // userinfo omitted entirely (never send credentials as Referer).
    match reqwest::Url::parse(url) {
        Ok(parsed) => parsed.origin().ascii_serialization(),
        Err(_) => String::new(),
    }
}

pub(crate) fn download_subtitle_file(url: &str, dest_path: &str) -> bool {
    if let Some(rest) = url.strip_prefix("file:") {
        // file://host/path | file:///path | file:/path ; URL pathname drops host
        let path_part: &str = if let Some(after) = rest.strip_prefix("//") {
            match after.find('/') {
                Some(i) => &after[i..],
                None => "",
            }
        } else {
            rest
        };
        let decoded = percent_decode(path_part);
        return fs::copy(&decoded, dest_path).is_ok();
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    let origin = url_origin(url);
    let client = match reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(10))
        .tcp_nodelay(true)
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut response = match client
        .get(url)
        .header("User-Agent", SUBTITLE_UA)
        .header("Referer", &origin)
        .header("Accept", "*/*")
        .send()
    {
        Ok(r) => r,
        Err(_) => return false,
    };
    // Exactly 200 (not any 2xx), matching upstream's status !== 200 check.
    // No file is created before this point, so a non-200 leaves nothing.
    if response.status() != reqwest::StatusCode::OK {
        return false;
    }
    let mut file = match fs::File::create(dest_path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    match std::io::copy(&mut response, &mut file) {
        Ok(_) => true,
        Err(_) => {
            drop(file);
            let _ = fs::remove_file(dest_path);
            false
        }
    }
}

/// Handle-based variant for flows that already own an open staging file
/// (created O_EXCL by the caller): the checked/created handle is the
/// written handle, so no path reopen race exists between create and write.
/// Same fetch semantics as download_subtitle_file for http(s) (20s timeout,
/// Firefox UA + origin Referer, exactly-200), but it never touches the
/// filesystem by path: on success it seeks to 0, truncates and copies into
/// the handle; on any failure before the copy it returns false having
/// written nothing (caller owns cleanup of the staging file). No file:
/// support here — that stays in the path-based helper for the internal
/// completion path only.
pub(crate) fn download_subtitle_file_to_handle(url: &str, file: &mut fs::File) -> bool {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return false;
    }
    let origin = url_origin(url);
    let client = match reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(10))
        .tcp_nodelay(true)
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut response = match client
        .get(url)
        .header("User-Agent", SUBTITLE_UA)
        .header("Referer", &origin)
        .header("Accept", "*/*")
        .send()
    {
        Ok(r) => r,
        Err(_) => return false,
    };
    if response.status() != reqwest::StatusCode::OK {
        return false;
    }
    if file.seek(SeekFrom::Start(0)).is_err() || file.set_len(0).is_err() {
        return false;
    }
    std::io::copy(&mut response, file).is_ok()
}

// ── Commands: get / delete / show / exists / scan ────────────────────────────

#[tauri::command]
pub fn get_downloads(state: State<'_, DownloadsState>) -> Vec<DownloadEntry> {
    lock_inner(&state.inner).downloads.clone()
}

#[derive(Debug, Clone, Serialize)]
pub struct DeleteDownloadResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn delete_path_allowed(requested: &Path, entry: &DownloadEntry) -> bool {
    let req = canonicalize_path(requested);
    if let Some(fp) = &entry.file_path {
        if req == canonicalize_path(Path::new(fp)) {
            return true;
        }
    }
    for sp in &entry.subtitle_paths {
        if req == canonicalize_path(Path::new(&sp.path)) {
            return true;
        }
    }
    if !entry.download_path.is_empty() {
        let root = canonicalize_path(Path::new(&entry.download_path));
        if req == root || req.starts_with(&root) {
            return true;
        }
    }
    false
}

fn delete_download_inner(
    state: &DownloadsState,
    store_path: &Path,
    id: &str,
    file_path: Option<&str>,
) -> Result<DeleteDownloadResult, String> {
    let entry_clone = lock_inner(&state.inner)
        .downloads
        .iter()
        .find(|d| d.id == id)
        .cloned();
    // A caller-supplied path must be the entry file, a subtitle path, or
    // inside the entry download folder. Anything else (including any path
    // for an unknown entry) is rejected before anything is killed/deleted.
    if let Some(fp) = file_path {
        let allowed = entry_clone
            .as_ref()
            .map(|e| delete_path_allowed(Path::new(fp), e))
            .unwrap_or(false);
        if !allowed {
            return Err("file path is outside the download folder".to_string());
        }
    }
    let proc_to_kill = lock_inner(&state.inner).procs.remove(id);
    if let Some(mut child) = proc_to_kill {
        let _ = child.kill();
        let _ = child.wait();
    }
    // Upstream deletes the main file only when the caller passes filePath.
    // A missing (but allowed) file is idempotent Ok, per upstream's
    // exists-check before unlink.
    if let Some(fp) = file_path {
        let p = Path::new(fp);
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }
    if let Some(entry) = &entry_clone {
        for sp in &entry.subtitle_paths {
            let p = Path::new(&sp.path);
            if p.exists() {
                let _ = fs::remove_file(p);
            }
        }
        if !entry.download_path.is_empty() {
            cleanup_temp_files(Path::new(&entry.download_path));
        }
    }
    {
        let mut inner = lock_inner(&state.inner);
        inner.downloads.retain(|d| d.id != id);
        save_store_locked(&inner, store_path);
    }
    Ok(DeleteDownloadResult {
        ok: true,
        error: None,
    })
}

#[tauri::command]
pub fn delete_download(
    state: State<'_, DownloadsState>,
    app: AppHandle,
    id: String,
    file_path: Option<String>,
) -> Result<DeleteDownloadResult, String> {
    let store_path = downloads_store_path(&app).unwrap_or_else(|| PathBuf::from("downloads.json"));
    delete_download_inner(&state, &store_path, &id, file_path.as_deref())
}

fn normalize_path(p: &Path) -> PathBuf {
    canonicalize_path(p)
}

/// Symlink-safe canonicalization: canonicalize the deepest existing
/// ancestor, then append the remaining suffix components (handling `.`/`..`
/// within the suffix). Nonexistent tails therefore resolve through any
/// symlinked ancestor instead of being compared lexically.
pub(crate) fn canonicalize_path(p: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(p) {
        return canon;
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }
    enum Suffix {
        Normal(std::ffi::OsString),
        ParentDir,
    }
    let mut suffix: Vec<Suffix> = Vec::new();
    let mut cur = abs.clone();
    loop {
        if let Ok(canon) = fs::canonicalize(&cur) {
            let mut out = canon;
            for comp in suffix.iter().rev() {
                match comp {
                    Suffix::Normal(name) => out.push(name),
                    Suffix::ParentDir => {
                        out.pop();
                    }
                }
            }
            return out;
        }
        match cur.components().last() {
            Some(Component::Normal(name)) => {
                suffix.push(Suffix::Normal(name.to_os_string()));
                cur.pop();
            }
            Some(Component::ParentDir) => {
                suffix.push(Suffix::ParentDir);
                cur.pop();
            }
            _ => return abs,
        }
        if cur.as_os_str().is_empty() {
            return abs;
        }
    }
}

fn path_is_in_known_downloads(path: &Path, entries: &[DownloadEntry]) -> bool {
    let req = normalize_path(path);
    for entry in entries {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if !entry.download_path.is_empty() {
            candidates.push(PathBuf::from(&entry.download_path));
        }
        for sp in &entry.subtitle_paths {
            if !sp.path.is_empty() {
                candidates.push(PathBuf::from(&sp.path));
            }
        }
        for cand in candidates {
            let cand_n = normalize_path(&cand);
            if req == cand_n || req.starts_with(&cand_n) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DeleteAllDownloadsResult {
    pub ok: bool,
    pub deleted: u64,
    pub errors: u64,
}

// Delete-all containment: recorded paths must sit inside the entry's
// download folder (canonicalized) — unlike single delete_download, whose
// equality-with-recorded-path validation stays untouched (Task 16).
fn delete_all_path_allowed(requested: &Path, entry: &DownloadEntry) -> bool {
    if entry.download_path.is_empty() {
        return false;
    }
    let req = canonicalize_path(requested);
    let root = canonicalize_path(Path::new(&entry.download_path));
    req == root || req.starts_with(&root)
}

fn delete_all_snapshot(state: &DownloadsState) -> Vec<String> {
    lock_inner(&state.inner)
        .downloads
        .iter()
        .map(|e| e.id.clone())
        .collect()
}

fn delete_all_downloads_inner(
    state: &DownloadsState,
    store_path: &Path,
) -> DeleteAllDownloadsResult {
    let snapshot_ids = delete_all_snapshot(state);
    delete_all_with_snapshot(state, store_path, &snapshot_ids)
}

fn delete_all_with_snapshot(
    state: &DownloadsState,
    store_path: &Path,
    snapshot_ids: &[String],
) -> DeleteAllDownloadsResult {
    let entries: Vec<DownloadEntry> = lock_inner(&state.inner)
        .downloads
        .iter()
        .filter(|e| snapshot_ids.iter().any(|id| id == &e.id))
        .cloned()
        .collect();
    let mut deleted: u64 = 0;
    let mut errors: u64 = 0;
    for entry in &entries {
        let proc_to_kill = lock_inner(&state.inner).procs.remove(&entry.id);
        if let Some(mut child) = proc_to_kill {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(fp) = &entry.file_path {
            let p = Path::new(fp);
            if p.exists() {
                if delete_all_path_allowed(p, entry) {
                    match fs::remove_file(p) {
                        Ok(()) => deleted += 1,
                        Err(_) => errors += 1,
                    }
                } else {
                    errors += 1;
                }
            }
        }
        for sp in &entry.subtitle_paths {
            let p = Path::new(&sp.path);
            if p.exists() && delete_all_path_allowed(p, entry) {
                let _ = fs::remove_file(p);
            }
        }
        if !entry.download_path.is_empty() {
            cleanup_temp_files(Path::new(&entry.download_path));
        }
    }
    {
        let mut inner = lock_inner(&state.inner);
        let snapshot: std::collections::HashSet<&str> =
            snapshot_ids.iter().map(|s| s.as_str()).collect();
        inner
            .downloads
            .retain(|d| !snapshot.contains(d.id.as_str()));
        // Drop tokens belonging to removed entries (token path equals a
        // removed file/subtitle or sits inside its download folder).
        let removed_paths: Vec<PathBuf> = entries
            .iter()
            .flat_map(|e| {
                let mut v: Vec<PathBuf> = Vec::new();
                if let Some(fp) = &e.file_path {
                    v.push(PathBuf::from(fp));
                }
                for sp in &e.subtitle_paths {
                    v.push(PathBuf::from(&sp.path));
                }
                if !e.download_path.is_empty() {
                    v.push(PathBuf::from(&e.download_path));
                }
                v
            })
            .collect();
        let removed_canon: Vec<PathBuf> =
            removed_paths.iter().map(|r| canonicalize_path(r)).collect();
        inner.tokens.retain(|_, p| {
            let pc = canonicalize_path(p);
            !removed_canon.iter().any(|r| &pc == r || pc.starts_with(r))
        });
        save_store_locked(&inner, store_path);
    }
    DeleteAllDownloadsResult {
        ok: true,
        deleted,
        errors,
    }
}

#[tauri::command]
pub fn delete_all_downloads(
    state: State<'_, DownloadsState>,
    app: AppHandle,
) -> Result<DeleteAllDownloadsResult, String> {
    let store_path = downloads_store_path(&app).unwrap_or_else(|| PathBuf::from("downloads.json"));
    Ok(delete_all_downloads_inner(&state, &store_path))
}

#[tauri::command]
pub fn show_in_folder(
    app: AppHandle,
    state: State<'_, DownloadsState>,
    path: String,
) -> Result<(), String> {
    let entries = lock_inner(&state.inner).downloads.clone();
    if !path_is_in_known_downloads(Path::new(&path), &entries) {
        return Err("path is not inside a known downloads folder".to_string());
    }
    app.opener()
        .reveal_item_in_dir(Path::new(&path))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn file_exists(path: String) -> bool {
    Path::new(&path).exists()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanEntry {
    pub file_path: String,
    pub name: String,
    pub size: String,
    pub ext: String,
}

#[tauri::command]
pub fn scan_directory(path: String) -> Vec<ScanEntry> {
    let root = Path::new(&path);
    if path.is_empty() || !root.exists() {
        return Vec::new();
    }
    let mut results: Vec<ScanEntry> = Vec::new();
    fn scan_dir(dir: &Path, depth: usize, results: &mut Vec<ScanEntry>) {
        if depth > 3 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let full = entry.path();
            if ft.is_dir() {
                scan_dir(&full, depth + 1, results);
            } else if ft.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let ext = js_extname(&name).to_ascii_lowercase();
                if VIDEO_EXTS_SCAN.contains(&ext.as_str()) {
                    let size = entry
                        .metadata()
                        .map(|m| format_bytes_js(m.len()))
                        .unwrap_or_default();
                    let display_name = if name.ends_with(&ext) && !ext.is_empty() {
                        name[..name.len() - ext.len()].to_string()
                    } else {
                        name.clone()
                    };
                    results.push(ScanEntry {
                        file_path: full.to_string_lossy().into_owned(),
                        name: display_name,
                        size,
                        ext: ext.clone(),
                    });
                }
            }
        }
    }
    scan_dir(root, 0, &mut results);
    results
}

// ── get_video_duration (upstream player.js handler, ffprobe args) ────────────

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Option<(bool, String, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let mut out_pipe = child.stdout.take()?;
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_pipe.read_to_string(&mut s);
        s
    });
    let mut err_pipe = child.stderr.take()?;
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = out_reader.join().unwrap_or_default();
                let err = err_reader.join().unwrap_or_default();
                return Some((status.success(), out, err));
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_reader.join();
                    let _ = err_reader.join();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = out_reader.join();
                let _ = err_reader.join();
                return None;
            }
        }
    }
}

fn get_video_duration_blocking(path: &str) -> Result<f64, String> {
    let p = Path::new(path);
    if path.is_empty() || !p.is_file() {
        return Err(format!("file not found: {path}"));
    }
    let mut errors: Vec<String> = Vec::new();
    let probes: Vec<&str> = if cfg!(windows) {
        vec!["ffprobe", r"C:\ffmpeg\bin\ffprobe.exe"]
    } else if cfg!(target_os = "macos") {
        vec![
            "/opt/homebrew/bin/ffprobe",
            "/usr/local/bin/ffprobe",
            "ffprobe",
        ]
    } else {
        vec!["/usr/bin/ffprobe", "/usr/local/bin/ffprobe", "ffprobe"]
    };
    for probe in &probes {
        let mut cmd = Command::new(probe);
        cmd.args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
            path,
        ]);
        match run_with_timeout(cmd, Duration::from_secs(8)) {
            Some((true, out, _err)) => {
                if let Ok(secs) = out.trim().parse::<f64>() {
                    if secs > 0.0 {
                        return Ok(secs);
                    }
                }
                errors.push(format!("{probe}: unparsable duration output"));
            }
            Some((false, _out, _err)) => {
                errors.push(format!("{probe}: exited nonzero"));
            }
            None => errors.push(format!("{probe}: spawn failed or timed out")),
        }
    }
    // Upstream fallback (player.js): ffmpeg -i, Duration parsed from
    // combined stdout+stderr, exit status ignored (ffmpeg -i exits 1
    // without an output file), 8s timeout per candidate.
    let ffmpeg_probes: Vec<&str> = if cfg!(windows) {
        vec!["ffmpeg", r"C:\ffmpeg\bin\ffmpeg.exe"]
    } else if cfg!(target_os = "macos") {
        vec![
            "/opt/homebrew/bin/ffmpeg",
            "/usr/local/bin/ffmpeg",
            "ffmpeg",
        ]
    } else {
        vec!["/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg", "ffmpeg"]
    };
    for ff in &ffmpeg_probes {
        let mut cmd = Command::new(ff);
        cmd.args(["-i", path]);
        match run_with_timeout(cmd, Duration::from_secs(8)) {
            Some((_ok, out, err)) => {
                let combined = format!("{out}{err}");
                if let Some(secs) = parse_duration_line(&combined) {
                    if secs > 0.0 {
                        return Ok(secs);
                    }
                }
                errors.push(format!("{ff}: no Duration found in ffmpeg output"));
            }
            None => errors.push(format!("{ff}: spawn failed or timed out")),
        }
    }
    Err(format!("ffprobe/ffmpeg failed: {}", errors.join("; ")))
}

#[tauri::command]
pub async fn get_video_duration(path: String) -> Result<f64, String> {
    tauri::async_runtime::spawn_blocking(move || get_video_duration_blocking(&path))
        .await
        .map_err(|e| e.to_string())?
}

// ── kill all / clear (upstream killAllDownloads) ─────────────────────────────

pub(crate) fn kill_all_downloads(state: &DownloadsState, store_path: &Path) {
    // Phase 1 (locked): bump generation (invalidates any in-flight spawn
    // attach), take the proc map, and mark affected entries cancelled.
    let (procs, folders) = {
        let mut inner = lock_inner(&state.inner);
        inner.generation = inner.generation.wrapping_add(1);
        let folders: HashSet<String> = inner
            .downloads
            .iter()
            .map(|d| d.download_path.clone())
            .filter(|s| !s.is_empty())
            .collect();
        let procs = std::mem::take(&mut inner.procs);
        for id in procs.keys() {
            if let Some(entry) = inner.downloads.iter_mut().find(|d| d.id == *id) {
                entry.status = "error".to_string();
                entry.last_message = "Cancelled on exit".to_string();
            }
        }
        (procs, folders)
    };
    // Phase 2 (unlocked): kill + reap children without holding the state
    // lock. Entries are already terminal, so reader suppression prevents
    // any late line from overwriting the cancelled state.
    for (_id, mut child) in procs {
        let _ = child.kill();
        let _ = child.wait();
    }
    for folder in &folders {
        cleanup_temp_files(Path::new(folder));
    }
    let inner = lock_inner(&state.inner);
    save_store_locked(&inner, store_path);
}

pub(crate) fn kill_and_clear(state: &DownloadsState, store_path: &Path) {
    kill_all_downloads(state, store_path);
    // Drain any procs that registered after kill_all's pass (spawn/store
    // window): each pass bumps the generation first, which makes any
    // in-flight attach kill its child instead of inserting it, then takes
    // whatever is registered. Bounded loop until the map stays empty.
    for _ in 0..8 {
        let drained = {
            let mut inner = lock_inner(&state.inner);
            inner.generation = inner.generation.wrapping_add(1);
            inner.downloads.clear();
            inner.tokens.clear();
            std::mem::take(&mut inner.procs)
        };
        let had_procs = !drained.is_empty();
        for (_id, mut child) in drained {
            let _ = child.kill();
            let _ = child.wait();
        }
        if !had_procs {
            break;
        }
    }
    let inner = lock_inner(&state.inner);
    save_store_locked(&inner, store_path);
}

// ── Close-confirm (upstream index.js flow) ───────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct ConfirmClosePayload {
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseDecision {
    Proceed,
    InterceptEmit,
    InterceptSilent,
}

/// Pure close-confirm decision (upstream index.js close handler):
/// no active downloads -> proceed; active + no modal pending -> intercept
/// and emit; active + already pending -> intercept silently.
fn close_decision(active_count: usize, pending: bool) -> CloseDecision {
    if active_count == 0 {
        CloseDecision::Proceed
    } else if pending {
        CloseDecision::InterceptSilent
    } else {
        CloseDecision::InterceptEmit
    }
}

pub(crate) fn handle_window_event<R: tauri::Runtime>(window: &Window<R>, event: &WindowEvent) {
    if window.label() != "main" {
        return;
    }
    if let WindowEvent::CloseRequested { api, .. } = event {
        let app = window.app_handle();
        let count = {
            let st = app.state::<DownloadsState>();
            lock_inner(&st.inner)
                .downloads
                .iter()
                .filter(|d| d.status == "downloading")
                .count()
        };
        match close_decision(count, CLOSE_RESPONSE_PENDING.load(Ordering::SeqCst)) {
            CloseDecision::Proceed => {}
            CloseDecision::InterceptEmit => {
                CLOSE_RESPONSE_PENDING.store(true, Ordering::SeqCst);
                api.prevent_close();
                let _ = window.emit("confirm-close", ConfirmClosePayload { count });
            }
            CloseDecision::InterceptSilent => {
                api.prevent_close();
            }
        }
    }
}

#[tauri::command]
pub fn respond_close(app: AppHandle, state: State<'_, DownloadsState>, confirm: bool) {
    CLOSE_RESPONSE_PENDING.store(false, Ordering::SeqCst);
    if confirm {
        let store_path =
            downloads_store_path(&app).unwrap_or_else(|| PathBuf::from("downloads.json"));
        kill_all_downloads(&state, &store_path);
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.destroy();
        }
        app.exit(0);
    }
    // else: stay open; frontend hides the modal.
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard {
        path: PathBuf,
    }
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "streambert-dl-test-{}-{}-{}",
                std::process::id(),
                n,
                label
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("temp dir");
            Self { path }
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn entry(
        id: &str,
        tmdb: Option<Value>,
        media_type: Option<Value>,
        season: Option<Value>,
        episode: Option<Value>,
        status: &str,
        started: i64,
        completed: Option<i64>,
    ) -> DownloadEntry {
        DownloadEntry {
            id: id.into(),
            tmdb_id: tmdb,
            media_type,
            season,
            episode,
            status: status.into(),
            started_at: started,
            completed_at: completed,
            ..Default::default()
        }
    }

    fn state_with_entry(e: DownloadEntry) -> Mutex<DownloadsInner> {
        let mut inner = DownloadsInner::default();
        inner.downloads.push(e);
        Mutex::new(inner)
    }

    #[test]
    fn dedupe_keeps_newest_per_media_key() {
        let old = entry(
            "old",
            Some(json!(10)),
            Some(json!("tv")),
            Some(json!(1)),
            Some(json!(2)),
            "completed",
            100,
            Some(200),
        );
        let new = entry(
            "new",
            Some(json!(10)),
            Some(json!("tv")),
            Some(json!(1)),
            Some(json!(2)),
            "completed",
            50,
            Some(300),
        );
        let other_ep = entry(
            "ep3",
            Some(json!(10)),
            Some(json!("tv")),
            Some(json!(1)),
            Some(json!(3)),
            "completed",
            10,
            Some(20),
        );
        let out = dedupe_downloads(vec![old, new, other_ep]);
        let ids: Vec<&str> = out.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["new", "ep3"]);
    }

    #[test]
    fn dedupe_uses_completed_before_started_and_id_fallback() {
        // A completed recently but started long ago beats B started recently.
        let a = entry(
            "a",
            Some(json!(1)),
            Some(json!("movie")),
            None,
            None,
            "completed",
            1,
            Some(10000),
        );
        let b = entry(
            "b",
            Some(json!(1)),
            Some(json!("movie")),
            None,
            None,
            "completed",
            9999,
            None,
        );
        // No tmdbId/mediaType: keyed by id, both kept even with same season/episode.
        let c = entry(
            "c",
            None,
            None,
            Some(json!(1)),
            Some(json!(1)),
            "completed",
            5,
            Some(5),
        );
        let d = entry(
            "d",
            None,
            None,
            Some(json!(1)),
            Some(json!(1)),
            "completed",
            6,
            Some(6),
        );
        // tmdbId without mediaType also falls back to id (upstream && condition).
        let e1 = entry(
            "e1",
            Some(json!(7)),
            None,
            None,
            None,
            "completed",
            1,
            Some(2),
        );
        let e2 = entry(
            "e2",
            Some(json!(7)),
            None,
            None,
            None,
            "completed",
            1,
            Some(3),
        );
        let out = dedupe_downloads(vec![b, a, c, d, e2, e1]);
        let ids: Vec<&str> = out.iter().map(|d| d.id.as_str()).collect();
        assert!(ids.contains(&"a") && !ids.contains(&"b"), "ids={ids:?}");
        assert!(ids.contains(&"c") && ids.contains(&"d"));
        assert!(ids.contains(&"e1") && ids.contains(&"e2"));
    }

    #[test]
    fn save_store_filters_downloading_and_error_and_is_atomic() {
        let g = TempDirGuard::new("save-filter");
        let path = g.path.join("downloads.json");
        let mut inner = DownloadsInner::default();
        inner.downloads = vec![
            entry("done", None, None, None, None, "completed", 1, Some(2)),
            entry("dl", None, None, None, None, "downloading", 1, None),
            entry("err", None, None, None, None, "error", 1, Some(2)),
        ];
        save_store_locked(&inner, &path);
        let loaded = load_store(&path);
        let ids: Vec<&str> = loaded.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["done"]);
        assert!(
            !g.path.join("downloads.json.tmp").exists(),
            "temp file must be renamed away"
        );
    }

    #[test]
    fn load_store_missing_corrupt_nonarray_are_empty() {
        let g = TempDirGuard::new("load-edge");
        assert!(load_store(&g.path.join("nope.json")).is_empty());
        fs::write(g.path.join("bad.json"), "not json {").unwrap();
        assert!(load_store(&g.path.join("bad.json")).is_empty());
        fs::write(g.path.join("obj.json"), "{\"a\":1}").unwrap();
        assert!(load_store(&g.path.join("obj.json")).is_empty());
    }

    #[test]
    fn check_downloader_empty_missing_no_internal() {
        let st = DownloadsState::new();
        let r = check_downloader_inner(&st, "");
        assert!(!r.exists && r.reason.as_deref() == Some("no_folder"));

        let g = TempDirGuard::new("check-missing");
        let r = check_downloader_inner(&st, &g.path.join("does-not-exist").to_string_lossy());
        assert!(
            !r.exists && r.reason.as_deref() == Some("folder_unreadable"),
            "{r:?}"
        );

        let plain = TempDirGuard::new("check-no-internal");
        fs::write(plain.path.join("stub"), b"x").unwrap();
        let r = check_downloader_inner(&st, &plain.path.to_string_lossy());
        assert!(
            !r.exists && r.reason.as_deref() == Some("no_internal"),
            "{r:?}"
        );
    }

    #[cfg(unix)]
    fn make_executable(p: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn check_downloader_no_executable_skips_dotfiles_and_dirs() {
        let g = TempDirGuard::new("check-noexec");
        fs::create_dir_all(g.path.join("_internal")).unwrap();
        let plain = g.path.join("readme.txt");
        fs::write(&plain, b"hi").unwrap();
        #[cfg(unix)]
        {
            let hidden = g.path.join(".hidden-tool");
            fs::write(&hidden, b"x").unwrap();
            make_executable(&hidden);
            let dir = g.path.join("somedir");
            fs::create_dir_all(&dir).unwrap();
            make_executable(&dir);
        }
        let st = DownloadsState::new();
        let r = check_downloader_inner(&st, &g.path.to_string_lossy());
        assert!(
            !r.exists && r.reason.as_deref() == Some("no_executable"),
            "{r:?}"
        );
    }

    #[test]
    fn check_downloader_valid_token_hides_path() {
        let g = TempDirGuard::new("check-valid");
        fs::create_dir_all(g.path.join("_internal")).unwrap();
        #[cfg(windows)]
        let bin_name = "stub-dl.exe";
        #[cfg(not(windows))]
        let bin_name = "stub-dl";
        let bin = g.path.join(bin_name);
        fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        make_executable(&bin);

        let st = DownloadsState::new();
        let r = check_downloader_inner(&st, &g.path.to_string_lossy());
        assert!(r.exists, "{r:?}");
        assert!(r.reason.is_none());
        let token = r.token.clone().expect("token");
        assert!(!token.is_empty());
        let serialized = serde_json::to_string(&r).unwrap();
        assert!(
            !serialized.contains(&g.path.to_string_lossy().into_owned()),
            "path leaked: {serialized}"
        );
        let stored = lock_inner(&st.inner)
            .tokens
            .get(&token)
            .cloned()
            .expect("stored token");
        assert_eq!(stored, fs::canonicalize(&bin).unwrap());
    }

    #[test]
    fn unknown_token_rejected_and_no_entry_created() {
        let st = DownloadsState::new();
        let err = resolve_binary(&st, "bogus-token").unwrap_err();
        assert_eq!(err, "Invalid or unknown downloader token");

        let g = TempDirGuard::new("unknown-token");
        let store = g.path.join("downloads.json");
        let (sink, _events) = sink_collector();
        let result = run_download_inner(
            &st,
            sink,
            &store,
            RunDownloadArgs {
                token: "bogus-token".into(),
                m3u8_url: "http://x/y.m3u8".into(),
                name: Some("Name".into()),
                download_path: g.path.to_string_lossy().into_owned(),
                ..Default::default()
            },
        );
        assert!(!result.ok);
        assert_eq!(
            result.error.as_deref(),
            Some("Invalid or unknown downloader token")
        );
        assert!(result.id.is_none());
        assert!(lock_inner(&st.inner).downloads.is_empty());
    }

    #[test]
    fn parser_fragment_and_total_lines() {
        let m = state_with_entry(entry("id1", None, None, None, None, "downloading", 1, None));
        let p = handle_line(&m, "id1", "  [download] hlsnative (frag 12/50)  ").unwrap();
        assert_eq!(p["completedFragments"], json!(12));
        assert_eq!(p["totalFragments"], json!(50));
        assert_eq!(p["progress"], json!(24));
        assert_eq!(p["lastMessage"], json!("Fragment 12 / 50"));
        assert_eq!(p["status"], json!("downloading"));

        let p2 = handle_line(&m, "id1", "[hlsnative] Total fragments: 50").unwrap();
        assert_eq!(p2["completedFragments"], json!(0));
        assert_eq!(p2["totalFragments"], json!(50));
        assert_eq!(p2["lastMessage"], json!("HLS: 50 fragments"));
    }

    #[test]
    fn parser_percent_line() {
        let m = state_with_entry(entry("id1", None, None, None, None, "downloading", 1, None));
        let p = handle_line(&m, "id1", "[download]  42.5% of ~ 10.00MiB at  1.23MiB/s").unwrap();
        assert_eq!(p["progress"], json!(43));
        assert_eq!(p["size"], json!("10.00MiB"));
        assert_eq!(p["speed"], json!("1.23MiB/s"));
        assert_eq!(p["lastMessage"], json!("43% of 10.00MiB"));
    }

    #[test]
    fn parser_duration_then_ffmpeg_progress() {
        let m = state_with_entry(entry("id1", None, None, None, None, "downloading", 1, None));
        let p = handle_line(
            &m,
            "id1",
            "  Duration: 00:02:00.00, start: 0.000000, bitrate: 1000 kb/s",
        );
        assert!(p.is_none(), "duration line emits nothing upstream");
        {
            let inner = lock_inner(&m);
            let text = serde_json::to_string(&inner.downloads[0]).unwrap();
            assert!(
                !text.contains("ffmpeg"),
                "_ffmpegTotalSecs must not serialize: {text}"
            );
        }
        let p = handle_line(&m, "id1", "frame=  100 fps=25.0 size=    1024kB time=00:01:00.00 bitrate= 139.8kbits/s speed=2.0x").unwrap();
        assert_eq!(p["progress"], json!(50));
        assert_eq!(p["size"], json!("1.0 MiB"));
        assert_eq!(p["speed"], json!("2.0x"));
        assert_eq!(p["lastMessage"], json!("Processing… 1.0 MiB at 2.0x"));
    }

    #[test]
    fn parser_retry_destination_merger_and_suppression() {
        let m = state_with_entry(entry("id1", None, None, None, None, "downloading", 1, None));
        let p = handle_line(&m, "id1", "Retrying (2/5) ...").unwrap();
        assert_eq!(p["speed"], json!("0 MB/s"));
        assert_eq!(p["lastMessage"], json!("Retrying… (2/5)"));

        let p = handle_line(&m, "id1", "[download] Destination: /dl/movie.mp4").unwrap();
        assert_eq!(p["filePath"], json!("/dl/movie.mp4"));
        assert_eq!(p["lastMessage"], json!("Downloading…"));

        let p = handle_line(
            &m,
            "id1",
            "[Merger] Merging formats into \"/dl/movie-final.mp4\"",
        )
        .unwrap();
        assert_eq!(p["filePath"], json!("/dl/movie-final.mp4"));
        assert_eq!(p["progress"], json!(99));
        assert_eq!(p["lastMessage"], json!("Merging…"));

        // After a Fragment message, plain lines are suppressed.
        let _ = handle_line(&m, "id1", "(frag 1/10)");
        let suppressed = handle_line(&m, "id1", "some plain yt-dlp chatter");
        assert!(suppressed.is_none());
        // Sleeping lines suppressed even without Fragment context.
        let m2 = state_with_entry(entry("id2", None, None, None, None, "downloading", 1, None));
        assert!(handle_line(&m2, "id2", "Sleeping 3.5 seconds").is_none());
        assert!(handle_line(&m2, "id2", "[debug] noisy").is_none());
    }

    #[test]
    fn temp_file_patterns() {
        for yes in [
            "a.mp4.part",
            "a.part.12",
            "a.part.tmp",
            "a.tmp",
            "a.ytdl",
            "a.part-Frag3",
        ] {
            assert!(is_temp_file(yes), "{yes} should match");
        }
        for no in ["a.mp4", "a.part.mp4", "a.part.", "movie.mkv", "a.tmp.txt"] {
            assert!(!is_temp_file(no), "{no} should not match");
        }
        let g = TempDirGuard::new("temp-cleanup");
        fs::write(g.path.join("keep.mp4"), b"x").unwrap();
        fs::write(g.path.join("x.mp4.part"), b"x").unwrap();
        fs::write(g.path.join("y.part.2"), b"x").unwrap();
        cleanup_temp_files(&g.path);
        assert!(g.path.join("keep.mp4").exists());
        assert!(!g.path.join("x.mp4.part").exists());
        assert!(!g.path.join("y.part.2").exists());
    }

    #[test]
    fn iso8601_known_values() {
        assert_eq!(format_iso8601_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_iso8601_utc(1_700_000_000_000),
            "2023-11-14T22:13:20.000Z"
        );
        assert_eq!(
            format_iso8601_utc(1_700_000_000_123),
            "2023-11-14T22:13:20.123Z"
        );
    }

    #[test]
    fn known_folder_validation() {
        let mut e = entry("id1", None, None, None, None, "completed", 1, Some(2));
        e.download_path = "/media/downloads".into();
        e.subtitle_paths = vec![SubtitlePathEntry {
            lang: "en".into(),
            path: "/media/downloads/movie.en.srt".into(),
            file_id: None,
            source: None,
            release: None,
        }];
        let entries = vec![e];
        assert!(path_is_in_known_downloads(
            Path::new("/media/downloads/movie.mp4"),
            &entries
        ));
        assert!(path_is_in_known_downloads(
            Path::new("/media/downloads/movie.en.srt"),
            &entries
        ));
        assert!(path_is_in_known_downloads(
            Path::new("/media/downloads"),
            &entries
        ));
        assert!(!path_is_in_known_downloads(
            Path::new("/media/downloads2/movie.mp4"),
            &entries
        ));
        assert!(!path_is_in_known_downloads(
            Path::new("/etc/passwd"),
            &entries
        ));
        assert!(!path_is_in_known_downloads(
            Path::new("/media/downloads"),
            &[]
        ));
    }

    #[test]
    fn register_subtitle_paths_dedupes_same_file_id() {
        let g = TempDirGuard::new("register-dedupe");
        let video = g.path.join("Movie.mp4");
        fs::write(&video, b"video").unwrap();
        let mut e = entry("id1", None, None, None, None, "completed", 1, Some(2));
        e.file_path = Some(video.to_string_lossy().into_owned());
        let state = DownloadsState::new();
        lock_inner(&state.inner).downloads.push(e);
        let store = g.path.join("downloads.json");
        let mk = || {
            vec![SubtitlePathEntry {
                lang: "en".into(),
                path: g.path.join("Movie.en.srt").to_string_lossy().into_owned(),
                file_id: Some(json!("subdl_1_x")),
                source: Some("subdl".into()),
                release: None,
            }]
        };
        register_subtitle_paths(&state, &store, &video.to_string_lossy(), mk());
        register_subtitle_paths(&state, &store, &video.to_string_lossy(), mk());
        {
            let inner = lock_inner(&state.inner);
            assert_eq!(inner.downloads[0].subtitle_paths.len(), 1);
        }
        let loaded = load_store(&store);
        assert_eq!(loaded[0].subtitle_paths.len(), 1);
        assert_eq!(loaded[0].subtitle_paths[0].source.as_deref(), Some("subdl"));
    }

    #[test]
    fn scan_directory_recursive_with_depth_limit() {
        let g = TempDirGuard::new("scan");
        fs::write(g.path.join("root.mp4"), b"12345").unwrap();
        fs::write(g.path.join("notes.txt"), b"x").unwrap();
        let deep3 = g.path.join("a/b/c");
        fs::create_dir_all(&deep3).unwrap();
        fs::write(deep3.join("deep.MKV"), b"1234567").unwrap();
        let deep4 = g.path.join("a/b/c/d");
        fs::create_dir_all(&deep4).unwrap();
        fs::write(deep4.join("too-deep.mp4"), b"x").unwrap();

        let out = scan_directory(g.path.to_string_lossy().into_owned());
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"root"), "{names:?}");
        assert!(
            names.contains(&"deep.MKV"),
            "JS basename/ext case quirk; got {names:?}"
        );
        assert!(!names.iter().any(|n| n.contains("too-deep")), "{names:?}");
        let root_entry = out.iter().find(|s| s.name == "root").unwrap();
        assert_eq!(root_entry.ext, ".mp4");
        assert_eq!(root_entry.size, "5 B");
        assert!(scan_directory(String::new()).is_empty());
        assert!(scan_directory("/nonexistent/path/xyz".into()).is_empty());
    }

    #[test]
    fn subtitle_download_reqwest_redirect_headers_and_file() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = captured.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = stop.clone();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut handled = 0;
            while !stop_srv.load(Ordering::SeqCst) && handled < 10 && Instant::now() < deadline {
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
                        let req = String::from_utf8_lossy(&req_bytes).into_owned();
                        // Drain any extra pipelined bytes before responding
                        // so closing the socket cannot RST away the reply
                        // (which would make hyper retry the idempotent GET).
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => continue,
                            }
                        }
                        captured_srv.lock().unwrap().push(req.clone());
                        if req.contains("/redir") {
                            let mut resp: Vec<u8> = Vec::new();
                            resp.extend_from_slice(b"HTTP/1.1 302 Found");
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(b"Location: /final.srt");
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(b"Content-Length: 0");
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(b"Connection: close");
                            resp.extend_from_slice(&[13, 10, 13, 10]);
                            let _ = stream.write_all(&resp);
                        } else if req.contains("/created") {
                            let mut resp: Vec<u8> = Vec::new();
                            resp.extend_from_slice(b"HTTP/1.1 201 Created");
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(b"Content-Length: 5");
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(b"Connection: close");
                            resp.extend_from_slice(&[13, 10, 13, 10]);
                            resp.extend_from_slice(b"made!");
                            let _ = stream.write_all(&resp);
                        } else {
                            let body = b"subtitle-body";
                            let mut resp: Vec<u8> = Vec::new();
                            resp.extend_from_slice(b"HTTP/1.1 200 OK");
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(
                                format!("Content-Length: {}", body.len()).as_bytes(),
                            );
                            resp.extend_from_slice(&[13, 10]);
                            resp.extend_from_slice(b"Connection: close");
                            resp.extend_from_slice(&[13, 10, 13, 10]);
                            resp.extend_from_slice(body);
                            let _ = stream.write_all(&resp);
                        }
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
        let g = TempDirGuard::new("reqwest-sub");
        let dest = g.path.join("out.srt");
        let url = format!("http://127.0.0.1:{port}/redir");
        assert!(
            download_subtitle_file(&url, &dest.to_string_lossy()),
            "reqwest subtitle download (redirect)"
        );
        // Exactly-200 rule: 201 must be rejected and leave no file behind.
        let created_dest = g.path.join("created.srt");
        assert!(!download_subtitle_file(
            &format!("http://127.0.0.1:{port}/created.srt"),
            &created_dest.to_string_lossy()
        ));
        assert!(
            !created_dest.exists(),
            "non-200 must not leave a file behind"
        );
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "subtitle-body");
        let reqs = captured.lock().unwrap();
        assert!(
            reqs.len() >= 2,
            "redirect should cause at least 2 requests: {reqs:?}"
        );
        assert!(
            reqs[1].contains("/final.srt"),
            "second request is redirect target: {}",
            reqs[1]
        );
        assert!(reqs[0].contains("Firefox/121.0"), "UA header: {}", reqs[0]);
        // hyper sends header names lowercased ("referer:").
        assert!(
            reqs[0].contains(&format!("referer: http://127.0.0.1:{port}")),
            "Referer header: {}",
            reqs[0]
        );
        drop(reqs);
        // file: copy, unsupported scheme, refused connection
        let src = g.path.join("src.srt");
        fs::write(&src, "subs").unwrap();
        let dest2 = g.path.join("copy.srt");
        assert!(download_subtitle_file(
            &format!("file://{}", src.display()),
            &dest2.to_string_lossy()
        ));
        assert_eq!(fs::read_to_string(&dest2).unwrap(), "subs");
        assert!(!download_subtitle_file(
            "ftp://127.0.0.1/x.srt",
            &g.path.join("no.srt").to_string_lossy()
        ));
        assert!(!download_subtitle_file(
            "http://127.0.0.1:1/nope.srt",
            &g.path.join("no2.srt").to_string_lossy()
        ));
    }

    #[test]
    fn get_video_duration_missing_file_and_text_file() {
        let err = get_video_duration_blocking("/nonexistent/movie.mp4").unwrap_err();
        assert!(err.contains("not found"), "{err}");
        let g = TempDirGuard::new("duration-text");
        let f = g.path.join("not-media.mp4");
        fs::write(&f, b"this is not media").unwrap();
        let err = get_video_duration_blocking(&f.to_string_lossy()).unwrap_err();
        assert!(err.contains("ffprobe"), "{err}");
    }

    #[test]
    fn get_video_duration_real_wav_when_ffprobe_present() {
        if !ffprobe_available() {
            panic!(
                "ffprobe is required for the WAV duration test (install ffmpeg/ffprobe); refusing a vacuous pass"
            );
        }
        let g = TempDirGuard::new("duration-wav");
        let f = g.path.join("tone.wav");
        // Minimal PCM WAV: 8000 Hz mono 16-bit, 0.5s of silence (8000 bytes).
        let data_len: u32 = 8000;
        let mut wav: Vec<u8> = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend(std::iter::repeat(0u8).take(data_len as usize));
        fs::write(&f, wav).unwrap();
        let secs = get_video_duration_blocking(&f.to_string_lossy()).expect("ffprobe duration");
        assert!((secs - 0.5).abs() < 0.06, "secs={secs}");
    }

    struct CollectSink(Arc<Mutex<Vec<Value>>>);

    impl ProgressSink for CollectSink {
        fn emit_progress(&self, payload: Value) {
            self.0.lock().unwrap().push(payload);
        }
    }

    fn sink_collector() -> (Arc<dyn ProgressSink>, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (Arc::new(CollectSink(events.clone())), events)
    }

    fn ffprobe_available() -> bool {
        let candidates = [
            "/usr/bin/ffprobe",
            "/usr/local/bin/ffprobe",
            "/opt/homebrew/bin/ffprobe",
        ];
        if candidates.iter().any(|c| Path::new(c).exists()) {
            return true;
        }
        if let Ok(path_var) = std::env::var("PATH") {
            let sep = if cfg!(windows) { ';' } else { ':' };
            for dir in path_var.split(sep) {
                if Path::new(dir).join("ffprobe").exists() {
                    return true;
                }
            }
        }
        false
    }

    fn wait_for_entry(
        state: &DownloadsState,
        id: &str,
        timeout: Duration,
        pred: impl Fn(&DownloadEntry) -> bool,
    ) -> DownloadEntry {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let inner = lock_inner(&state.inner);
                if let Some(e) = inner.downloads.iter().find(|d| d.id == id) {
                    if pred(e) {
                        return e.clone();
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "entry {id} did not reach expected state"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[cfg(unix)]
    fn long_stub_setup(g: &TempDirGuard) -> (DownloadsState, String, PathBuf, PathBuf) {
        // (state, token, store_path, dl_dir); stub prints frag 1/3 then sleeps.
        let dl_dir = g.path.join("downloads");
        let bin_dir = g.path.join("downloader-long");
        fs::create_dir_all(&dl_dir).unwrap();
        fs::create_dir_all(bin_dir.join("_internal")).unwrap();
        let bin = bin_dir.join("stub-long");
        fs::write(
            &bin,
            "#!/bin/sh\necho \"[hlsnative] Total fragments: 3\"\necho \"hlsnative (frag 1/3)\"\nsleep 30\n",
        )
        .unwrap();
        make_executable(&bin);
        let state = DownloadsState::new();
        let check = check_downloader_inner(&state, &bin_dir.to_string_lossy());
        assert!(check.exists, "{check:?}");
        let store = g.path.join("downloads.json");
        (state, check.token.unwrap(), store, dl_dir)
    }

    #[cfg(unix)]
    fn start_long_download(
        state: &DownloadsState,
        token: &str,
        store: &Path,
        dl_dir: &Path,
    ) -> (String, Arc<Mutex<Vec<Value>>>) {
        let (sink, events) = sink_collector();
        let result = run_download_inner(
            state,
            sink,
            store,
            RunDownloadArgs {
                token: token.into(),
                m3u8_url: "http://example.invalid/long.m3u8".into(),
                name: Some("Long".into()),
                download_path: dl_dir.to_string_lossy().into_owned(),
                ..Default::default()
            },
        );
        assert!(result.ok, "{result:?}");
        (result.id.unwrap(), events)
    }

    #[cfg(unix)]
    #[test]
    fn stub_binary_end_to_end_via_production_run_download() {
        let g = TempDirGuard::new("stub-e2e-prod");
        let dl_dir = g.path.join("downloads");
        let bin_dir = g.path.join("downloader");
        fs::create_dir_all(&dl_dir).unwrap();
        fs::create_dir_all(bin_dir.join("_internal")).unwrap();
        let sub_src = g.path.join("source.srt");
        fs::write(&sub_src, "1\n00:00:00,000 --> 00:00:01,000\nhello\n").unwrap();
        let script = format!(
            r#"#!/bin/sh
dir=""
prev=""
for a in "$@"; do
  if [ "$prev" = "-d" ]; then dir="$a"; fi
  prev="$a"
done
printf '%s\n' "$@" > "$dir/argv.txt"
printf 'fake-video-bytes' > "$dir/raw-download.mp4"
echo "[hlsnative] Total fragments: 3"
echo "hlsnative (frag 1/3)"
echo "[download] Destination: $dir/raw-download.mp4"
echo "hlsnative (frag 3/3)"
exit 0
"#
        );
        let bin = bin_dir.join("stub-dl");
        fs::write(&bin, script).unwrap();
        make_executable(&bin);

        // Drive the exact production path: real check_downloader token,
        // production run_download_inner, collector sink instead of AppHandle.
        let state = DownloadsState::new();
        let check = check_downloader_inner(&state, &bin_dir.to_string_lossy());
        assert!(check.exists, "{check:?}");
        let token = check.token.clone().unwrap();
        let (sink, events) = sink_collector();
        let store = g.path.join("downloads.json");
        let url = "http://example.invalid/master.m3u8";
        let media_name = "My Movie: Title?";
        let result = run_download_inner(
            &state,
            sink,
            &store,
            RunDownloadArgs {
                token,
                m3u8_url: url.into(),
                name: Some(media_name.into()),
                download_path: dl_dir.to_string_lossy().into_owned(),
                media_id: Some(json!(42)),
                media_type: Some(json!("movie")),
                subtitles: vec![SubtitleEntry {
                    url: format!("file://{}", sub_src.display()),
                    lang: Some("en".into()),
                    name: None,
                    file_id: None,
                    extra: Map::new(),
                }],
                ..Default::default()
            },
        );
        assert!(result.ok, "{result:?}");
        let id = result.id.clone().unwrap();
        let finished = wait_for_entry(&state, &id, Duration::from_secs(15), |e| {
            e.status == "completed" && e.subtitle_paths.len() == 1
        });
        assert_eq!(finished.progress, 100.0);
        assert!(finished.completed_at.is_some());
        assert!(finished.log_path.is_none(), "logPath cleared on success");
        assert!(
            !std::env::temp_dir()
                .join(format!("streambert_dl_{id}.log"))
                .exists(),
            "log file deleted on success"
        );
        let expected_video = dl_dir.join("My Movie Title.mp4");
        assert_eq!(
            finished.file_path.as_deref(),
            Some(expected_video.to_string_lossy().as_ref())
        );
        assert!(expected_video.exists(), "renamed video exists");
        assert_eq!(
            fs::read_to_string(&expected_video).unwrap(),
            "fake-video-bytes"
        );
        assert!(
            !dl_dir.join("raw-download.mp4").exists(),
            "raw file renamed away"
        );
        let expected_sub = dl_dir.join("My Movie Title.en.srt");
        assert!(expected_sub.exists(), "subtitle copied beside video");
        assert!(fs::read_to_string(&expected_sub).unwrap().contains("hello"));
        assert_eq!(
            finished.subtitle_paths[0].path,
            expected_sub.to_string_lossy().into_owned()
        );

        let argv_text = fs::read_to_string(dl_dir.join("argv.txt")).unwrap();
        let argv_lines: Vec<&str> = argv_text.lines().collect();
        assert_eq!(
            argv_lines,
            vec![
                "--cli",
                url,
                "-f",
                "mp4 (with Audio)",
                "-r",
                "best",
                "-b",
                "320",
                "-n",
                media_name,
                "-d",
                dl_dir.to_string_lossy().as_ref()
            ]
        );

        // The subtitlePaths progress payload is emitted by the completion
        // path after the entry-state wait can already observe the stored
        // subtitles; poll the sink collector for it instead of asserting
        // immediately (the earlier form flaked under parallel test load).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let has_subs = events
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.get("subtitlePaths").is_some());
            if has_subs || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let payloads = events.lock().unwrap();
        assert!(
            payloads
                .iter()
                .any(|p| p.get("status").and_then(|v| v.as_str()) == Some("completed")),
            "final payload recorded: {payloads:?}"
        );
        assert!(payloads.iter().any(|p| p.get("subtitlePaths").is_some()));
        let payloads_text = serde_json::to_string(&*payloads).unwrap();
        assert!(
            !payloads_text.contains(&bin.to_string_lossy().into_owned()),
            "binary path leaked in events: {payloads_text}"
        );
        drop(payloads);

        let saved = load_store(&store);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, id);
    }

    #[cfg(unix)]
    #[test]
    fn kill_all_marks_cancelled_reaps_and_cleans_temp() {
        let g = TempDirGuard::new("kill-lifecycle");
        let (state, token, store, dl_dir) = long_stub_setup(&g);
        fs::write(dl_dir.join("stale.mp4.part"), b"x").unwrap();
        fs::write(dl_dir.join("keep.mp4"), b"x").unwrap();
        let (id, events) = start_long_download(&state, &token, &store, &dl_dir);
        wait_for_entry(&state, &id, Duration::from_secs(10), |e| e.progress == 33.0);

        kill_all_downloads(&state, &store);

        let inner = lock_inner(&state.inner);
        let e = inner
            .downloads
            .iter()
            .find(|d| d.id == id)
            .expect("entry kept in memory");
        assert_eq!(e.status, "error");
        assert_eq!(e.last_message, "Cancelled on exit");
        assert!(inner.procs.is_empty(), "proc removed (killed and reaped)");
        drop(inner);
        assert!(!dl_dir.join("stale.mp4.part").exists(), "temp file cleaned");
        assert!(dl_dir.join("keep.mp4").exists());
        // No further progress/completion events after kill (terminal guard
        // + waiter Gone path): count must be stable.
        let count_after_kill = events.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(events.lock().unwrap().len(), count_after_kill);
        // Error entries are filtered out of the saved store.
        assert!(!load_store(&store).iter().any(|d| d.id == id));
    }

    #[cfg(unix)]
    #[test]
    fn delete_download_kills_running_and_deletes_allowed_file() {
        let g = TempDirGuard::new("delete-running");
        let (state, token, store, dl_dir) = long_stub_setup(&g);
        let (id, _events) = start_long_download(&state, &token, &store, &dl_dir);
        wait_for_entry(&state, &id, Duration::from_secs(10), |e| e.progress == 33.0);
        let victim = dl_dir.join("delete-me.mp4");
        fs::write(&victim, b"x").unwrap();
        let res = delete_download_inner(&state, &store, &id, Some(&victim.to_string_lossy()))
            .expect("allowed delete");
        assert!(res.ok);
        assert!(!victim.exists(), "allowed file deleted");
        let inner = lock_inner(&state.inner);
        assert!(inner.downloads.iter().all(|d| d.id != id), "entry removed");
        assert!(inner.procs.is_empty(), "proc killed and reaped");
    }

    fn delete_fixture(
        label: &str,
    ) -> (
        TempDirGuard,
        DownloadsState,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
    ) {
        let g = TempDirGuard::new(label);
        let dl = g.path.join("dl");
        let outside = g.path.join("outside");
        fs::create_dir_all(&dl).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let video = dl.join("movie.mp4");
        fs::write(&video, b"video").unwrap();
        let sub = dl.join("movie.en.srt");
        fs::write(&sub, b"sub").unwrap();
        let part = dl.join("movie.mp4.part");
        fs::write(&part, b"part").unwrap();
        let victim = outside.join("victim.txt");
        fs::write(&victim, b"victim").unwrap();
        let state = DownloadsState::new();
        let mut e = entry("d1", None, None, None, None, "completed", 1, Some(2));
        e.download_path = dl.to_string_lossy().into_owned();
        e.file_path = Some(video.to_string_lossy().into_owned());
        e.subtitle_paths = vec![SubtitlePathEntry {
            lang: "en".into(),
            path: sub.to_string_lossy().into_owned(),
            file_id: None,
            source: None,
            release: None,
        }];
        lock_inner(&state.inner).downloads.push(e);
        let store = g.path.join("downloads.json");
        (g, state, store, video, sub, part, victim)
    }

    #[test]
    fn delete_download_path_validation_and_file_rules() {
        // Outside path: Err, nothing deleted, entry remains.
        let (_g, state, store, video, _sub, _part, victim) = delete_fixture("delete-outside");
        let err = delete_download_inner(&state, &store, "d1", Some(&victim.to_string_lossy()))
            .unwrap_err();
        assert!(err.contains("outside"), "{err}");
        assert!(victim.exists(), "outside file must NOT be deleted");
        assert!(video.exists());
        assert!(
            lock_inner(&state.inner)
                .downloads
                .iter()
                .any(|d| d.id == "d1")
        );

        // Unknown entry with a path: also Err, nothing deleted.
        let (_g, state, store, video, _sub, _part, _victim) = delete_fixture("delete-unknown");
        assert!(
            delete_download_inner(&state, &store, "nope", Some(&video.to_string_lossy())).is_err()
        );
        assert!(video.exists());

        // Exact entry filePath: Ok, main file + subtitles + temps deleted, entry gone.
        let (_g, state, store, video, sub, part, _victim) = delete_fixture("delete-exact");
        let res = delete_download_inner(&state, &store, "d1", Some(&video.to_string_lossy()))
            .expect("exact path allowed");
        assert!(res.ok);
        assert!(!video.exists());
        assert!(!sub.exists(), "subtitle paths deleted");
        assert!(!part.exists(), "temp files cleaned");
        assert!(lock_inner(&state.inner).downloads.is_empty());

        // Allowed but missing file: Ok (idempotent), entry removed.
        let (_g, state, store, video, _sub, _part, _victim) = delete_fixture("delete-missing");
        let missing = video.with_file_name("missing.mp4");
        let res = delete_download_inner(&state, &store, "d1", Some(&missing.to_string_lossy()))
            .expect("missing allowed file is Ok");
        assert!(res.ok);
        assert!(lock_inner(&state.inner).downloads.is_empty());
        assert!(
            video.exists(),
            "unrelated file untouched when caller path missing"
        );
    }

    #[test]
    fn spawn_failure_returns_ok_with_generic_error_and_no_path_leak() {
        let g = TempDirGuard::new("spawn-failure");
        let bin_dir = g.path.join("downloader");
        fs::create_dir_all(bin_dir.join("_internal")).unwrap();
        #[cfg(windows)]
        let bin_name = "stub-dl.exe";
        #[cfg(not(windows))]
        let bin_name = "stub-dl";
        let bin = bin_dir.join(bin_name);
        fs::write(&bin, b"stub").unwrap();
        #[cfg(unix)]
        make_executable(&bin);
        let state = DownloadsState::new();
        let check = check_downloader_inner(&state, &bin_dir.to_string_lossy());
        assert!(check.exists, "{check:?}");
        let token = check.token.unwrap();
        // Binary disappears between validation and spawn.
        fs::remove_file(&bin).unwrap();

        let (sink, events) = sink_collector();
        let store = g.path.join("downloads.json");
        let result = run_download_inner(
            &state,
            sink,
            &store,
            RunDownloadArgs {
                token,
                m3u8_url: "http://example.invalid/x.m3u8".into(),
                name: Some("X".into()),
                download_path: g.path.to_string_lossy().into_owned(),
                ..Default::default()
            },
        );
        assert!(
            result.ok,
            "upstream parity: spawn failure still ok:true {result:?}"
        );
        let id = result.id.clone().expect("id");
        let e = lock_inner(&state.inner)
            .downloads
            .iter()
            .find(|d| d.id == id)
            .cloned()
            .expect("error entry");
        assert_eq!(e.status, "error");
        assert_eq!(e.last_message, "Failed to start downloader");
        assert!(e.completed_at.is_some());
        let entry_text = serde_json::to_string(&e).unwrap();
        assert!(
            !entry_text.contains(&bin.to_string_lossy().into_owned()),
            "path leaked in entry"
        );
        assert!(
            !entry_text.contains(&bin_dir.to_string_lossy().into_owned()),
            "dir leaked in entry"
        );
        let events_text = serde_json::to_string(&*events.lock().unwrap()).unwrap();
        assert!(
            !events_text.contains(&bin.to_string_lossy().into_owned()),
            "path leaked in events: {events_text}"
        );
        assert!(events_text.contains("Failed to start downloader"));
    }

    #[cfg(unix)]
    #[test]
    fn delete_all_downloads_inner_removes_files_clears_store_counts_errors() {
        let g = TempDirGuard::new("delete-all");
        let dl = g.path.join("dl");
        fs::create_dir_all(&dl).unwrap();
        let video = dl.join("movie.mp4");
        fs::write(&video, b"data").unwrap();
        let sub = dl.join("movie.en.srt");
        fs::write(&sub, b"subs").unwrap();
        fs::write(dl.join("x.mp4.part"), b"tmp").unwrap();
        let state = DownloadsState::new();
        let store = g.path.join("downloads.json");
        {
            let mut inner = lock_inner(&state.inner);
            let mut e1 = entry("dl1", None, None, None, None, "completed", 1, None);
            e1.download_path = dl.to_string_lossy().into_owned();
            e1.file_path = Some(video.to_string_lossy().into_owned());
            e1.subtitle_paths = vec![SubtitlePathEntry {
                lang: "en".into(),
                path: sub.to_string_lossy().into_owned(),
                file_id: None,
                source: None,
                release: None,
            }];
            inner.downloads.push(e1);
            // Entry whose "file" is a directory: remove_file fails -> errors++.
            let mut e2 = entry("dl2", None, None, None, None, "completed", 2, None);
            e2.download_path = dl.to_string_lossy().into_owned();
            e2.file_path = Some(dl.to_string_lossy().into_owned());
            inner.downloads.push(e2);
            // Entry with missing file: no count either way.
            let mut e3 = entry("dl3", None, None, None, None, "completed", 3, None);
            e3.download_path = dl.to_string_lossy().into_owned();
            e3.file_path = Some(dl.join("gone.mp4").to_string_lossy().into_owned());
            inner.downloads.push(e3);
        }
        {
            let mut inner = lock_inner(&state.inner);
            inner.tokens.insert("tok-snap".into(), video.clone());
            inner
                .tokens
                .insert("tok-keep".into(), g.path.join("elsewhere").join("x.bin"));
            #[cfg(unix)]
            if let Ok(child) = std::process::Command::new("sleep").arg("30").spawn() {
                inner.procs.insert("dl1".into(), child);
            }
        }
        let res = delete_all_downloads_inner(&state, &store);
        assert!(res.ok);
        assert_eq!(res.deleted, 1);
        assert_eq!(res.errors, 1);
        assert!(!video.exists());
        assert!(!sub.exists());
        assert!(!dl.join("x.mp4.part").exists());
        assert!(lock_inner(&state.inner).downloads.is_empty());
        assert!(load_store(&store).is_empty());
        assert!(!lock_inner(&state.inner).tokens.contains_key("tok-snap"));
        assert!(lock_inner(&state.inner).tokens.contains_key("tok-keep"));
        assert!(lock_inner(&state.inner).procs.is_empty());
    }

    #[test]
    fn delete_all_refuses_outside_root_and_retains_mid_run_additions() {
        let g = TempDirGuard::new("delete-all-snapshot");
        let dl = g.path.join("dl");
        fs::create_dir_all(&dl).unwrap();
        let outside = g.path.join("outside.mp4");
        fs::write(&outside, b"outside").unwrap();
        let state = DownloadsState::new();
        let store = g.path.join("downloads.json");
        {
            let mut inner = lock_inner(&state.inner);
            let mut e1 = entry("dl1", None, None, None, None, "completed", 1, None);
            e1.download_path = dl.to_string_lossy().into_owned();
            e1.file_path = Some(outside.to_string_lossy().into_owned());
            inner.downloads.push(e1);
        }
        let snapshot_ids = delete_all_snapshot(&state);
        {
            // Entry added after the snapshot: must survive delete-all.
            let mut inner = lock_inner(&state.inner);
            inner
                .downloads
                .push(entry("late", None, None, None, None, "completed", 2, None));
        }
        let res = delete_all_with_snapshot(&state, &store, &snapshot_ids);
        assert!(res.ok);
        assert_eq!(res.deleted, 0);
        assert_eq!(res.errors, 1, "outside-root unlink refused + counted");
        assert!(outside.exists(), "outside-root file untouched");
        let remaining = lock_inner(&state.inner).downloads.clone();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "late");
        assert_eq!(load_store(&store).len(), 1);
    }

    #[test]
    fn kill_and_clear_empties_state_reaps_and_cleans() {
        let g = TempDirGuard::new("kill-clear");
        let dl = g.path.join("dl");
        fs::create_dir_all(&dl).unwrap();
        fs::write(dl.join("x.mp4.part"), b"x").unwrap();
        fs::write(dl.join("keep.mp4"), b"x").unwrap();
        let state = DownloadsState::new();
        {
            let mut inner = lock_inner(&state.inner);
            let mut e1 = entry("dl1", None, None, None, None, "downloading", 1, None);
            e1.download_path = dl.to_string_lossy().into_owned();
            inner.downloads.push(e1);
            inner.downloads.push(entry(
                "done1",
                None,
                None,
                None,
                None,
                "completed",
                1,
                Some(2),
            ));
            inner
                .tokens
                .insert("tok".into(), PathBuf::from("/bin/true"));
        }
        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        lock_inner(&state.inner).procs.insert("dl1".into(), child);

        let store = g.path.join("downloads.json");
        kill_and_clear(&state, &store);

        let inner = lock_inner(&state.inner);
        assert!(inner.downloads.is_empty());
        assert!(inner.tokens.is_empty());
        assert!(inner.procs.is_empty(), "proc killed and reaped");
        drop(inner);
        assert!(!dl.join("x.mp4.part").exists());
        assert!(dl.join("keep.mp4").exists());
        assert!(load_store(&store).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn attach_child_kills_orphan_when_entry_missing() {
        let inner_arc = Arc::new(Mutex::new(DownloadsInner::default()));
        let (sink, _events) = sink_collector();
        let child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let start = Instant::now();
        attach_child(
            child,
            "missing-id".into(),
            PathBuf::from("unused.log"),
            PathBuf::from("unused.json"),
            0,
            inner_arc.clone(),
            sink,
        );
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "orphan attach must kill+reap promptly, took {:?}",
            start.elapsed()
        );
        assert!(inner_arc.lock().unwrap().procs.is_empty());
    }

    #[test]
    fn close_decision_cases() {
        assert_eq!(close_decision(0, false), CloseDecision::Proceed);
        assert_eq!(close_decision(0, true), CloseDecision::Proceed);
        assert_eq!(close_decision(2, false), CloseDecision::InterceptEmit);
        assert_eq!(close_decision(2, true), CloseDecision::InterceptSilent);
    }

    #[test]
    fn terminal_entries_suppress_late_lines() {
        let m = state_with_entry(entry("id1", None, None, None, None, "downloading", 1, None));
        let _ = handle_line(&m, "id1", "(frag 1/3)");
        {
            let mut inner = lock_inner(&m);
            inner.downloads[0].status = "error".into();
            inner.downloads[0].last_message = "Cancelled on exit".into();
        }
        assert!(handle_line(&m, "id1", "(frag 3/3)").is_none());
        let inner = lock_inner(&m);
        assert_eq!(inner.downloads[0].completed_fragments, 1);
        assert_eq!(inner.downloads[0].last_message, "Cancelled on exit");
    }

    #[test]
    fn retry_matcher_mirrors_upstream_forms() {
        assert!(retry_message("Retrying (2/5)").is_some());
        assert!(retry_message("retrying  (12/300) again").is_some());
        assert_eq!(
            retry_message("Retrying..."),
            None,
            "bare word must not trigger"
        );
        assert_eq!(retry_message("Retrying failed badly"), None);
        assert!(retry_message("Got error: Connection timed out").is_some());
        assert!(retry_message("Got error: timeout").is_some());
        assert!(retry_message("Got error: timedout").is_some());
        assert!(retry_message("Read timed out").is_some());
        assert!(retry_message("Read time out").is_some());
        assert_eq!(
            retry_message("Read timeout"),
            None,
            "upstream needs a space before out"
        );
        assert_eq!(retry_message("timed out"), None);
        assert_eq!(retry_message("Got error: permission denied"), None);
    }

    #[test]
    fn parser_multibyte_lines_do_not_panic() {
        let m = state_with_entry(entry("id1", None, None, None, None, "downloading", 1, None));
        let p = handle_line(&m, "id1", "🎬✨ (frag 2/4)").expect("frag payload");
        assert_eq!(p["progress"], json!(50));
        for line in [
            "🎬 [download] 50% of ~5MiB at 1MiB/s",
            "🎬 Sleeping 2 seconds",
            "🎬🎬 of 12 MB at 3 MB/s",
            "émoji 🎬 size= 10kB time=00:00:01.00 speed=1.0x",
            "🎬 Duration: 00:01:00.00",
            "émoji 🎬 size= 2048kB time=00:00:30.00 speed=2.0x",
            "🎬 Retrying (1/2)",
            "🎬 Got error: timed out",
            "🎬",
            "🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬🎬",
            "ünïcödé of wïthout size",
            "ends with of",
            "at the end",
        ] {
            let _ = handle_line(&m, "id1", line);
        }
    }

    #[test]
    fn subtitle_naming_matches_upstream_even_for_empty_safelang() {
        let g = TempDirGuard::new("subname");
        let video = g.path.join("raw.mp4");
        fs::write(&video, b"video").unwrap();
        let mut e = entry("id1", None, None, None, None, "downloading", 1, None);
        e.name = "movie".into();
        e.download_path = g.path.to_string_lossy().into_owned();
        e.file_path = Some(video.to_string_lossy().into_owned());
        let sub = |url: &str, lang: Option<&str>| SubtitleEntry {
            url: url.into(),
            lang: lang.map(|s| s.to_string()),
            name: None,
            file_id: None,
            extra: Map::new(),
        };
        e.subtitles = vec![
            sub("http://x/a.srt", Some("!!!")),
            sub("http://x/b.srt", Some("")),
            sub("http://x/c.srt", Some("en")),
            sub("http://x/d.srt", Some("en")),
        ];
        let m = state_with_entry(e);
        let store = g.path.join("downloads.json");
        let (payload, jobs) = finalize_download(&m, "id1", Some(0), "", &store).unwrap();
        assert_eq!(payload["status"], json!("completed"));
        let dest_names: Vec<String> = jobs
            .iter()
            .map(|j| {
                Path::new(&j.dest)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            dest_names,
            vec![
                "movie..srt",
                "movie.unknown.srt",
                "movie.en.srt",
                "movie.en.1.srt"
            ]
        );
        let langs: Vec<&str> = jobs.iter().map(|j| j.lang.as_str()).collect();
        assert_eq!(langs, vec!["!!!", "unknown", "en", "en"]);
    }

    #[cfg(unix)]
    #[test]
    fn known_folder_validation_is_symlink_safe() {
        let g = TempDirGuard::new("symlink-known");
        let real = g.path.join("real-dl");
        let outside = g.path.join("outside");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link_in = g.path.join("link-in");
        let link_out = g.path.join("link-out");
        std::os::unix::fs::symlink(&real, &link_in).unwrap();
        std::os::unix::fs::symlink(&outside, &link_out).unwrap();
        let mut e = entry("id1", None, None, None, None, "completed", 1, Some(2));
        e.download_path = real.to_string_lossy().into_owned();
        let entries = vec![e];
        assert!(path_is_in_known_downloads(
            &link_in.join("movie.mp4"),
            &entries
        ));
        assert!(path_is_in_known_downloads(
            &real.join("movie.mp4"),
            &entries
        ));
        assert!(!path_is_in_known_downloads(
            &link_out.join("secret.txt"),
            &entries
        ));
    }

    #[test]
    fn load_store_skips_bad_entries_keeps_good() {
        let g = TempDirGuard::new("load-lossy");
        let path = g.path.join("downloads.json");
        let good = r#"{"id":"good","status":"completed","startedAt":1,"completedAt":2}"#;
        let bad_type = r#"{"id":123,"status":"completed"}"#;
        fs::write(&path, format!("[{good},{bad_type},\"nope\",42]")).unwrap();
        let loaded = load_store(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "good");
    }

    #[test]
    fn attach_allowed_generation_cases() {
        assert!(attach_allowed(Some("downloading"), 5, 5));
        assert!(
            !attach_allowed(Some("downloading"), 6, 5),
            "kill path bumped generation"
        );
        assert!(!attach_allowed(Some("error"), 5, 5));
        assert!(!attach_allowed(Some("completed"), 5, 5));
        assert!(!attach_allowed(None, 5, 5));
    }

    #[test]
    fn url_origin_omits_userinfo_and_default_port() {
        assert_eq!(
            url_origin("https://user:pass@host:8443/x.m3u8"),
            "https://host:8443"
        );
        assert_eq!(url_origin("https://user@host:443/x"), "https://host");
        assert_eq!(url_origin("http://user:pass@host:80/x"), "http://host");
        assert_eq!(url_origin("http://host:8080/x"), "http://host:8080");
        assert_eq!(url_origin("not a url"), "");
    }
}
