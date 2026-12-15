use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager};

// ── Scheduled backup settings + backup file IO ──────────────────────────────
// Ports upstream src/ipc/storage.js scheduled-backup store (settings file
// "scheduled-backup-settings.json" in app_data) and shouldRun logic, plus
// backend-side backup file write/read used by the frontend export/import.

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ScheduledBackupSettings {
    pub enabled: bool,
    pub path: String,
    #[serde(rename = "keepCount")]
    pub keep_count: u64,
    pub frequency: String,
    #[serde(rename = "lastRun")]
    pub last_run: Option<String>,
}

impl Default for ScheduledBackupSettings {
    fn default() -> Self {
        // Upstream loadScheduledBackupSettings fallback (storage.js:141-147).
        Self {
            enabled: false,
            path: String::new(),
            keep_count: 5,
            frequency: "startup".to_string(),
            last_run: None,
        }
    }
}

const BACKUP_MAX_BYTES: u64 = 10 * 1024 * 1024;
static BACKUP_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn scheduled_backup_settings_file(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("scheduled-backup-settings.json"))
}

pub(crate) fn load_scheduled_backup_settings(path: &Path) -> ScheduledBackupSettings {
    // Upstream: any read/parse failure -> defaults.
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => ScheduledBackupSettings::default(),
    }
}

pub(crate) fn atomic_write_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "scheduled-backup-settings.json".to_string());
    let tmp_path = path.with_file_name(format!("{file_name}.tmp"));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| format!("failed to write settings file: {e}"))?;
        f.write_all(text.as_bytes())
            .map_err(|e| format!("failed to write settings file: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("failed to write settings file: {e}"))?;
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write settings file: {e}"));
    }
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

pub(crate) fn save_scheduled_backup_settings(
    path: &Path,
    settings: &ScheduledBackupSettings,
) -> Result<(), String> {
    let text = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("failed to serialize settings: {e}"))?;
    atomic_write_text(path, &text)
}

#[tauri::command]
pub fn get_scheduled_backup_settings(app: tauri::AppHandle) -> ScheduledBackupSettings {
    match scheduled_backup_settings_file(&app) {
        Some(path) => load_scheduled_backup_settings(&path),
        None => ScheduledBackupSettings::default(),
    }
}

#[tauri::command]
pub fn set_scheduled_backup_settings(
    app: tauri::AppHandle,
    settings: ScheduledBackupSettings,
) -> Result<(), String> {
    let path = scheduled_backup_settings_file(&app)
        .ok_or_else(|| "app data directory unavailable".to_string())?;
    save_scheduled_backup_settings(&path, &settings)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse an ISO-8601 timestamp to epoch milliseconds.
/// Returns None for garbage/out-of-range fields, which mirrors upstream
/// new Date(bad).getTime() being NaN (comparisons false).
fn parse_iso8601_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date_part, time_part) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let (y_s, rest) = date_part.split_once('-')?;
    let (m_s, d_s) = rest.split_once('-')?;
    let year: i64 = y_s.parse().ok()?;
    let month: i64 = m_s.parse().ok()?;
    let day: i64 = d_s.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hms, offset_ms): (&str, i64) = if let Some(stripped) = time_part.strip_suffix('Z') {
        (stripped, 0)
    } else if let Some(idx) = time_part.rfind(['+', '-']) {
        let (core, zone) = time_part.split_at(idx);
        let sign: i64 = if zone.starts_with('-') { -1 } else { 1 };
        let zone_digits: String = zone[1..].chars().filter(|c| c.is_ascii_digit()).collect();
        if zone_digits.len() < 3 {
            return None;
        }
        let (oh, om) = if zone.contains(':') {
            let (h, m) = zone[1..].split_once(':')?;
            (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
        } else {
            let (h, m) = zone_digits.split_at(zone_digits.len() - 2);
            (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
        };
        if oh > 23 || om > 59 {
            return None;
        }
        (core, sign * ((oh * 3600 + om * 60) * 1000))
    } else {
        (time_part, 0)
    };
    let mut hms_parts = hms.split(':');
    let hour: i64 = hms_parts.next()?.parse().ok()?;
    let minute: i64 = hms_parts.next()?.parse().ok()?;
    // Seconds are optional (HH:MM accepted). Naive timestamps (no zone
    // designator) are interpreted as UTC — a documented narrowing: every
    // write this app makes carries Z (frontend toISOString), and
    // hand-edited naive values are accepted as UTC rather than rejected.
    let (second, frac_ms): (i64, i64) = match hms_parts.next() {
        None => (0, 0),
        Some(sec_part) => {
            if hms_parts.next().is_some() {
                return None;
            }
            let (sec_s, frac) = match sec_part.split_once('.') {
                Some((main, frac)) => {
                    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    let mut digits = frac.to_string();
                    digits.truncate(3);
                    while digits.len() < 3 {
                        digits.push('0');
                    }
                    (main, digits.parse::<i64>().unwrap_or(0))
                }
                None => (sec_part, 0),
            };
            (sec_s.parse::<i64>().ok()?, frac)
        }
    };
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000) + frac_ms - offset_ms)
}

/// Pure port of upstream shouldRunScheduledBackup (storage.js:156-166):
/// disabled or no path -> false; startup -> true; never run -> true;
/// daily/weekly/monthly when the interval has elapsed (boundary inclusive);
/// anything else (unknown frequency, unparseable lastRun) -> false.
pub(crate) fn should_run_scheduled_backup(settings: &ScheduledBackupSettings, now_ms: i64) -> bool {
    if !settings.enabled || settings.path.is_empty() {
        return false;
    }
    if settings.frequency == "startup" {
        return true;
    }
    let last = match &settings.last_run {
        Some(s) if !s.is_empty() => s,
        _ => return true,
    };
    let Some(last_ms) = parse_iso8601_ms(last) else {
        return false;
    };
    let diff = now_ms - last_ms;
    match settings.frequency.as_str() {
        "daily" => diff >= 86_400_000,
        "weekly" => diff >= 604_800_000,
        "monthly" => diff >= 2_592_000_000,
        _ => false,
    }
}

fn utc_ymdhms_from_unix(secs: i64) -> (i64, u64, u64, u64, u64, u64) {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (hour, minute, second) = (sod / 3600, (sod % 3600) / 60, sod % 60);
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
    (
        y,
        m as u64,
        d as u64,
        hour as u64,
        minute as u64,
        second as u64,
    )
}

/// Backend-generated backup filename (UTC, no tz database without chrono).
/// Uniqueness is allocated at write time by write_backup_file_inner's
/// atomic name-allocation loop (hard-link preferred, create_new copy
/// fallback), not by this name alone.
fn backup_filename(now_ms: i64) -> String {
    let (y, mo, d, h, mi, se) = utc_ymdhms_from_unix(now_ms.div_euclid(1000));
    format!("streambert-backup-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{se:02}.json")
}

enum AllocStep {
    Done(String),
    Taken,
    Failed(String),
}

/// Try to claim `filename` in `dir` for the already-written temp file.
/// Preferred path is an atomic hard_link (fails AlreadyExists without
/// overwriting). On filesystems without hard links (FAT/exFAT/network
/// shares) any non-AlreadyExists hard_link error falls back to claiming
/// the name with create_new and copying the temp content into it, so the
/// suffix sequence still advances on collision. `force_fallback` exists
/// for tests to exercise the copy path on hard-link-capable filesystems.
fn try_allocate_backup_name(
    dir: &Path,
    tmp_path: &Path,
    filename: &str,
    force_fallback: bool,
) -> AllocStep {
    if !force_fallback {
        match fs::hard_link(tmp_path, dir.join(filename)) {
            Ok(()) => return AllocStep::Done(filename.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return AllocStep::Taken;
            }
            Err(_) => {
                // Hard links unsupported here: fall through to copy path.
            }
        }
    }
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(filename))
    {
        Ok(mut out) => {
            let copy_ok = (|| -> std::io::Result<()> {
                let mut src = fs::File::open(tmp_path)?;
                std::io::copy(&mut src, &mut out)?;
                out.sync_all()
            })();
            match copy_ok {
                Ok(()) => AllocStep::Done(filename.to_string()),
                Err(e) => {
                    let _ = fs::remove_file(dir.join(filename));
                    AllocStep::Failed(format!("failed to write backup file: {e}"))
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => AllocStep::Taken,
        Err(e) => AllocStep::Failed(format!("failed to write backup file: {e}")),
    }
}

/// Sort key for a backup filename: (timestamp segment, collision suffix).
/// `streambert-backup-YYYYMMDD-HHMMSS.json` is suffix 1 (the original);
/// `...-HHMMSS-N.json` is suffix N. Parsing the tail of the unsuffixed
/// name as a number would yield the HHMMSS value (e.g. 221320), sorting
/// the base file AFTER same-second suffixed files and pruning the newest.
fn backup_name_sort_key(name: &str) -> (String, u64) {
    let stem = name.strip_suffix(".json").unwrap_or(name);
    let segs: Vec<&str> = stem.split('-').collect();
    // ["streambert", "backup", YYYYMMDD, HHMMSS] or [..., HHMMSS, N]
    if segs.len() >= 5 {
        if let Ok(n) = segs[segs.len() - 1].parse::<u64>() {
            return (segs[2..segs.len() - 1].join("-"), n);
        }
    }
    if segs.len() >= 4 {
        (segs[2..].join("-"), 1)
    } else {
        (String::new(), 1)
    }
}

fn prune_backups(dir: &Path, just_written: &str, keep: u64) {
    if keep == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    // (mtime, timestamp segment, collision suffix, name) — newest first:
    // mtime desc, then timestamp desc, then suffix desc, then name desc.
    let mut candidates: Vec<(SystemTime, String, u64, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("streambert-backup-") && name.ends_with(".json") {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let (timestamp, suffix) = backup_name_sort_key(&name);
            candidates.push((mtime, timestamp, suffix, name));
        }
    }
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
    });
    let names: Vec<String> = candidates.into_iter().map(|c| c.3).collect();

    let keep_n = keep.min(names.len() as u64) as usize;
    let mut kept: Vec<String> = names.iter().take(keep_n).cloned().collect();
    if !kept.iter().any(|n| n == just_written) {
        if let Some(last) = kept.last_mut() {
            *last = just_written.to_string();
        } else {
            kept.push(just_written.to_string());
        }
    }
    for name in &names {
        if !kept.contains(name) {
            let _ = fs::remove_file(dir.join(name));
        }
    }
}

fn write_backup_file_inner(
    folder: &str,
    content: &str,
    now_ms_value: i64,
    force_fallback: bool,
    keep_count: Option<u64>,
) -> Result<String, String> {
    let dir = Path::new(folder);
    if !dir.is_dir() {
        // Folder is user-typed input; echoing it back verbatim is acceptable.
        return Err(format!("backup folder does not exist: {folder}"));
    }
    if content.len() as u64 > BACKUP_MAX_BYTES {
        return Err("backup content too large".to_string());
    }
    let base = backup_filename(now_ms_value);
    let stem = base.strip_suffix(".json").unwrap_or(&base).to_string();
    let counter = BACKUP_TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp_path = dir.join(format!(
        ".streambert-backup-{}-{}.tmp",
        std::process::id(),
        counter
    ));
    let write_tmp = (|| -> Result<(), String> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("failed to write backup file: {e}"))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("failed to write backup file: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("failed to write backup file: {e}"))?;
        Ok(())
    })();
    if let Err(e) = write_tmp {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    // Allocate the final name atomically (never overwrites), retrying
    // with -2, -3, ... suffixes on collision.
    for attempt in 1..=1000 {
        let filename = if attempt == 1 {
            base.clone()
        } else {
            format!("{stem}-{attempt}.json")
        };
        match try_allocate_backup_name(dir, &tmp_path, &filename, force_fallback) {
            AllocStep::Done(name) => {
                let _ = fs::remove_file(&tmp_path);
                if let Some(keep) = keep_count.filter(|n| *n > 0) {
                    prune_backups(dir, &name, keep);
                }
                if let Ok(dir_file) = fs::File::open(dir) {
                    let _ = dir_file.sync_all();
                }
                return Ok(name);
            }
            AllocStep::Taken => continue,
            AllocStep::Failed(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(e);
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err("could not allocate a free backup filename".to_string())
}

#[tauri::command]
pub fn write_backup_file(
    folder: String,
    content: String,
    keep_count: Option<u64>,
) -> Result<String, String> {
    write_backup_file_inner(&folder, &content, now_ms(), false, keep_count)
}

#[tauri::command]
pub fn read_backup_file(path: String) -> Result<String, String> {
    let p = Path::new(&path);
    let ext_ok = p
        .extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("json"))
        .unwrap_or(false);
    if !ext_ok {
        return Err("only .json backup files are supported".to_string());
    }
    // Open once and read from the handle: metadata is only a fast-path
    // pre-check; the take(MAX+1) read proves oversize even if the file
    // grows between metadata and read (no TOCTOU re-open by path).
    let mut file = OpenOptions::new()
        .read(true)
        .open(p)
        .map_err(|_| "backup file not found".to_string())?;
    let meta = file
        .metadata()
        .map_err(|_| "backup file not found".to_string())?;
    if !meta.is_file() {
        return Err("backup file not found".to_string());
    }
    if meta.len() > BACKUP_MAX_BYTES {
        return Err("backup file too large".to_string());
    }
    let mut bytes: Vec<u8> = Vec::new();
    (&mut file)
        .take(BACKUP_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read backup file: {e}"))?;
    if bytes.len() as u64 > BACKUP_MAX_BYTES {
        return Err("backup file too large".to_string());
    }
    String::from_utf8(bytes).map_err(|_| "backup file is not valid UTF-8".to_string())
}
/// Total bytes of all regular files under `path`, walked iteratively.
///
/// Symlinks are deliberately not followed or counted: `DirEntry::file_type`
/// does not follow symlinks, so a symlink is neither `is_dir` nor `is_file`
/// here and is skipped. This avoids loops from cyclic links.
fn dir_size(path: &Path) -> Result<u64, String> {
    if !path.exists() {
        return Ok(0);
    }
    let mut total: u64 = 0;
    let mut stack: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = fs::read_dir(&current)
            .map_err(|e| format!("failed to read directory {}: {}", current.display(), e))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| format!("failed to read entry in {}: {}", current.display(), e))?;
            let file_type = entry
                .file_type()
                .map_err(|e| format!("failed to inspect {}: {}", entry.path().display(), e))?;
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                let len = entry
                    .metadata()
                    .map_err(|e| format!("failed to stat {}: {}", entry.path().display(), e))?
                    .len();
                total = total
                    .checked_add(len)
                    .ok_or_else(|| "size overflow".to_string())?;
            }
            // Symlinks fall through: neither dir nor file, so skipped on purpose.
        }
    }
    Ok(total)
}

fn clear_cache_at(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_dir_all(path)
            .map_err(|e| format!("failed to remove cache directory {}: {}", path.display(), e))?;
    }
    fs::create_dir_all(path).map_err(|e| {
        format!(
            "failed to recreate cache directory {}: {}",
            path.display(),
            e
        )
    })
}

fn remove_app_files(app_data: &Path) -> Result<(), String> {
    for name in ["downloads.json", "scheduled-backup-settings.json"] {
        let path = app_data.join(name);
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("failed to remove {}: {}", path.display(), e))?;
        }
    }
    Ok(())
}

#[tauri::command]
pub fn get_cache_size(app_handle: tauri::AppHandle) -> Result<u64, String> {
    let cache = app_handle
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?;
    dir_size(&cache)
}

#[tauri::command]
pub fn get_downloads_size(app_handle: tauri::AppHandle) -> Result<u64, String> {
    let app_data = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?;
    dir_size(&app_data.join("downloads"))
}

fn clear_watch_data_at(path: &Path) -> Result<(), String> {
    clear_cache_at(path)
}

#[tauri::command]
pub fn clear_watch_data(app_handle: tauri::AppHandle) -> Result<(), String> {
    let cache = app_handle
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?;
    clear_watch_data_at(&cache)
}

#[tauri::command]
pub fn clear_app_cache(app_handle: tauri::AppHandle) -> Result<(), String> {
    let cache = app_handle
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?;
    clear_cache_at(&cache)
}

#[tauri::command]
pub fn reset_app(app_handle: tauri::AppHandle) -> Result<(), String> {
    let app_data = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?;
    // Stop Discord RPC (disable + disconnect + join) and cancel any
    // in-flight updater download before files are removed below.
    if let Some(discord) = app_handle.try_state::<super::discord::DiscordState>() {
        super::discord::stop_discord_rpc(&discord);
    }
    if let Some(updates) = app_handle.try_state::<super::updates::UpdateState>() {
        super::updates::request_update_cancel(&updates);
    }
    // Kill any running downloads and clear the in-memory store before the
    // downloads.json file is removed below.
    if let Some(state) = app_handle.try_state::<super::downloads::DownloadsState>() {
        super::downloads::kill_and_clear(&state, &app_data.join("downloads.json"));
    }
    for key in super::secrets::SECRET_KEYS {
        super::secrets::delete_secret(key)?;
    }
    remove_app_files(&app_data)
}

// ── Legacy Electron data migration ────────────────────────────────────────────
// Reads (never modifies) the Electron userData directory written by the
// upstream build: downloads.json (src/ipc/downloads.js), secure-store.json
// and .secret-migration.json (src/ipc/storage.js), blockStats.json
// (src/ipc/blockStats.js). Nothing in this section returns file contents or
// secret values: check returns booleans + a count, import returns counts.

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyDataCheck {
    pub downloads_found: bool,
    pub secure_store_found: bool,
    pub blockstats_found: bool,
    pub downloads_count: usize,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyImportResult {
    pub imported_downloads: usize,
    pub skipped_downloads: usize,
    pub secrets_imported: usize,
    pub needs_manual_token: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyOs {
    Linux,
    Macos,
    Windows,
}

/// Pure per-OS Electron userData resolution. Linux follows the XDG base-dir
/// rule Electron uses ($XDG_CONFIG_HOME or ~/.config); macOS is
/// ~/Library/Application Support; Windows is %APPDATA% (falling back to
/// ~/AppData/Roaming). Env access is injected so every arm is unit-tested
/// on any host; the production wrapper reads std::env (no home_dir()).
pub(crate) fn legacy_user_data_dir_for(
    os: LegacyOs,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let env_nonempty = |k: &str| get_env(k).filter(|v| !v.trim().is_empty());
    match os {
        LegacyOs::Linux => {
            if let Some(xdg) = env_nonempty("XDG_CONFIG_HOME") {
                Some(PathBuf::from(xdg).join("streambert"))
            } else {
                env_nonempty("HOME").map(|h| PathBuf::from(h).join(".config").join("streambert"))
            }
        }
        LegacyOs::Macos => env_nonempty("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("Application Support")
                .join("streambert")
        }),
        LegacyOs::Windows => {
            if let Some(appdata) = env_nonempty("APPDATA") {
                Some(PathBuf::from(appdata).join("streambert"))
            } else {
                env_nonempty("HOME").map(|h| {
                    PathBuf::from(h)
                        .join("AppData")
                        .join("Roaming")
                        .join("streambert")
                })
            }
        }
    }
}

pub(crate) fn legacy_user_data_dir() -> Option<PathBuf> {
    let os = match std::env::consts::OS {
        "linux" | "android" => LegacyOs::Linux,
        "macos" | "ios" => LegacyOs::Macos,
        "windows" => LegacyOs::Windows,
        _ => return None,
    };
    legacy_user_data_dir_for(os, &|k| std::env::var(k).ok())
}

fn check_legacy_at(dir: Option<&Path>) -> LegacyDataCheck {
    let zero = LegacyDataCheck {
        downloads_found: false,
        secure_store_found: false,
        blockstats_found: false,
        downloads_count: 0,
    };
    let Some(dir) = dir else {
        return zero;
    };
    let downloads_path = dir.join("downloads.json");
    let downloads_found = downloads_path.is_file();
    let downloads_count = if downloads_found {
        match fs::read_to_string(&downloads_path) {
            Ok(raw) => super::downloads::parse_store_entries(&raw)
                .map(|(good, _bad)| good.len())
                .unwrap_or(0),
            Err(_) => 0,
        }
    } else {
        0
    };
    LegacyDataCheck {
        downloads_found,
        secure_store_found: dir.join("secure-store.json").is_file(),
        blockstats_found: dir.join("blockStats.json").is_file(),
        downloads_count,
    }
}

#[tauri::command]
pub fn check_legacy_data(_app: tauri::AppHandle) -> LegacyDataCheck {
    check_legacy_at(legacy_user_data_dir().as_deref())
}

/// Classification of one secure-store.json value. Upstream
/// (src/ipc/storage.js:23-58) writes safeStorage ciphertext base64 when OS
/// encryption is available and plain base64 when it is not, with NO marker
/// distinguishing the two in the file. Readable therefore means: canonical
/// base64 decoding to strict UTF-8 printable text (no control/whitespace
/// characters, within the secret size cap). Chromium OSCrypt ciphertexts
/// (v10/v11-prefixed binary) fail the UTF-8/printable checks.
#[derive(Clone, PartialEq)]
pub(crate) enum LegacySecretValue {
    Readable(String),
    Opaque,
    Empty,
}

/// Redacted Debug: a readable value is a secret and must never print.
impl std::fmt::Debug for LegacySecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Readable(_) => write!(f, "Readable(<redacted>)"),
            Self::Opaque => write!(f, "Opaque"),
            Self::Empty => write!(f, "Empty"),
        }
    }
}

pub(crate) fn classify_legacy_secret_value(raw: &str) -> LegacySecretValue {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return LegacySecretValue::Empty;
    }
    let bytes = match STANDARD.decode(trimmed) {
        Ok(b) => b,
        Err(_) => return LegacySecretValue::Opaque,
    };
    if bytes.is_empty() {
        return LegacySecretValue::Empty;
    }
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => return LegacySecretValue::Opaque,
    };
    if text.is_empty() {
        return LegacySecretValue::Empty;
    }
    if text.chars().count() > 8192 {
        return LegacySecretValue::Opaque;
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return LegacySecretValue::Opaque;
    }
    if STANDARD.encode(text.as_bytes()) != trimmed {
        return LegacySecretValue::Opaque;
    }
    LegacySecretValue::Readable(text)
}

#[derive(Default, PartialEq)]
pub(crate) struct SecretImportPlan {
    pub to_import: Vec<(String, String)>,
    pub needs_manual_token: bool,
}

/// Redacted Debug: prints key names and counts only, never values.
impl std::fmt::Debug for SecretImportPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&str> = self.to_import.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("SecretImportPlan")
            .field("keys", &keys)
            .field("needs_manual_token", &self.needs_manual_token)
            .finish()
    }
}

/// Plan the secret import from file texts only (no keychain writes here, so
/// tests can pin the semantics without touching the real keychain).
/// Precedence: .secret-migration.json plaintext entries first (upstream
/// writes them only after a successful decrypt, storage.js:72-124), then
/// readable secure-store entries for keys not already planned. Only the
/// SECRET_KEYS allowlist is considered. needs_manual_token is set when a
/// tmdbToken entry exists but is opaque/unreadable in both files.
pub(crate) fn plan_secret_import(
    store_text: Option<&str>,
    migration_text: Option<&str>,
) -> SecretImportPlan {
    let mut plan = SecretImportPlan::default();
    if let Some(raw) = migration_text {
        if let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(raw) {
            for key in super::secrets::SECRET_KEYS {
                match obj.get(key) {
                    Some(serde_json::Value::String(s))
                        if !s.is_empty()
                            && s.chars().count() <= 8192
                            && !s.chars().any(|c| c.is_control()) =>
                    {
                        plan.to_import.push((key.to_string(), s.clone()));
                    }
                    Some(_) => {
                        if key == "tmdbToken" {
                            plan.needs_manual_token = true;
                        }
                    }
                    None => {}
                }
            }
        }
    }
    if let Some(raw) = store_text {
        if let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(raw) {
            for key in super::secrets::SECRET_KEYS {
                if plan.to_import.iter().any(|(k, _)| k == key) {
                    continue;
                }
                match obj.get(key) {
                    Some(serde_json::Value::String(s)) => match classify_legacy_secret_value(s) {
                        LegacySecretValue::Readable(v) => {
                            plan.to_import.push((key.to_string(), v));
                        }
                        LegacySecretValue::Opaque => {
                            if key == "tmdbToken" {
                                plan.needs_manual_token = true;
                            }
                        }
                        LegacySecretValue::Empty => {}
                    },
                    Some(_) => {
                        if key == "tmdbToken" {
                            plan.needs_manual_token = true;
                        }
                    }
                    None => {}
                }
            }
        }
    }
    plan
}

/// Planned secret writes that are not already present in the keychain
/// (never-overwrite rule, factored out for tests with a fake sink).
pub(crate) fn pending_secret_import(
    plan: &SecretImportPlan,
    is_present: &dyn Fn(&str) -> bool,
) -> Vec<(String, String)> {
    plan.to_import
        .iter()
        .filter(|(k, _)| !is_present(k))
        .cloned()
        .collect()
}

/// Manual re-entry is needed only when the plan flagged an opaque
/// tmdbToken AND no token ended up in the keychain.
pub(crate) fn resolve_needs_manual_token(plan: &SecretImportPlan, token_present: bool) -> bool {
    plan.needs_manual_token && !token_present
}

/// Import downloads under the DownloadsState lock: clone-merge-replace
/// all happen while holding `inner`, so additions landing concurrently
/// (run_download completions, subtitle registrations — every writer goes
/// through this lock) either precede the clone and merge as existing, or
/// follow the replace and survive. The legacy file is small; holding the
/// lock across its read+parse beats a re-read retry loop here.
fn import_downloads_into_state(
    legacy_dir: &Path,
    state: &super::downloads::DownloadsState,
    store_path: Option<&Path>,
) -> (usize, usize) {
    let mut inner = super::downloads::lock_inner(&state.inner);
    let existing = inner.downloads.clone();
    let (merged, imported, skipped) = import_downloads_at(legacy_dir, existing);
    if imported > 0 {
        inner.downloads = merged;
        if let Some(path) = store_path {
            super::downloads::save_store_locked(&inner, path);
        }
    }
    (imported, skipped)
}
fn import_downloads_at(
    legacy_dir: &Path,
    existing: Vec<super::downloads::DownloadEntry>,
) -> (Vec<super::downloads::DownloadEntry>, usize, usize) {
    let raw = match fs::read_to_string(legacy_dir.join("downloads.json")) {
        Ok(r) => r,
        Err(_) => return (existing, 0, 0),
    };
    match super::downloads::parse_store_entries(&raw) {
        Some((good, bad)) => super::downloads::merge_download_entries(existing, good, bad),
        None => (existing, 0, 0),
    }
}

/// Load the legacy-import block-stats snapshot from the LEGACY SOURCE
/// file (never the just-copied destination, which a worker flush could
/// have overwritten between copy and load) — micro-fix item 4.
fn load_import_source_snapshot(
    legacy_dir: &Path,
) -> super::blockstats::BlockStatsSnapshot {
    super::blockstats::load_snapshot(
        &legacy_dir.join(super::blockstats::BLOCK_STATS_FILE),
    )
}

/// Returns true only when the copy actually landed (destination was
/// absent and the copy succeeded) — the import path merges into the
/// managed store in exactly that case.
fn copy_blockstats_at(legacy_dir: &Path, app_data: &Path) -> bool {
    let src = legacy_dir.join("blockStats.json");
    let dst = app_data.join("blockStats.json");
    if src.is_file() && !dst.exists() {
        if let Some(parent) = dst.parent() {
            if fs::create_dir_all(parent).is_err() {
                return false;
            }
        }
        return fs::copy(&src, &dst).is_ok();
    }
    false
}

#[tauri::command]
pub fn import_legacy_data(app: tauri::AppHandle) -> Result<LegacyImportResult, String> {
    let zero = LegacyImportResult {
        imported_downloads: 0,
        skipped_downloads: 0,
        secrets_imported: 0,
        needs_manual_token: false,
    };
    let dir = match legacy_user_data_dir() {
        Some(d) => d,
        None => return Ok(zero),
    };
    let store_path = super::downloads::downloads_store_path(&app);
    let downloads_state = app.try_state::<super::downloads::DownloadsState>();
    // With live state, clone-merge-replace runs entirely under the
    // DownloadsState lock (see import_downloads_into_state) so concurrent
    // additions cannot be lost between snapshot and replace.
    let (imported_downloads, skipped_downloads) = match &downloads_state {
        Some(s) => import_downloads_into_state(&dir, s, store_path.as_deref()),
        None => {
            let existing = match &store_path {
                Some(p) => super::downloads::load_store(p),
                None => Vec::new(),
            };
            let (merged, imported, skipped) = import_downloads_at(&dir, existing);
            if imported > 0 {
                if let Some(path) = &store_path {
                    let inner = super::downloads::DownloadsInner {
                        downloads: merged,
                        ..Default::default()
                    };
                    super::downloads::save_store_locked(&inner, path);
                }
            }
            (imported, skipped)
        }
    };
    let store_text = fs::read_to_string(dir.join("secure-store.json")).ok();
    let migration_text = fs::read_to_string(dir.join(".secret-migration.json")).ok();
    let plan = plan_secret_import(store_text.as_deref(), migration_text.as_deref());
    let present =
        |key: &str| matches!(super::secrets::get_secret(key), Ok(Some(v)) if !v.is_empty());
    let mut secrets_imported = 0usize;
    for (key, value) in pending_secret_import(&plan, &present) {
        if super::secrets::set_secret(&key, &value).is_ok() {
            secrets_imported += 1;
        }
    }
    let needs_manual_token = resolve_needs_manual_token(&plan, present("tmdbToken"));
    if let Ok(app_data) = app.path().app_data_dir() {
        // Only when the copy actually landed, merge the imported snapshot
        // into the managed store — otherwise the first debounced flush
        // would clobber the imported file with stale startup totals.
        // The merge snapshot loads from the LEGACY SOURCE file, never the
        // just-copied destination (a worker flush could land in between).
        if copy_blockstats_at(&dir, &app_data) {
            if let Some(store) = app.try_state::<super::blockstats::BlockStatsStore>() {
                let snap = load_import_source_snapshot(&dir);
                store.merge_imported_snapshot(&snap);
                // Absolute post-merge refresh for any already-initialized
                // frontend (micro-fix item 5).
                let absolute = store.snapshot();
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.emit("block-stats-snapshot", &absolute);
                } else {
                    let _ = app.emit("block-stats-snapshot", &absolute);
                }
            }
        }
    }
    Ok(LegacyImportResult {
        imported_downloads,
        skipped_downloads,
        secrets_imported,
        needs_manual_token,
    })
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
                "streambert-tauri-test-{}-{}-{}",
                std::process::id(),
                n,
                label
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn dir_size_sums_nested_files_and_missing_is_zero() {
        let guard = TempDirGuard::new("dir-size");
        fs::write(guard.path.join("a.txt"), "abc").unwrap();
        let sub = guard.path.join("sub");
        fs::create_dir_all(sub.join("deep")).unwrap();
        fs::write(sub.join("b.txt"), "abcd").unwrap();
        fs::write(sub.join("deep").join("c.txt"), "abcde").unwrap();

        assert_eq!(dir_size(&guard.path).unwrap(), 3 + 4 + 5);
        assert_eq!(dir_size(&guard.path.join("does-not-exist")).unwrap(), 0);
    }

    #[test]
    fn clear_cache_at_removes_contents_and_recreates_empty_dir() {
        let guard = TempDirGuard::new("clear-cache");
        let cache = guard.path.join("cache");
        fs::create_dir_all(cache.join("nested")).unwrap();
        fs::write(cache.join("nested").join("file.txt"), "payload").unwrap();
        fs::write(cache.join("top.txt"), "payload").unwrap();

        clear_cache_at(&cache).unwrap();

        assert!(cache.is_dir(), "cache dir should exist after clear");
        assert_eq!(
            fs::read_dir(&cache).unwrap().count(),
            0,
            "cache dir should be empty after clear"
        );

        // Missing dir is recreated empty, not an error.
        let missing = guard.path.join("never-created");
        clear_cache_at(&missing).unwrap();
        assert!(missing.is_dir());
        assert_eq!(fs::read_dir(&missing).unwrap().count(), 0);
    }

    #[test]
    fn remove_app_files_removes_only_listed_files() {
        let guard = TempDirGuard::new("remove-app-files");
        fs::write(guard.path.join("downloads.json"), "[]").unwrap();
        fs::write(guard.path.join("scheduled-backup-settings.json"), "{}").unwrap();
        fs::write(guard.path.join("keep.txt"), "keep-me").unwrap();

        remove_app_files(&guard.path).unwrap();

        assert!(!guard.path.join("downloads.json").exists());
        assert!(!guard.path.join("scheduled-backup-settings.json").exists());
        assert_eq!(
            fs::read_to_string(guard.path.join("keep.txt")).unwrap(),
            "keep-me",
            "unrelated file must be untouched"
        );

        // Absent on second call is Ok.
        remove_app_files(&guard.path).unwrap();
    }

    fn sb(enabled: bool, path: &str, freq: &str, last: Option<&str>) -> ScheduledBackupSettings {
        ScheduledBackupSettings {
            enabled,
            path: path.to_string(),
            keep_count: 5,
            frequency: freq.to_string(),
            last_run: last.map(|s| s.to_string()),
        }
    }

    #[test]
    fn should_run_boundaries() {
        let now = 1_700_000_000_000_i64; // 2023-11-14T22:13:20.000Z
        assert!(!should_run_scheduled_backup(
            &sb(false, "/x", "startup", None),
            now
        ));
        assert!(!should_run_scheduled_backup(
            &sb(true, "", "startup", None),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "startup", Some("2023-11-14T22:13:19.000Z")),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "startup", None),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "daily", Some("2023-11-13T22:13:20.000Z")),
            now
        ));
        assert!(!should_run_scheduled_backup(
            &sb(true, "/x", "daily", Some("2023-11-13T22:13:20.001Z")),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "daily", None),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "daily", Some("")),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "weekly", Some("2023-11-07T22:13:20.000Z")),
            now
        ));
        assert!(!should_run_scheduled_backup(
            &sb(true, "/x", "weekly", Some("2023-11-07T22:13:20.001Z")),
            now
        ));
        assert!(should_run_scheduled_backup(
            &sb(true, "/x", "monthly", Some("2023-10-15T22:13:20.000Z")),
            now
        ));
        assert!(!should_run_scheduled_backup(
            &sb(true, "/x", "daily", Some("not-a-date")),
            now
        ));
        assert!(!should_run_scheduled_backup(
            &sb(true, "/x", "hourly", Some("2020-01-01T00:00:00.000Z")),
            now
        ));
    }

    #[test]
    fn parse_iso8601_cases() {
        assert_eq!(parse_iso8601_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            parse_iso8601_ms("2023-11-14T22:13:20.000Z"),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            parse_iso8601_ms("2023-11-15T00:13:20+02:00"),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            parse_iso8601_ms("2023-11-14T22:13:20.5Z"),
            Some(1_700_000_000_500)
        );
        assert_eq!(parse_iso8601_ms("garbage"), None);
        assert_eq!(parse_iso8601_ms("2023-13-01T00:00:00Z"), None);
        assert_eq!(
            parse_iso8601_ms("2023-11-14 22:13:20Z"),
            Some(1_700_000_000_000)
        );
        // HH:MM without seconds accepted; naive (no zone) read as UTC.
        assert_eq!(
            parse_iso8601_ms("2023-11-14T22:13Z"),
            Some(1_699_999_980_000)
        );
        assert_eq!(
            parse_iso8601_ms("2023-11-14T22:13"),
            Some(1_699_999_980_000)
        );
    }

    #[test]
    fn backup_filename_known_values() {
        assert_eq!(backup_filename(0), "streambert-backup-19700101-000000.json");
        assert_eq!(
            backup_filename(1_700_000_000_000),
            "streambert-backup-20231114-221320.json"
        );
    }

    #[test]
    fn scheduled_settings_roundtrip_and_defaults() {
        let guard = TempDirGuard::new("sb-settings");
        let path = guard.path.join("scheduled-backup-settings.json");
        assert_eq!(
            load_scheduled_backup_settings(&path),
            ScheduledBackupSettings::default()
        );
        let settings = ScheduledBackupSettings {
            enabled: true,
            path: "/backups".into(),
            keep_count: 3,
            frequency: "daily".into(),
            last_run: Some("2023-01-01T00:00:00.000Z".into()),
        };
        save_scheduled_backup_settings(&path, &settings).unwrap();
        assert_eq!(load_scheduled_backup_settings(&path), settings);
        fs::write(&path, "{corrupt").unwrap();
        assert_eq!(
            load_scheduled_backup_settings(&path),
            ScheduledBackupSettings::default()
        );
        fs::write(&path, "{}").unwrap();
        assert_eq!(
            load_scheduled_backup_settings(&path),
            ScheduledBackupSettings::default()
        );
    }

    #[test]
    fn backup_file_write_read_roundtrip_and_errors() {
        let guard = TempDirGuard::new("backup-io");
        let content = serde_json::json!({"a": 1}).to_string();
        let filename = write_backup_file(
            guard.path.to_string_lossy().into_owned(),
            content.clone(),
            None,
        )
        .unwrap();
        assert!(filename.starts_with("streambert-backup-") && filename.ends_with(".json"));
        let full = guard.path.join(&filename);
        assert!(full.is_file());
        assert_eq!(
            read_backup_file(full.to_string_lossy().into_owned()).unwrap(),
            content
        );
        let err = write_backup_file("/nonexistent-backup-folder-xyz".into(), "{}".into(), None)
            .unwrap_err();
        assert!(err.contains("/nonexistent-backup-folder-xyz"), "{err}");
        let file_folder = guard.path.join("afile");
        fs::write(&file_folder, b"x").unwrap();
        assert!(
            write_backup_file(
                file_folder.to_string_lossy().into_owned(),
                "{}".into(),
                None
            )
            .is_err()
        );
        let big = "x".repeat(10 * 1024 * 1024 + 1);
        assert!(
            write_backup_file(guard.path.to_string_lossy().into_owned(), big, None)
                .unwrap_err()
                .contains("too large")
        );
        let txt = guard.path.join("note.txt");
        fs::write(&txt, b"{}").unwrap();
        assert!(
            read_backup_file(txt.to_string_lossy().into_owned())
                .unwrap_err()
                .contains(".json")
        );
        let bad = guard.path.join("bad.json");
        fs::write(&bad, [0xffu8, 0xfe]).unwrap();
        assert!(
            read_backup_file(bad.to_string_lossy().into_owned())
                .unwrap_err()
                .contains("UTF-8")
        );
        let bigf = guard.path.join("big.json");
        fs::write(&bigf, vec![b'x'; 10 * 1024 * 1024 + 1]).unwrap();
        assert!(
            read_backup_file(bigf.to_string_lossy().into_owned())
                .unwrap_err()
                .contains("too large")
        );
        assert!(
            read_backup_file(guard.path.join("nope.json").to_string_lossy().into_owned()).is_err()
        );
        // Oversize via sparse set_len (fast, no 10MB write): rejected.
        let sparse = guard.path.join("sparse.json");
        fs::write(&sparse, b"x").unwrap();
        {
            let f = OpenOptions::new().write(true).open(&sparse).unwrap();
            f.set_len(10 * 1024 * 1024 + 1).unwrap();
        }
        assert!(
            read_backup_file(sparse.to_string_lossy().into_owned())
                .unwrap_err()
                .contains("too large")
        );
    }
    #[test]
    fn backup_filename_collision_suffixes() {
        let guard = TempDirGuard::new("backup-collision");
        let fixed = 1_700_000_000_000_i64;
        let first = backup_filename(fixed);
        fs::write(guard.path.join(&first), "original").unwrap();
        let got = write_backup_file_inner(
            &guard.path.to_string_lossy(),
            "new-content",
            fixed,
            false,
            None,
        )
        .unwrap();
        assert_ne!(got, first);
        assert!(got.ends_with("-2.json"), "{got}");
        assert_eq!(
            fs::read_to_string(guard.path.join(&first)).unwrap(),
            "original",
            "pre-existing file must be untouched"
        );
        assert_eq!(
            fs::read_to_string(guard.path.join(&got)).unwrap(),
            "new-content"
        );
        let got3 =
            write_backup_file_inner(&guard.path.to_string_lossy(), "third", fixed, false, None)
                .unwrap();
        assert!(got3.ends_with("-3.json"), "{got3}");
    }

    #[test]
    fn write_backup_keep_count_prunes_oldest_keeps_newest_and_just_written() {
        let guard = TempDirGuard::new("backup-keep");
        let base = 1_700_000_000_000_i64;
        let mut names = Vec::new();
        for i in 0..4 {
            names.push(
                write_backup_file_inner(
                    &guard.path.to_string_lossy(),
                    "c",
                    base + i * 1000,
                    false,
                    Some(2),
                )
                .unwrap(),
            );
        }
        let mut remaining: Vec<String> = fs::read_dir(&guard.path)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("streambert-backup-"))
            .collect();
        remaining.sort();
        assert_eq!(remaining.len(), 2, "{remaining:?}");
        assert!(remaining.contains(&names[3]), "{remaining:?}");
        assert!(remaining.contains(&names[2]), "{remaining:?}");
    }

    #[test]
    fn write_backup_prune_keeps_newest_by_mtime_not_name() {
        let guard = TempDirGuard::new("backup-prune-order");
        let base = 1_700_000_000_000_i64;
        // Future-named preexisting file (name sorts newest, mtime older).
        let future = guard.path.join("streambert-backup-99990101-000000.json");
        fs::write(&future, "future").unwrap();
        // Two writes in the same second: base and -2 suffix.
        let first =
            write_backup_file_inner(&guard.path.to_string_lossy(), "a", base, false, None).unwrap();
        let second =
            write_backup_file_inner(&guard.path.to_string_lossy(), "b", base, false, None).unwrap();
        assert!(second.ends_with("-2.json"), "{second}");
        // Third write at a later second with keep=2: by mtime the two
        // newest are the just-written file and second (-2 suffix);
        // the future-named older-mtime file and first are pruned.
        let third = write_backup_file_inner(
            &guard.path.to_string_lossy(),
            "c",
            base + 5000,
            false,
            Some(2),
        )
        .unwrap();
        assert!(guard.path.join(&third).is_file(), "just-written kept");
        assert!(
            guard.path.join(&second).is_file(),
            "-2 suffix kept by mtime+name order"
        );
        assert!(
            !guard.path.join(&first).exists(),
            "oldest same-second file pruned"
        );
        assert!(!future.exists(), "future-named but older-mtime file pruned");
    }

    #[test]
    fn write_backup_keep_count_none_keeps_all() {
        let guard = TempDirGuard::new("backup-keepnone");
        let fixed = 1_700_000_000_000_i64;
        let a = write_backup_file_inner(&guard.path.to_string_lossy(), "a", fixed, false, None)
            .unwrap();
        let b = write_backup_file_inner(&guard.path.to_string_lossy(), "b", fixed, false, None)
            .unwrap();
        assert_ne!(a, b);
        assert!(guard.path.join(&a).is_file());
        assert!(guard.path.join(&b).is_file());
    }

    #[test]
    fn clear_watch_data_at_clears_and_recreates() {
        let guard = TempDirGuard::new("clear-watch");
        let cache = guard.path.join("cache");
        fs::create_dir_all(cache.join("nested")).unwrap();
        fs::write(cache.join("nested").join("f.txt"), "x").unwrap();
        clear_watch_data_at(&cache).unwrap();
        assert!(cache.is_dir());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
    }
    #[test]
    fn backup_allocation_fallback_copy_path() {
        // Exercises the create_new copy fallback branch (forced) on a
        // hard-link-capable tmpdir: same collision suffixing, original
        // file untouched, content lands in the claimed -2 file.
        let guard = TempDirGuard::new("backup-fallback");
        let fixed = 1_700_000_000_000_i64;
        let first = backup_filename(fixed);
        fs::write(guard.path.join(&first), "original").unwrap();
        let got = write_backup_file_inner(
            &guard.path.to_string_lossy(),
            "fallback-content",
            fixed,
            true,
            None,
        )
        .unwrap();
        assert!(got.ends_with("-2.json"), "{got}");
        assert_eq!(
            fs::read_to_string(guard.path.join(&first)).unwrap(),
            "original"
        );
        assert_eq!(
            fs::read_to_string(guard.path.join(&got)).unwrap(),
            "fallback-content"
        );
    }

    #[test]
    fn legacy_dir_resolution_per_os() {
        use std::collections::HashMap;
        let resolve = |os: LegacyOs, pairs: &[(&str, &str)]| {
            let map: HashMap<String, String> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let get = |k: &str| map.get(k).cloned();
            legacy_user_data_dir_for(os, &get)
        };
        assert_eq!(
            resolve(
                LegacyOs::Linux,
                &[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")]
            ),
            Some(PathBuf::from("/xdg/streambert")),
            "XDG wins on Linux"
        );
        assert_eq!(
            resolve(LegacyOs::Linux, &[("HOME", "/home/u")]),
            Some(PathBuf::from("/home/u/.config/streambert"))
        );
        assert_eq!(resolve(LegacyOs::Linux, &[]), None);
        assert_eq!(
            resolve(
                LegacyOs::Macos,
                &[("HOME", "/Users/u"), ("XDG_CONFIG_HOME", "/xdg")]
            ),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/streambert"
            )),
            "macOS ignores XDG"
        );
        assert_eq!(resolve(LegacyOs::Macos, &[]), None);
        let win = resolve(
            LegacyOs::Windows,
            &[
                ("APPDATA", r"C:\Users\u\AppData\Roaming"),
                ("HOME", r"C:\Users\u"),
            ],
        )
        .expect("APPDATA present");
        assert!(win.to_string_lossy().ends_with("streambert"), "{win:?}");
        assert_eq!(
            resolve(LegacyOs::Windows, &[("HOME", "/home/u")]),
            Some(PathBuf::from("/home/u/AppData/Roaming/streambert")),
            "Windows HOME fallback"
        );
        assert_eq!(resolve(LegacyOs::Windows, &[]), None);
    }

    #[test]
    fn check_legacy_at_counts_found_and_corrupt() {
        let guard = TempDirGuard::new("legacy-check");
        assert_eq!(
            check_legacy_at(Some(&guard.path)),
            LegacyDataCheck {
                downloads_found: false,
                secure_store_found: false,
                blockstats_found: false,
                downloads_count: 0
            }
        );
        assert_eq!(
            check_legacy_at(None),
            LegacyDataCheck {
                downloads_found: false,
                secure_store_found: false,
                blockstats_found: false,
                downloads_count: 0
            }
        );
        fs::write(
            guard.path.join("downloads.json"),
            r#"[{"id":"a","status":"completed","startedAt":1},{"id":"b","status":"completed","startedAt":2},{"id":42}]"#,
        )
        .unwrap();
        fs::write(guard.path.join("secure-store.json"), "{}").unwrap();
        let found = check_legacy_at(Some(&guard.path));
        assert!(found.downloads_found && found.secure_store_found);
        assert_eq!(
            found.downloads_count, 2,
            "good entries only, bad entry excluded"
        );
        fs::write(guard.path.join("downloads.json"), "{corrupt").unwrap();
        let corrupt = check_legacy_at(Some(&guard.path));
        assert!(corrupt.downloads_found, "file present even when corrupt");
        assert_eq!(corrupt.downloads_count, 0);
    }

    #[test]
    fn check_legacy_at_blockstats_only() {
        let guard = TempDirGuard::new("legacy-check-blockstats-only");
        fs::write(guard.path.join("blockStats.json"), "{}").unwrap();
        let found = check_legacy_at(Some(&guard.path));
        assert_eq!(
            found,
            LegacyDataCheck {
                downloads_found: false,
                secure_store_found: false,
                blockstats_found: true,
                downloads_count: 0
            }
        );
        assert_eq!(
            serde_json::to_value(&found).unwrap()["blockstatsFound"],
            serde_json::json!(true),
            "camelCase serialization carries blockstatsFound"
        );
    }

    fn legacy_entry(
        id: &str,
        tmdb: i64,
        ep: i64,
        started: i64,
        completed: Option<i64>,
    ) -> crate::commands::downloads::DownloadEntry {
        let mut v = serde_json::json!({
            "id": id, "status": "completed", "startedAt": started,
            "tmdbId": tmdb, "mediaType": "tv", "season": 1, "episode": ep
        });
        if let Some(c) = completed {
            v["completedAt"] = serde_json::json!(c);
        }
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn import_downloads_merge_newest_wins_and_adds_new() {
        let guard = TempDirGuard::new("legacy-merge");
        let existing = vec![
            legacy_entry("cur-ep1", 550, 1, 100, None),
            legacy_entry("cur-ep2", 550, 2, 100, None),
        ];
        let legacy_text = serde_json::json!([
            {"id":"leg-ep1-old","status":"completed","startedAt":50,"tmdbId":550,"mediaType":"tv","season":1,"episode":1},
            {"id":"leg-ep2-new","status":"completed","startedAt":200,"tmdbId":550,"mediaType":"tv","season":1,"episode":2},
            {"id":"leg-ep3-new","status":"completed","startedAt":300,"tmdbId":550,"mediaType":"tv","season":1,"episode":3},
            {"id":"leg-ep3-dup","status":"completed","startedAt":250,"tmdbId":550,"mediaType":"tv","season":1,"episode":3},
            {"id":42}
        ])
        .to_string();
        fs::write(guard.path.join("downloads.json"), &legacy_text).unwrap();
        let (merged, imported, skipped) = import_downloads_at(&guard.path, existing);
        assert_eq!(imported, 2, "ep2 replaced (newer) + ep3 added");
        assert_eq!(
            skipped, 3,
            "ep1 existing-wins + ep3 intra-legacy loser + 1 unparseable"
        );
        let ids: Vec<&str> = merged.iter().map(|e| e.id.as_str()).collect();
        assert!(ids.contains(&"cur-ep1"), "existing wins ep1: {ids:?}");
        assert!(
            ids.contains(&"leg-ep2-new"),
            "newer legacy wins ep2: {ids:?}"
        );
        assert!(ids.contains(&"leg-ep3-new"), "newest ep3 kept: {ids:?}");
        assert_eq!(merged.len(), 3);
        assert_eq!(
            fs::read_to_string(guard.path.join("downloads.json")).unwrap(),
            legacy_text
        );
    }

    #[test]
    fn import_downloads_corrupt_legacy_is_zero_noop() {
        let guard = TempDirGuard::new("legacy-corrupt");
        fs::write(guard.path.join("downloads.json"), "not json at all").unwrap();
        let existing = vec![legacy_entry("cur", 1, 1, 10, Some(20))];
        let (merged, imported, skipped) = import_downloads_at(&guard.path, existing);
        assert_eq!((imported, skipped), (0, 0));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "cur");
        let missing = TempDirGuard::new("legacy-missing");
        let (merged2, imported2, skipped2) =
            import_downloads_at(&missing.path, vec![legacy_entry("cur", 1, 1, 10, None)]);
        assert_eq!((imported2, skipped2, merged2.len()), (0, 0, 1));
    }

    #[test]
    fn classify_secret_value_readable_vs_opaque() {
        assert_eq!(
            classify_legacy_secret_value(&STANDARD.encode("tok-123")),
            LegacySecretValue::Readable("tok-123".to_string())
        );
        let opaque = STANDARD.encode([0x76u8, 0x31, 0x30, 0x00, 0xff, 0x10, 0x80, 0x42]);
        assert_eq!(
            classify_legacy_secret_value(&opaque),
            LegacySecretValue::Opaque
        );
        assert_eq!(
            classify_legacy_secret_value("!!!not-base64!!!"),
            LegacySecretValue::Opaque
        );
        assert_eq!(classify_legacy_secret_value(""), LegacySecretValue::Empty);
        assert_eq!(classify_legacy_secret_value("  "), LegacySecretValue::Empty);
        assert_eq!(
            classify_legacy_secret_value(&STANDARD.encode("has space")),
            LegacySecretValue::Opaque
        );
        assert_eq!(
            classify_legacy_secret_value(&STANDARD.encode("tab\tsep")),
            LegacySecretValue::Opaque
        );
    }

    #[test]
    fn plan_secret_import_allowlist_precedence_and_manual_token() {
        let opaque = STANDARD.encode([0x76u8, 0x31, 0x30, 0x00, 0xff, 0x10]);
        let store = serde_json::json!({
            "tmdbToken": STANDARD.encode("store-token"),
            "wyzieKey": opaque,
            "subdlKey": STANDARD.encode("subdl-1"),
            "otherKey": STANDARD.encode("ignored-value")
        })
        .to_string();
        let migration = r#"{"tmdbToken":"mig-token"}"#.to_string();
        let plan = plan_secret_import(Some(&store), Some(&migration));
        assert_eq!(
            plan.to_import,
            vec![
                ("tmdbToken".to_string(), "mig-token".to_string()),
                ("subdlKey".to_string(), "subdl-1".to_string())
            ],
            "migration plaintext wins; allowlist only; opaque wyzie skipped"
        );
        assert!(!plan.needs_manual_token);

        let plan2 = plan_secret_import(Some(&store), None);
        assert_eq!(
            plan2.to_import[0],
            ("tmdbToken".to_string(), "store-token".to_string())
        );
        assert!(!plan2.needs_manual_token);

        let opaque_store =
            serde_json::json!({"tmdbToken": STANDARD.encode([0x76u8, 0x31, 0x30, 0x00, 0xff])})
                .to_string();
        let plan3 = plan_secret_import(Some(&opaque_store), None);
        assert!(plan3.to_import.is_empty());
        assert!(
            plan3.needs_manual_token,
            "opaque tmdbToken needs manual re-entry"
        );

        let empty_plan = plan_secret_import(None, None);
        assert!(empty_plan.to_import.is_empty() && !empty_plan.needs_manual_token);
        let corrupt_plan = plan_secret_import(Some("{corrupt"), Some("{corrupt"));
        assert!(corrupt_plan.to_import.is_empty() && !corrupt_plan.needs_manual_token);
    }

    #[test]
    fn copy_blockstats_only_when_destination_absent() {
        let legacy = TempDirGuard::new("legacy-blockstats");
        let dest = TempDirGuard::new("legacy-blockstats-dest");
        fs::write(legacy.path.join("blockStats.json"), "{\"total\":7}").unwrap();
        assert!(copy_blockstats_at(&legacy.path, &dest.path), "first copy lands");
        assert_eq!(
            fs::read_to_string(dest.path.join("blockStats.json")).unwrap(),
            "{\"total\":7}"
        );
        fs::write(dest.path.join("blockStats.json"), "current").unwrap();
        fs::write(legacy.path.join("blockStats.json"), "changed").unwrap();
        assert!(!copy_blockstats_at(&legacy.path, &dest.path), "no-copy path leaves store untouched");
        assert_eq!(
            fs::read_to_string(dest.path.join("blockStats.json")).unwrap(),
            "current",
            "existing destination must not be overwritten"
        );
    }

    #[test]
    fn import_snapshot_loads_from_legacy_source_not_destination() {
        let legacy = TempDirGuard::new("legacy-blockstats-src");
        let dest = TempDirGuard::new("legacy-blockstats-src-dest");
        fs::write(
            legacy.path.join("blockStats.json"),
            "{\"total\":7,\"domains\":{\"a.example.com\":7}}",
        )
        .unwrap();
        // Pre-existing destination with DIFFERENT content: no copy lands,
        // and the merge snapshot must come from the legacy source.
        fs::write(
            dest.path.join("blockStats.json"),
            "{\"total\":99,\"domains\":{\"other.example.com\":99}}",
        )
        .unwrap();
        assert!(!copy_blockstats_at(&legacy.path, &dest.path));
        let snap = load_import_source_snapshot(&legacy.path);
        assert_eq!(snap.total, 7);
        assert_eq!(snap.domains.get("a.example.com"), Some(&7));
        // Copy-landed then destination overwritten (simulated worker
        // flush): source load still yields the legacy values.
        let dest2 = TempDirGuard::new("legacy-blockstats-src-dest2");
        assert!(copy_blockstats_at(&legacy.path, &dest2.path));
        fs::write(dest2.path.join("blockStats.json"), "{\"total\":99}").unwrap();
        let snap = load_import_source_snapshot(&legacy.path);
        assert_eq!(snap.total, 7);
    }

    #[test]
    fn import_downloads_equal_timestamp_existing_wins() {
        let guard = TempDirGuard::new("legacy-tie");
        fs::write(
            guard.path.join("downloads.json"),
            r#"[{"id":"leg","status":"completed","startedAt":1,"completedAt":100,"tmdbId":550,"mediaType":"tv","season":1,"episode":1}]"#,
        )
        .unwrap();
        let existing = vec![legacy_entry("cur", 550, 1, 1, Some(100))];
        let (merged, imported, skipped) = import_downloads_at(&guard.path, existing);
        assert_eq!((imported, skipped), (0, 1));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "cur");
    }

    #[test]
    fn import_into_state_preserves_additions_and_is_idempotent() {
        let legacy = TempDirGuard::new("legacy-state");
        let store = TempDirGuard::new("legacy-state-store");
        fs::write(
            legacy.path.join("downloads.json"),
            r#"[{"id":"leg","status":"completed","startedAt":50,"tmdbId":9,"mediaType":"tv","season":1,"episode":1}]"#,
        )
        .unwrap();
        let state = crate::commands::downloads::DownloadsState::new();
        {
            let mut inner = crate::commands::downloads::lock_inner(&state.inner);
            inner.downloads = vec![legacy_entry("cur", 9, 2, 10, None)];
        }
        {
            let mut inner = crate::commands::downloads::lock_inner(&state.inner);
            inner.downloads.push(legacy_entry("mid", 9, 3, 20, None));
        }
        let path = store.path.join("downloads.json");
        let (imported, skipped) = import_downloads_into_state(&legacy.path, &state, Some(&path));
        assert_eq!((imported, skipped), (1, 0));
        let ids: Vec<String> = crate::commands::downloads::lock_inner(&state.inner)
            .downloads
            .iter()
            .map(|e| e.id.clone())
            .collect();
        assert!(
            ids.contains(&"cur".to_string())
                && ids.contains(&"mid".to_string())
                && ids.contains(&"leg".to_string()),
            "{ids:?}"
        );
        let saved = crate::commands::downloads::load_store(&path);
        assert_eq!(saved.len(), 3, "merged store persisted atomically");
        let (imported2, _) = import_downloads_into_state(&legacy.path, &state, Some(&path));
        assert_eq!(
            imported2, 0,
            "second run imports nothing (ties keep existing)"
        );
    }

    #[test]
    fn pending_import_skips_present_and_manual_token_recompute() {
        let plan = SecretImportPlan {
            to_import: vec![
                ("tmdbToken".to_string(), "v1".to_string()),
                ("wyzieKey".to_string(), "v2".to_string()),
            ],
            needs_manual_token: true,
        };
        let pending = pending_secret_import(&plan, &|k: &str| k == "tmdbToken");
        assert_eq!(pending, vec![("wyzieKey".to_string(), "v2".to_string())]);
        assert!(pending_secret_import(&plan, &|_| false).len() == 2);
        assert!(resolve_needs_manual_token(&plan, false));
        assert!(
            !resolve_needs_manual_token(&plan, true),
            "present token clears manual need"
        );
        assert!(!resolve_needs_manual_token(
            &SecretImportPlan::default(),
            false
        ));
    }

    #[test]
    fn secret_debug_output_is_redacted() {
        let secret = "do-not-print-this-value";
        let classified = classify_legacy_secret_value(&STANDARD.encode(secret));
        let dbg = format!("{classified:?}");
        assert!(!dbg.contains(secret), "readable secret leaked: {dbg}");
        assert!(dbg.contains("Readable"));
        let plan = SecretImportPlan {
            to_import: vec![("tmdbToken".to_string(), secret.to_string())],
            needs_manual_token: true,
        };
        let dbg = format!("{plan:?}");
        assert!(!dbg.contains(secret), "plan secret leaked: {dbg}");
        assert!(
            dbg.contains("tmdbToken"),
            "key names are safe to print: {dbg}"
        );
    }

    #[test]
    fn backup_name_sort_key_suffix_tiebreak() {
        let (ts0, s0) = backup_name_sort_key("streambert-backup-20231114-221320.json");
        let (ts2, s2) = backup_name_sort_key("streambert-backup-20231114-221320-2.json");
        let (ts10, s10) = backup_name_sort_key("streambert-backup-20231114-221320-10.json");
        assert_eq!((ts0.as_str(), s0), ("20231114-221320", 1));
        assert_eq!((ts2.as_str(), s2), ("20231114-221320", 2));
        assert_eq!(s10, 10);
        assert_eq!(ts10, ts0);
        assert!(
            s2 > s0 && s10 > s2,
            "suffixed files are newer than the base at the same second"
        );
        let (ts_old, _) = backup_name_sort_key("streambert-backup-20231113-235959.json");
        assert!(ts0 > ts_old, "timestamp segment orders across seconds");
    }

    #[test]
    fn prune_keeps_suffixed_newest_same_second() {
        let guard = TempDirGuard::new("backup-prune-suffix");
        let base = "streambert-backup-20231114-221320.json";
        let two = "streambert-backup-20231114-221320-2.json";
        let three = "streambert-backup-20231114-221320-3.json";
        for n in [base, two, three] {
            fs::write(guard.path.join(n), "x").unwrap();
        }
        prune_backups(&guard.path, three, 2);
        assert!(
            guard.path.join(two).is_file(),
            "-2 kept over same-second base"
        );
        assert!(guard.path.join(three).is_file(), "just-written -3 kept");
        assert!(
            !guard.path.join(base).exists(),
            "unsuffixed base (suffix 1) pruned before same-second -2"
        );
    }
}
