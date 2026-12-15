//! Auto-updater backend — port of upstream `src/ipc/player.js` updater
//! sections (TRUSTED_UPDATE_SOURCES :21-54, detect-update-format :505,
//! download-and-install-update :517, cancel-update :776,
//! fetch-release-image :852) driven by the frontend checker in
//! `src/utils/updates.js` (which stays frontend; only the canonical
//! asset URL/format it produces crosses this boundary).
//!
//! Download/install semantics mirror upstream per format, including the
//! launcher chains and `app.exit(0)`/relaunch handoffs. Two documented
//! deviations: `dmg_arm64` maps to `.dmg` + the hdiutil branch (upstream's
//! ext ternary fell through to `.AppImage` and no install branch existed,
//! so it silently no-opped after download), and the AppImage swap script
//! shell-escapes interpolated paths (upstream interpolates raw).

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

// ── Trusted update sources (upstream-sourced table, rebranded to own repo) ──

struct TrustedSource {
    #[allow(dead_code)] // read by tests; kept for source-table parity with upstream
    id: &'static str,
    origin: &'static str,
    path_prefix: &'static str,
    redirect_hosts: &'static [&'static str],
}

const TRUSTED_UPDATE_SOURCES: [TrustedSource; 2] = [
    TrustedSource {
        id: "github",
        origin: "https://github.com",
        path_prefix: "/Michael-Obele/streambert-tauri/releases/download/",
        redirect_hosts: &[
            "github.com",
            "objects.githubusercontent.com",
            "release-assets.githubusercontent.com",
        ],
    },
    // Codeberg attachment URLs (/attachments/<uuid>) are owner-independent,
    // so this entry is unchanged. The frontend checker must point at the
    // same owner/slug Codeberg repo (Michael-Obele/streambert-tauri) that
    // serves those attachments; only the attachments prefix is trusted here.
    TrustedSource {
        id: "codeberg",
        origin: "https://codeberg.org",
        path_prefix: "/attachments/",
        redirect_hosts: &["codeberg.org"],
    },
];

fn find_trusted_update_source(url: &str) -> Option<&'static TrustedSource> {
    let parsed = reqwest::Url::parse(url).ok()?;
    TRUSTED_UPDATE_SOURCES.iter().find(|s| {
        parsed.origin().ascii_serialization() == s.origin
            && parsed.path().starts_with(s.path_prefix)
    })
}

fn redirect_host_allowed(source: &TrustedSource, url: &str) -> bool {
    // Every hop must stay https (no downgrade redirect) AND land on an
    // allowlisted host for this source. The initial URL is already
    // https-validated by the trusted-origin check.
    match reqwest::Url::parse(url) {
        Ok(parsed) => {
            parsed.scheme() == "https"
                && parsed
                    .host_str()
                    .map(|h| source.redirect_hosts.contains(&h))
                    .unwrap_or(false)
        }
        Err(_) => false,
    }
}

const ALLOWED_UPDATE_FORMATS: [&str; 7] =
    ["exe", "deb", "pacman", "dmg", "dmg_arm64", "appimage", "rpm"];
const MAX_REDIRECTS: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgress {
    pub percent: u64,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DownloadUpdateArgs {
    pub url: String,
    pub format: String,
}

pub struct UpdateState {
    pub cancel: Arc<AtomicBool>,
}

impl UpdateState {
    pub fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

// ── Pure helpers ─────────────────────────────────────────────────────────────

fn detect_format_pure(
    platform: &str,
    appimage_env: bool,
    pacman_found: bool,
    rpm_found: bool,
) -> &'static str {
    match platform {
        "windows" => "exe",
        "macos" => "dmg",
        "linux" => {
            if appimage_env {
                "appimage"
            } else if pacman_found {
                "pacman"
            } else if rpm_found {
                "rpm"
            } else {
                "deb"
            }
        }
        _ => "",
    }
}

fn found_in_path(name: &str) -> bool {
    let path_var = match std::env::var_os("PATH") {
        Some(v) => v,
        None => return false,
    };
    let sep = if cfg!(windows) { ';' } else { ':' };
    for dir in path_var.to_string_lossy().split(sep) {
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(name);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if !meta.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return true;
        }
    }
    false
}

fn progress_percent(downloaded: u64, total: u64) -> u64 {
    if total > 0 {
        ((downloaded as f64 / total as f64) * 100.0).round() as u64
    } else {
        0
    }
}

fn progress_label(downloaded: u64, total: u64) -> String {
    let mb = downloaded as f64 / 1e6;
    let total_mb = if total > 0 {
        format!("/ {:.1} MB", total as f64 / 1e6)
    } else {
        String::new()
    };
    format!("Downloading… {mb:.1} MB {total_mb}")
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn emit_update_progress(app: &AppHandle, percent: u64, label: &str) {
    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            percent,
            label: label.to_string(),
        },
    );
}

// ── detect-update-format ─────────────────────────────────────────────────────

#[tauri::command]
pub fn detect_update_format(_app: AppHandle) -> String {
    // Upstream decides by platform + $APPIMAGE + `which pacman` only; the
    // AppHandle/bundle context does not participate. The `rpm` probe is
    // added (Task 26b) so Fedora-class systems select the .rpm asset
    // instead of falling through to .deb; precedence after pacman.
    let appimage_env = std::env::var_os("APPIMAGE")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let pacman_found = found_in_path("pacman");
    let rpm_found = found_in_path("rpm");
    detect_format_pure(std::env::consts::OS, appimage_env, pacman_found, rpm_found).to_string()
}

// ── download-and-install-update ──────────────────────────────────────────────

fn download_update_file(
    app: &AppHandle,
    cancel: &AtomicBool,
    source: &TrustedSource,
    initial: &reqwest::Url,
    dest: &Path,
    mut file: std::fs::File,
) -> Result<(), String> {
    let _ = dest;
    // Timeouts: connect 20s + generous 1800s total bound for large
    // installers. reqwest blocking (0.13) exposes no read_timeout builder
    // (verified in vendored source: async ClientBuilder has it, the
    // blocking wrapper does not), so a stalled read is bounded by the
    // total deadline; cancel remains chunk-granular (polled per chunk).
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(1800))
        .build()
        .map_err(|e| e.to_string())?;
    let mut current = initial.clone();
    let mut redirects = 0usize;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Cancelled".to_string());
        }
        let mut response = client
            .get(current.clone())
            .header("User-Agent", "Streambert-AutoUpdater")
            .header("Accept", "application/octet-stream")
            .send()
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if status.is_redirection() {
            if let Some(loc) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
            {
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    return Err("Too many redirects".to_string());
                }
                let next = current
                    .join(&loc)
                    .map_err(|_| "Invalid redirect URL".to_string())?;
                if !redirect_host_allowed(source, next.as_str()) {
                    let host = next.host_str().unwrap_or("").to_string();
                    return Err(format!("Untrusted redirect host: {host}"));
                }
                current = next;
                continue;
            }
        }
        if status != reqwest::StatusCode::OK {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let total = response.content_length().unwrap_or(0);
        // `file` is the O_EXCL-created handle from the caller; it is the
        // written handle, never reopened by path.
        let mut downloaded: u64 = 0;
        let mut buf = [0u8; 65536];
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("Cancelled".to_string());
            }
            match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    downloaded += n as u64;
                    file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                    emit_update_progress(
                        app,
                        progress_percent(downloaded, total),
                        &progress_label(downloaded, total),
                    );
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        return Ok(());
    }
}

fn chmod_unix(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

fn spawn_detached(bin: &str, args: &[&str]) -> std::io::Result<()> {
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

fn spawn_error_result(context: &str, e: &std::io::Error) -> UpdateResult {
    UpdateResult {
        ok: false,
        error: Some(format!("{context}: {e}")),
    }
}

fn run_sync_inherit(bin: &str, args: &[&str]) -> bool {
    Command::new(bin)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn shell_escape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn update_format_ext(format: &str) -> &'static str {
    match format {
        "exe" => ".exe",
        "deb" => ".deb",
        "pacman" => ".pacman",
        "rpm" => ".rpm",
        "dmg" | "dmg_arm64" => ".dmg",
        _ => ".AppImage",
    }
}

fn package_install_launchers(format: &str, dest: &str) -> Vec<(String, Vec<String>)> {
    let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<String>>();
    match format {
        "pacman" => vec![
            ("pkexec".to_string(), s(&["pacman", "-U", "--noconfirm", dest])),
            ("pamac-installer".to_string(), s(&[dest])),
        ],
        "rpm" => vec![("pkexec".to_string(), s(&["rpm", "-U", dest]))],
        "deb" => vec![
            ("pkexec".to_string(), s(&["dpkg", "-i", dest])),
            ("pkexec".to_string(), s(&["apt", "install", "-y", dest])),
            ("gdebi-gtk".to_string(), s(&[dest])),
            ("pkexec".to_string(), s(&["gdebi", "-n", dest])),
        ],
        _ => Vec::new(),
    }
}

fn download_and_install_blocking(
    app: &AppHandle,
    cancel: &Arc<AtomicBool>,
    url: &str,
    format: &str,
) -> UpdateResult {
    let err = |msg: &str| UpdateResult {
        ok: false,
        error: Some(msg.to_string()),
    };
    if !ALLOWED_UPDATE_FORMATS.contains(&format) {
        return err("Invalid format");
    }
    let parsed = match reqwest::Url::parse(url) {
        Ok(p) => p,
        Err(_) => return err("Invalid URL"),
    };
    let Some(source) = find_trusted_update_source(url) else {
        return err("Unauthorized update source");
    };

    cancel.store(false, Ordering::SeqCst);
    if cancel.load(Ordering::SeqCst) {
        return err("Cancelled");
    }

    // Upstream ext ternary sends dmg_arm64 through the .AppImage default;
    // deviation: dmg_arm64 uses .dmg and the hdiutil branch below (see
    // module docs).
    let ext = update_format_ext(format);
    // O_EXCL uuid temp via the shared subtitles helper: never truncate a
    // pre-planted predictable path in the shared tmpdir. The returned
    // handle is the written handle.
    let Some((dest, dest_file)) =
        super::subtitles::create_unique_temp_with_ext("streambert-update", ext)
    else {
        return err("Failed to create update file");
    };

    if let Err(e) = download_update_file(app, cancel, source, &parsed, &dest, dest_file) {
        return UpdateResult {
            ok: false,
            error: Some(e),
        };
    }
    if cancel.load(Ordering::SeqCst) {
        return err("Cancelled");
    }

    emit_update_progress(app, 100, "Installing…");
    let dest_str = dest.to_string_lossy().into_owned();

    match format {
        "appimage" => {
            chmod_unix(&dest, 0o755);
            let appimage_env = std::env::var_os("APPIMAGE")
                .map(|v| v.to_string_lossy().into_owned())
                .filter(|v| !v.is_empty());
            if let Some(target) = appimage_env {
                let script_path = std::env::temp_dir().join("streambert-update.sh");
                let pid = std::process::id();
                let nl = (10u8 as char).to_string();
                let content = [
                    "#!/bin/sh".to_string(),
                    format!("while kill -0 {pid} 2>/dev/null; do sleep 0.2; done"),
                    format!(
                        "mv -f \"{}\" \"{}\"",
                        shell_escape_double_quoted(&dest_str),
                        shell_escape_double_quoted(&target)
                    ),
                    format!("chmod +x \"{}\"", shell_escape_double_quoted(&target)),
                    format!("\"{}\" &", shell_escape_double_quoted(&target)),
                ]
                .join(&nl)
                    + &nl;
                // Upstream propagates script-write failures as
                // {ok:false,error} and does not exit; mirror that (only
                // exit after the handoff spawn below).
                if let Err(e) = std::fs::write(&script_path, content) {
                    return UpdateResult {
                        ok: false,
                        error: Some(format!("failed to write update script: {e}")),
                    };
                }
                chmod_unix(&script_path, 0o755);
                if let Err(e) = spawn_detached("sh", &[script_path.to_string_lossy().as_ref()]) {
                    return spawn_error_result("failed to start update script", &e);
                }
            } else if let Err(e) = spawn_detached(&dest_str, &[]) {
                return spawn_error_result("failed to start updated AppImage", &e);
            }
            // No secret-migration file needed: Tauri secrets live in the OS
            // keyring and survive an AppImage swap (upstream's plaintext
            // migration file was for Electron safeStorage ciphertext).
            app.exit(0);
        }
        "pacman" | "deb" | "rpm" => {
            std::thread::sleep(std::time::Duration::from_millis(150));
            chmod_unix(&dest, 0o644);
            let launchers = package_install_launchers(format, &dest_str);
            let mut launched = false;
            for (bin, args) in &launchers {
                let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
                if found_in_path(bin) && run_sync_inherit(bin, &arg_refs) {
                    launched = true;
                    break;
                }
            }
            if launched {
                app.restart();
            } else {
                let _ = app.opener().open_path(dest_str.clone(), None::<&str>);
            }
        }
        "exe" => {
            if let Err(e) = spawn_detached(&dest_str, &[]) {
                return spawn_error_result("failed to start installer", &e);
            }
            app.exit(0);
        }
        "dmg" | "dmg_arm64" => {
            // Genuinely fire-and-forget: upstream spawns hdiutil detached
            // and returns ok regardless; a mount failure surfaces to the
            // user via Finder manually opening the .dmg. Spawn errors are
            // deliberately not propagated into the {ok:false} shape here.
            let _ = spawn_detached("hdiutil", &["attach", &dest_str]);
        }
        _ => {}
    }

    UpdateResult {
        ok: true,
        error: None,
    }
}

#[tauri::command]
pub async fn download_and_install_update(
    app: AppHandle,
    args: DownloadUpdateArgs,
) -> Result<UpdateResult, String> {
    // Async commands cannot borrow State; fetch the managed state by clone.
    let cancel = app.state::<UpdateState>().cancel.clone();
    let url = args.url;
    let format = args.format;
    Ok(
        match tauri::async_runtime::spawn_blocking(move || {
            download_and_install_blocking(&app, &cancel, &url, &format)
        })
        .await
        {
            Ok(result) => result,
            Err(e) => UpdateResult {
                ok: false,
                error: Some(e.to_string()),
            },
        },
    )
}

pub(crate) fn request_update_cancel(state: &UpdateState) {
    state.cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub fn cancel_update(state: State<'_, UpdateState>) {
    request_update_cancel(&state);
}

// ── fetch-release-image ──────────────────────────────────────────────────────

const ALLOWED_IMAGE_HOSTS: [&str; 5] = [
    "codeberg.org",
    "github.com",
    "user-images.githubusercontent.com",
    "private-user-images.githubusercontent.com",
    "objects.githubusercontent.com",
];
const IMAGE_SIZE_LIMIT: usize = 10 * 1024 * 1024;

fn validate_image_url(url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "invalid URL".to_string())?;
    if parsed.scheme() != "https" {
        return Err("only https image URLs are allowed".to_string());
    }
    let host = parsed.host_str().unwrap_or("");
    if !ALLOWED_IMAGE_HOSTS.contains(&host) {
        return Err("untrusted image host".to_string());
    }
    Ok(parsed)
}

fn fetch_release_image_blocking(url: &str) -> Result<String, String> {
    let mut current = validate_image_url(url)?;
    // Connect 20s + total 60s (see download_update_file for why the
    // total deadline is the stall bound: no blocking read_timeout).
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let mut redirects = 0usize;
    loop {
        let mut response = client
            .get(current.clone())
            .header("User-Agent", "Streambert-ReleaseNotes")
            .send()
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if status.is_redirection() {
            // Upstream allows one redirect (depth > 1 resolves null).
            if redirects >= 1 {
                return Err("too many redirects".to_string());
            }
            let loc = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "missing redirect location".to_string())?
                .to_string();
            let next = current
                .join(&loc)
                .map_err(|_| "invalid redirect URL".to_string())?;
            current = validate_image_url(next.as_str())?;
            redirects += 1;
            continue;
        }
        if status != reqwest::StatusCode::OK {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !content_type.starts_with("image/") {
            return Err("not an image".to_string());
        }
        let mut data: Vec<u8> = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if data.len() + n > IMAGE_SIZE_LIMIT {
                        return Err("image too large".to_string());
                    }
                    data.extend_from_slice(&buf[..n]);
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        return Ok(format!(
            "data:{content_type};base64,{}",
            base64_encode(&data)
        ));
    }
}

#[tauri::command]
pub async fn fetch_release_image(url: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || fetch_release_image_blocking(&url))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_github_and_codeberg_ok() {
        let gh = find_trusted_update_source(
            "https://github.com/Michael-Obele/streambert-tauri/releases/download/v0.2.0/streambert-tauri_0.2.0_amd64.deb",
        )
        .expect("github trusted");
        assert_eq!(gh.id, "github");
        let cb = find_trusted_update_source("https://codeberg.org/attachments/3fa9c1-uuid")
            .expect("codeberg trusted");
        assert_eq!(cb.id, "codeberg");
    }

    #[test]
    fn trusted_rejects_evil_subdomain_wrong_path_and_http() {
        assert!(
            find_trusted_update_source(
                "https://github.com.evil.example/Michael-Obele/streambert-tauri/releases/download/x.deb"
            )
            .is_none()
        );
        assert!(
            find_trusted_update_source(
                "https://github.com/otherowner/streambert-tauri/releases/download/x.deb"
            )
            .is_none()
        );
        assert!(
            find_trusted_update_source("https://github.com/Michael-Obele/streambert-tauri/releases/latest")
                .is_none()
        );
        assert!(
            find_trusted_update_source(
                "http://github.com/Michael-Obele/streambert-tauri/releases/download/x.deb"
            )
            .is_none()
        );
        assert!(
            find_trusted_update_source(
                "https://codeberg.org/Michael-Obele/streambert-tauri/releases/download/x.deb"
            )
            .is_none()
        );
        assert!(find_trusted_update_source("not a url").is_none());
    }

    #[test]
    fn upstream_github_slug_is_rejected() {
        // Our own build (0.1.0) must never be offered upstream releases:
        // the upstream repo slug is not a trusted download source, even
        // on the trusted github.com origin with the right path shape.
        assert!(
            find_trusted_update_source(
                "https://github.com/truelockmc/streambert/releases/download/v2.7.0/streambert_2.7.0_amd64.deb"
            )
            .is_none(),
            "upstream truelockmc/streambert download URL must be rejected"
        );
        assert!(
            find_trusted_update_source(
                "https://github.com/truelockmc/streambert/releases/download/v2.7.0/x.exe"
            )
            .is_none()
        );
    }

    #[test]
    fn redirect_host_allowlist_per_source() {
        let gh = find_trusted_update_source(
            "https://github.com/Michael-Obele/streambert-tauri/releases/download/v1/x.deb",
        )
        .unwrap();
        assert!(redirect_host_allowed(
            gh,
            "https://objects.githubusercontent.com/gh/asset?token=x"
        ));
        assert!(redirect_host_allowed(
            gh,
            "https://release-assets.githubusercontent.com/x"
        ));
        assert!(redirect_host_allowed(gh, "https://github.com/x"));
        assert!(!redirect_host_allowed(gh, "https://evil.example/x"));
        assert!(
            !redirect_host_allowed(gh, "http://objects.githubusercontent.com/x"),
            "https downgrade must be rejected even for allowlisted hosts"
        );
        assert!(!redirect_host_allowed(gh, "http://github.com/x"));
        assert!(!redirect_host_allowed(
            gh,
            "https://codeberg.org/attachments/x"
        ));
        let cb = find_trusted_update_source("https://codeberg.org/attachments/uuid").unwrap();
        assert!(redirect_host_allowed(
            cb,
            "https://codeberg.org/attachments/uuid"
        ));
        assert!(!redirect_host_allowed(
            cb,
            "https://objects.githubusercontent.com/x"
        ));
    }

    #[test]
    fn detect_format_pure_cases() {
        assert_eq!(detect_format_pure("windows", false, false, false), "exe");
        assert_eq!(detect_format_pure("windows", true, true, false), "exe");
        assert_eq!(detect_format_pure("windows", false, false, true), "exe");
        assert_eq!(detect_format_pure("macos", false, false, false), "dmg");
        assert_eq!(detect_format_pure("macos", false, false, true), "dmg");
        assert_eq!(detect_format_pure("linux", true, true, false), "appimage");
        assert_eq!(detect_format_pure("linux", true, false, false), "appimage");
        assert_eq!(detect_format_pure("linux", false, true, false), "pacman");
        assert_eq!(detect_format_pure("linux", false, false, false), "deb");
        assert_eq!(detect_format_pure("freebsd", false, false, false), "");
        // rpm probe (Task 26b): only reached when not AppImage/pacman.
        assert_eq!(detect_format_pure("linux", false, false, true), "rpm");
        assert_eq!(
            detect_format_pure("linux", false, true, true),
            "pacman",
            "pacman takes precedence over rpm"
        );
        assert_eq!(
            detect_format_pure("linux", true, true, true),
            "appimage",
            "appimage env takes precedence over pacman and rpm"
        );
        assert_eq!(detect_format_pure("linux", true, false, true), "appimage");
        assert_eq!(detect_format_pure("freebsd", false, false, true), "");
    }

    #[test]
    fn allowed_update_formats_contains_rpm() {
        assert!(
            ALLOWED_UPDATE_FORMATS.contains(&"rpm"),
            "rpm must pass the install-format allowlist gate"
        );
        assert_eq!(ALLOWED_UPDATE_FORMATS.len(), 7);
        for f in ["exe", "deb", "pacman", "dmg", "dmg_arm64", "appimage"] {
            assert!(ALLOWED_UPDATE_FORMATS.contains(&f), "{f} must stay allowed");
        }
    }

    #[test]
    fn update_format_ext_rpm_case() {
        assert_eq!(update_format_ext("rpm"), ".rpm");
        assert_eq!(update_format_ext("deb"), ".deb");
        assert_eq!(update_format_ext("pacman"), ".pacman");
        assert_eq!(update_format_ext("exe"), ".exe");
        assert_eq!(update_format_ext("dmg"), ".dmg");
        assert_eq!(update_format_ext("dmg_arm64"), ".dmg");
        assert_eq!(update_format_ext("appimage"), ".AppImage");
    }

    #[test]
    fn package_install_launchers_rpm_case() {
        let dest = "/tmp/streambert-update.rpm";
        let launchers = package_install_launchers("rpm", dest);
        assert_eq!(
            launchers,
            vec![(
                "pkexec".to_string(),
                vec!["rpm".to_string(), "-U".to_string(), dest.to_string()]
            )]
        );
        // deb mirror pin: exact launcher list, same shape as the pacman pin.
        let deb = package_install_launchers("deb", "/tmp/x.deb");
        assert_eq!(
            deb,
            vec![
                (
                    "pkexec".to_string(),
                    vec!["dpkg".to_string(), "-i".to_string(), "/tmp/x.deb".to_string()]
                ),
                (
                    "pkexec".to_string(),
                    vec![
                        "apt".to_string(),
                        "install".to_string(),
                        "-y".to_string(),
                        "/tmp/x.deb".to_string()
                    ]
                ),
                ("gdebi-gtk".to_string(), vec!["/tmp/x.deb".to_string()]),
                (
                    "pkexec".to_string(),
                    vec!["gdebi".to_string(), "-n".to_string(), "/tmp/x.deb".to_string()]
                ),
            ]
        );
        // pacman pin: F1 owner decision stands, launcher list unchanged.
        let pac = package_install_launchers("pacman", "/tmp/x.pacman");
        assert_eq!(pac.len(), 2);
        assert_eq!(
            pac[0],
            (
                "pkexec".to_string(),
                vec![
                    "pacman".to_string(),
                    "-U".to_string(),
                    "--noconfirm".to_string(),
                    "/tmp/x.pacman".to_string()
                ]
            )
        );
        assert_eq!(
            pac[1],
            ("pamac-installer".to_string(), vec!["/tmp/x.pacman".to_string()])
        );
    }

    #[test]
    fn progress_percent_and_label() {
        assert_eq!(progress_percent(50, 100), 50);
        assert_eq!(progress_percent(1, 3), 33);
        assert_eq!(progress_percent(2, 3), 67);
        assert_eq!(progress_percent(5, 0), 0);
        assert_eq!(progress_percent(0, 0), 0);
        assert_eq!(
            progress_label(1_000_000, 2_000_000),
            "Downloading… 1.0 MB / 2.0 MB"
        );
        assert_eq!(progress_label(500_000, 0), "Downloading… 0.5 MB ");
    }

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xff]), "/w==");
        assert_eq!(base64_encode(&[0xff, 0xff]), "//8=");
    }

    #[test]
    fn validate_image_url_cases() {
        assert!(validate_image_url("https://codeberg.org/img/x.png").is_ok());
        assert!(validate_image_url("https://github.com/x.png").is_ok());
        assert!(validate_image_url("https://user-images.githubusercontent.com/x").is_ok());
        assert!(validate_image_url("https://private-user-images.githubusercontent.com/x").is_ok());
        assert!(validate_image_url("https://objects.githubusercontent.com/x").is_ok());
        assert!(validate_image_url("http://codeberg.org/x.png").is_err());
        assert!(validate_image_url("https://evil.example/x.png").is_err());
        assert!(validate_image_url("https://codeberg.org.evil.example/x.png").is_err());
        assert!(validate_image_url("not a url").is_err());
    }

    #[test]
    fn spawn_error_result_shape() {
        let e = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        let r = spawn_error_result("failed to start update script", &e);
        assert!(!r.ok);
        assert!(
            r.error
                .as_deref()
                .unwrap()
                .contains("failed to start update script")
        );
    }

    #[test]
    fn request_update_cancel_sets_flag() {
        let state = UpdateState::new();
        assert!(!state.cancel.load(Ordering::SeqCst));
        request_update_cancel(&state);
        assert!(state.cancel.load(Ordering::SeqCst));
    }
}
