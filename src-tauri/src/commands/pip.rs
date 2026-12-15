//! Pop-out (PiP) window backend — port of upstream `open-pip-window` /
//! `close-pip-window` / `popout-window-*` handlers (index.js:690-800) and the
//! custom title bar from popout-preload.js (BAR_H 32, minimize/maximize/
//! close buttons, maximize-state icon swap).
//!
//! Design (plan player-webview.md sections 3/4, architecture.md 3.7):
//! - Label "pip", single stream at a time: a second open navigates the
//!   existing window instead of creating another (upstream index.js:708-716).
//! - The pip webview gets the same all-frames player hook as the player
//!   child webview plus the pip titlebar module (top frame only). Titlebar
//!   buttons postMessage {marker:"sb-pip",action} to the top frame, which
//!   queues {event:"pip-control",action} for the Rust drain; window ops are
//!   performed Rust-side and ride no IPC from the remote page. The pip
//!   webview therefore keeps ZERO permissions (capabilities/player.json
//!   gains the "pip" label with an empty permission list).
//! - The pip drain mirrors the player drain (gate on page-load Finished,
//!   main-thread eval_with_callback, generation guard) with a shorter
//!   500ms cadence (player stays 2s) for titlebar latency, and routes
//!   media/progress/subtitle/blocked/fullscreen/control-result events to
//!   the main window with the player's event names; every pip-originated
//!   payload carries the session sourceId (m3u8-found becomes an object
//!   {url, sourceId} for pip only; player emits keep the string shape).
//! - Window lifecycle emits to the main window, each payload carrying the
//!   pip session sourceId: "pip-window-opened" (creation only),
//!   "pip-window-closed" (exactly once per window), "pip-window-maximized"
//!   on toggle/transition. Reuse-opens start a new drain epoch (generation
//!   bump + Finished gate re-armed + per-stream state cleared) so batches
//!   from the prior navigation drop. Tauri 2.13 has no maximize
//!   WindowEvent variant, so transitions are detected after a toggle and
//!   on Resized by polling is_maximized().

use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Manager, WebviewUrl, WindowEvent};

use super::player_webview::{
    ACK_JS, DRAIN_JS, DrainItem, GamepadSettingsState, emit_main, hook_js_with_hosts,
    host_is_vidrift,
    navigation_decision, origin_of, parse_drain_envelope, parse_drain_item, sanitize_stream_meta,
};

static PIP_STUB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Pip drain cadence: titlebar clicks must feel immediate next to the
/// player's 2s poll; gate waits step at 100ms within the same bounds.
const PIP_DRAIN_POLL_MS: u64 = 500;
const PIP_DRAIN_STEP_MS: u64 = 100;
const PIP_GATE_TIMEOUT_MS: u64 = 10_000;
/// Duplicate-label creation retries while a closing pip window is still
/// being destroyed by the OS (10 attempts x 100ms ≈ 1s).
const PIP_CREATE_RETRIES: u64 = 10;
const PIP_CREATE_RETRY_MS: u64 = 100;

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PipOpenArgs {
    pub url: String,
    pub title: Option<String>,
    pub user_agent: Option<String>,
    /// Session sourceId echoed on progress events (the player source id
    /// when the frontend has one; defaults to "pip").
    pub source_id: Option<String>,
}

/// Native window title: upstream `${title} - Pop-out`, else "Pop-out Player"
/// (index.js:725). Control characters are stripped and the title capped.
pub(crate) fn pip_window_title(title: Option<&str>) -> String {
    let cleaned: String = title
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    let t = cleaned.trim();
    if t.is_empty() {
        "Pop-out Player".to_string()
    } else {
        format!("{t} - Pop-out")
    }
}

pub(crate) fn validate_pip_url(url: &str) -> Result<tauri::Url, String> {
    let parsed = tauri::Url::parse(url).map_err(|e| format!("invalid pip url: {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("pip url must be http(s)".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("pip url must have a host".to_string());
    }
    Ok(parsed)
}

/// Maximize-transition decision: emit only on an actual change.
fn maximized_transition(previous: bool, current: bool) -> Option<bool> {
    if previous != current {
        Some(current)
    } else {
        None
    }
}

struct PipInner {
    window: Option<tauri::WebviewWindow>,
    drain_stop: Option<Arc<AtomicBool>>,
    drain_handle: Option<std::thread::JoinHandle<()>>,
    meta: HashMap<String, super::player_webview::StreamMeta>,
    meta_order: VecDeque<String>,
    progress: Option<super::player_webview::Progress>,
    generation: u64,
    /// Window-instance generation: bumped on create/teardown only (never
    /// on reuse epochs). The Destroyed handler captures this so a natural
    /// close after reuse-opens still matches, while handlers from a
    /// superseded window instance stay no-ops.
    window_generation: u64,
    source_id: Option<String>,
    title: Option<String>,
    blocked_count: u64,
    ready_sent: bool,
    last_maximized: bool,
    // Site tweaks (M6-2): last Finished main-frame URL for the current
    // epoch + last diagnostic logged by the tweaks callback. Cleared on
    // every epoch change (clear/begin_reuse); rollback restores them.
    tweaks_url: Option<String>,
    tweaks_last_log: Option<String>,
    /// Hostname of the URL this epoch was opened with; the
    /// should_track_tweaks_url anchor, set by the open paths before
    /// navigation/creation and cleared with the epoch.
    tweaks_opened_host: Option<String>,
    /// Page-load Finished gate for the CURRENT drain epoch. A fresh Arc
    /// replaces this field on every epoch change (reuse/creation/take),
    /// so a late Finished from a prior document writes to an orphaned Arc
    /// and can never open the new epoch's gate. The on_page_load handler
    /// additionally re-checks its captured generation before writing.
    load_gate: Arc<AtomicBool>,
    creating: bool,
    /// Generation for which "pip-window-closed" was already emitted;
    /// dedupes the command-close, Destroyed-handler, and pre-assignment
    /// teardown paths to exactly one emission per window.
    closed_emitted_for: Option<u64>,
}

pub struct PipState {
    inner: Mutex<PipInner>,
    open_lock: Mutex<()>,
}

impl PipState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PipInner {
                window: None,
                drain_stop: None,
                drain_handle: None,
                meta: HashMap::new(),
                meta_order: VecDeque::new(),
                progress: None,
                generation: 0,
                window_generation: 0,
                source_id: None,
                title: None,
                blocked_count: 0,
                ready_sent: false,
                last_maximized: false,
                tweaks_url: None,
                tweaks_last_log: None,
                tweaks_opened_host: None,
                load_gate: Arc::new(AtomicBool::new(false)),
                creating: false,
                closed_emitted_for: None,
            }),
            open_lock: Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PipInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn current_generation(&self) -> u64 {
        self.lock().generation
    }

    fn current_window_generation(&self) -> u64 {
        self.lock().window_generation
    }

    /// Current drain epoch: (generation, Finished-gate Arc).
    fn epoch(&self) -> (u64, Arc<AtomicBool>) {
        let inner = self.lock();
        (inner.generation, Arc::clone(&inner.load_gate))
    }

    fn session_source_id(&self) -> String {
        self.lock()
            .source_id
            .clone()
            .unwrap_or_else(|| "pip".to_string())
    }

    /// Last finished main-frame URL tracked for site tweaks (M6-2) in
    /// the current epoch; None until its first Finished load.
    pub(crate) fn tweaks_url(&self) -> Option<String> {
        self.lock().tweaks_url.clone()
    }

    /// Start a new drain epoch for a reuse-navigation: bump the generation
    /// (stale in-flight batches drop in the processor's guard), re-arm the
    /// Finished gate, and clear per-stream state under one lock. The
    /// window's maximized state is window-scoped, not stream-scoped, and
    /// is kept. Returns the new generation.
    fn begin_reuse_epoch(&self, source_id: String, title: String) -> u64 {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.load_gate = Arc::new(AtomicBool::new(false));
        inner.meta.clear();
        inner.meta_order.clear();
        inner.progress = None;
        inner.blocked_count = 0;
        inner.ready_sent = false;
        inner.tweaks_url = None;
        inner.tweaks_last_log = None;
        inner.tweaks_opened_host = None;
        inner.source_id = Some(source_id);
        inner.title = Some(title);
        inner.generation
    }

    /// Snapshot of per-stream session fields, taken before a reuse epoch
    /// so a failed navigate can roll the still-current document's
    /// identity back (see rollback_reuse_epoch).
    fn reuse_snapshot(&self) -> ReuseSnapshot {
        let inner = self.lock();
        ReuseSnapshot {
            source_id: inner.source_id.clone(),
            title: inner.title.clone(),
            meta: inner.meta.clone(),
            meta_order: inner.meta_order.clone(),
            progress: inner.progress.clone(),
            blocked_count: inner.blocked_count,
            ready_sent: inner.ready_sent,
            tweaks_url: inner.tweaks_url.clone(),
            tweaks_last_log: inner.tweaks_last_log.clone(),
            tweaks_opened_host: inner.tweaks_opened_host.clone(),
        }
    }

    /// Roll back a failed reuse navigation. The generation stays bumped
    /// (monotonic: batches drained during the failed attempt keep
    /// dropping, and the still-current document's new batches process
    /// under the restored identity) — rolling the generation back would
    /// resurrect batches already judged stale. The current epoch's gate
    /// is armed because the current document finished loading long ago.
    fn rollback_reuse_epoch(&self, snap: ReuseSnapshot) {
        let mut inner = self.lock();
        inner.source_id = snap.source_id;
        inner.title = snap.title;
        inner.meta = snap.meta;
        inner.meta_order = snap.meta_order;
        inner.progress = snap.progress;
        inner.blocked_count = snap.blocked_count;
        inner.ready_sent = snap.ready_sent;
        inner.tweaks_url = snap.tweaks_url;
        inner.tweaks_last_log = snap.tweaks_last_log;
        inner.tweaks_opened_host = snap.tweaks_opened_host;
        inner.load_gate.store(true, Ordering::SeqCst);
    }

    // For a future external-player replay of pip captures (Task 21+).
    #[allow(dead_code)]
    pub fn get_stream_meta(&self, url: &str) -> Option<super::player_webview::StreamMeta> {
        self.lock().meta.get(url).cloned()
    }
}

impl Default for PipState {
    fn default() -> Self {
        Self::new()
    }
}

struct TakenPip {
    window: Option<tauri::WebviewWindow>,
    drain_stop: Option<Arc<AtomicBool>>,
    drain_handle: Option<std::thread::JoinHandle<()>>,
    /// Session sourceId captured under the same lock hold as the take,
    /// before clearing — the identity the single closed emission carries.
    source_id: String,
}

struct ReuseSnapshot {
    source_id: Option<String>,
    title: Option<String>,
    meta: HashMap<String, super::player_webview::StreamMeta>,
    meta_order: VecDeque<String>,
    progress: Option<super::player_webview::Progress>,
    blocked_count: u64,
    ready_sent: bool,
    tweaks_url: Option<String>,
    tweaks_last_log: Option<String>,
    tweaks_opened_host: Option<String>,
}

/// Mark the current epoch's Finished gate, but only for the caller's
/// captured generation. Late Finished events from a prior document land
/// here with a stale generation and are ignored even before the
/// per-epoch Arc replacement is considered.
fn finish_gate_for_epoch(state: &PipState, captured_generation: u64) {
    let inner = state.lock();
    if inner.generation == captured_generation {
        inner.load_gate.store(true, Ordering::SeqCst);
    }
}

/// Record the tweaks-tracked URL for an epoch (M6-2 fix), same
/// captured-generation guard as `finish_gate_for_epoch`, plus the
/// should_track_tweaks_url host-relation guard: a late Finished from a
/// prior document, or a cross-host Finished unrelated to this epoch's
/// opened/tracked host, must not overwrite the tracked URL.
fn record_tweaks_url_for_epoch(state: &PipState, captured_generation: u64, url: &str) {
    let mut inner = state.lock();
    if inner.generation == captured_generation
        && super::tweaks::should_track_tweaks_url(
            url,
            inner.tweaks_opened_host.as_deref(),
            inner.tweaks_url.as_deref(),
        )
    {
        inner.tweaks_url = Some(url.to_string());
    }
}

impl TakenPip {
    fn is_empty(&self) -> bool {
        self.window.is_none() && self.drain_handle.is_none()
    }
}

/// Take-and-clear the pip session under one lock. With `expected`, only
/// takes when it is still the current generation (stale Destroyed handlers
/// become no-ops, so "pip-window-closed" fires exactly once). Taking bumps
/// the generation, invalidating live drains.
fn clear_session_locked(inner: &mut PipInner) {
    inner.generation += 1;
    inner.window_generation += 1;
    inner.load_gate = Arc::new(AtomicBool::new(false));
    inner.source_id = None;
    inner.title = None;
    inner.progress = None;
    inner.meta.clear();
    inner.meta_order.clear();
    inner.blocked_count = 0;
    inner.ready_sent = false;
    inner.tweaks_url = None;
    inner.tweaks_last_log = None;
    inner.tweaks_opened_host = None;
    inner.last_maximized = false;
}

fn take_pip(state: &PipState, expected: Option<u64>) -> Option<TakenPip> {
    let mut inner = state.lock();
    if let Some(g) = expected {
        if inner.generation != g {
            return None;
        }
    }
    let source_id = inner.source_id.clone().unwrap_or_else(|| "pip".to_string());
    clear_session_locked(&mut inner);
    Some(TakenPip {
        window: inner.window.take(),
        drain_stop: inner.drain_stop.take(),
        drain_handle: inner.drain_handle.take(),
        source_id,
    })
}

/// Window-checked take for the Destroyed handler: both the drain epoch
/// captured at registration (or later, via the current-epoch fallback)
/// and the window-instance generation must still match.
fn take_pip_window(
    state: &PipState,
    expected_generation: u64,
    expected_window_generation: u64,
) -> Option<TakenPip> {
    let mut inner = state.lock();
    if inner.generation != expected_generation
        || inner.window_generation != expected_window_generation
    {
        return None;
    }
    let source_id = inner.source_id.clone().unwrap_or_else(|| "pip".to_string());
    clear_session_locked(&mut inner);
    Some(TakenPip {
        window: inner.window.take(),
        drain_stop: inner.drain_stop.take(),
        drain_handle: inner.drain_handle.take(),
        source_id,
    })
}

fn shutdown_taken_pip(taken: TakenPip) {
    if let Some(flag) = &taken.drain_stop {
        flag.store(true, Ordering::SeqCst);
    }
    if let Some(w) = &taken.window {
        let _ = w.close();
    }
    if let Some(handle) = taken.drain_handle {
        let _ = handle.join();
    }
}

/// Atomic command-close take: generation, creating flag, sourceId,
/// session clear, window/drain take, AND the closed-emit claim all happen
/// under ONE lock hold, so a reuse epoch interleaving between captures
/// cannot claim the emission with a stale sourceId (or double-emit the
/// new epoch). Returns None for an idle close (no window, no creation).
/// The caller performs shutdown + emit outside the lock.
fn take_for_command_close(state: &PipState) -> Option<(TakenPip, Option<String>)> {
    let mut inner = state.lock();
    let generation_before = inner.generation;
    let creating = inner.creating;
    let source_id = inner.source_id.clone().unwrap_or_else(|| "pip".to_string());
    clear_session_locked(&mut inner);
    let taken = TakenPip {
        window: inner.window.take(),
        drain_stop: inner.drain_stop.take(),
        drain_handle: inner.drain_handle.take(),
        source_id,
    };
    if taken.is_empty() && !creating {
        return None;
    }
    let emit_source = if inner.closed_emitted_for == Some(generation_before) {
        None
    } else {
        inner.closed_emitted_for = Some(generation_before);
        Some(taken.source_id.clone())
    };
    Some((taken, emit_source))
}

/// Claim the single "pip-window-closed" emission for a generation.
/// Returns true exactly once per generation across all teardown paths
/// (command close, Destroyed handler, pre-assignment destroy).
fn claim_closed_emit(state: &PipState, generation: u64) -> bool {
    let mut inner = state.lock();
    if inner.closed_emitted_for == Some(generation) {
        false
    } else {
        inner.closed_emitted_for = Some(generation);
        true
    }
}

/// Teardown for a naturally destroyed pip window: take the session, signal
/// the drain, join it on a side thread, emit "pip-window-closed" once.
/// Emits even when the take found no assigned window/drain (destroyed
/// before state assignment): the generation-matched take is the proof
/// this window existed, and the claim guard dedupes the emission.
fn begin_pip_teardown(app: &AppHandle, generation: u64, window_generation: u64) {
    let state = app.state::<PipState>();
    let taken = match take_pip_window(&state, generation, window_generation) {
        Some(t) => t,
        None => return,
    };
    let taken_source = taken.source_id.clone();
    if let Some(flag) = &taken.drain_stop {
        flag.store(true, Ordering::SeqCst);
    }
    let handle = taken.drain_handle;
    std::thread::spawn(move || {
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    });
    if claim_closed_emit(&state, generation) {
        emit_main(
            app,
            "pip-window-closed",
            json!({ "sourceId": taken_source }),
        );
    }
}

/// Emit maximized state to the main window (bool) and into the pip page
/// (sb-pip-state, for the titlebar icon) when forced or on transition.
fn emit_pip_maximized(
    app: &AppHandle,
    generation: u64,
    window: &tauri::WebviewWindow,
    force: bool,
) {
    let current = match window.is_maximized() {
        Ok(v) => v,
        Err(_) => return,
    };
    let state = app.state::<PipState>();
    let (should_emit, source_id) = {
        let mut inner = state.lock();
        if inner.generation != generation {
            return;
        }
        let transition = maximized_transition(inner.last_maximized, current);
        if let Some(v) = transition {
            inner.last_maximized = v;
        }
        (
            force || transition.is_some(),
            inner.source_id.clone().unwrap_or_else(|| "pip".to_string()),
        )
    };
    if should_emit {
        emit_main(
            app,
            "pip-window-maximized",
            json!({ "maximized": current, "sourceId": source_id }),
        );
        let js = format!(
            "window.postMessage({{marker:\"sb-pip-state\",maximized:{}}},\"*\");",
            if current { "true" } else { "false" }
        );
        let _ = window.eval(js);
    }
}

fn perform_pip_action(
    app: &AppHandle,
    generation: u64,
    window: &tauri::WebviewWindow,
    action: &str,
) {
    match action {
        "minimize" => {
            let _ = window.minimize();
        }
        "toggle-maximize" => {
            let current = window.is_maximized().unwrap_or(false);
            let result = if current {
                window.unmaximize()
            } else {
                window.maximize()
            };
            if result.is_ok() {
                emit_pip_maximized(app, generation, window, true);
            }
        }
        "close" => {
            if window.close().is_err() {
                let wg = app.state::<PipState>().current_window_generation();
                begin_pip_teardown(app, generation, wg);
            }
        }
        _ => {}
    }
}

// Site tweaks (M6-2) callback: generation-guarded like the pip drain
// processor (stale epoch results drop silently), logged ONLY when the
// diagnostic changes vs the last logged one for this epoch.
fn process_tweaks_result(app: &AppHandle, res: String, generation: u64) {
    let diagnostic = super::tweaks::parse_tweaks_result(&res);
    let state = app.state::<PipState>();
    let mut inner = state.lock();
    if inner.generation != generation {
        return;
    }
    if inner.tweaks_last_log.as_deref() == Some(diagnostic.as_str()) {
        return;
    }
    inner.tweaks_last_log = Some(diagnostic.clone());
    eprintln!("[tweaks] pip {diagnostic}");
}

fn process_pip_drain_result(
    app: &AppHandle,
    res: String,
    generation: u64,
    window: &tauri::WebviewWindow,
) {
    let (items, _snap) = parse_drain_envelope(&res);
    if items.is_empty() {
        return;
    }
    let state = app.state::<PipState>();
    if state.lock().generation != generation {
        return;
    }
    // Every pip-originated payload carries the session sourceId so the
    // frontend can tell pip reports apart from player reports on the
    // shared event names (player payloads are unchanged).
    let session_source = state.session_source_id();
    let mut emits: Vec<(String, Value)> = Vec::new();
    let mut actions: Vec<String> = Vec::new();
    let mut blocked_hosts: Vec<String> = Vec::new();
    let mut saw_load = false;
    let mut saw_gamepad_exit = false;
    for item_value in &items {
        match parse_drain_item(item_value) {
            DrainItem::Load => {
                saw_load = true;
                let mut inner = state.lock();
                inner.ready_sent = true;
            }
            DrainItem::Media {
                url,
                kind,
                page_url,
                referer_guess,
                user_agent,
                lang,
            } => {
                if url.is_empty() {
                    continue;
                }
                if kind == "vtt" {
                    emits.push((
                        "subtitle-found".to_string(),
                        json!({ "url": url, "lang": lang, "sourceId": session_source }),
                    ));
                } else {
                    let origin = origin_of(&page_url);
                    let referer = if referer_guess.is_empty() {
                        page_url.clone()
                    } else {
                        referer_guess
                    };
                    let meta = sanitize_stream_meta(&referer, &origin, &user_agent);
                    let mut inner = state.lock();
                    if !inner.meta.contains_key(&url) {
                        if inner.meta.len() >= 50 {
                            if let Some(oldest) = inner.meta_order.pop_front() {
                                inner.meta.remove(&oldest);
                            }
                        }
                        inner.meta_order.push_back(url.clone());
                    }
                    inner.meta.insert(url.clone(), meta);
                    emits.push((
                        "m3u8-found".to_string(),
                        json!({ "url": url, "sourceId": session_source }),
                    ));
                }
            }
            DrainItem::Progress {
                current_time,
                duration,
                paused,
            } => {
                let mut inner = state.lock();
                inner.progress = Some(super::player_webview::Progress {
                    current_time,
                    duration,
                    paused,
                });
                emits.push((
                    "player-progress".to_string(),
                    json!({
                        "currentTime": current_time,
                        "duration": duration,
                        "paused": paused,
                        "sourceId": session_source.clone()
                    }),
                ));
            }
            DrainItem::Blocked { host } => {
                {
                    let mut inner = state.lock();
                    inner.blocked_count += 1;
                }
                blocked_hosts.push(host);
            }
            DrainItem::ControlResult { action, ok } => {
                emits.push((
                    "player-control-result".to_string(),
                    json!({ "action": action, "ok": ok, "sourceId": session_source.clone() }),
                ));
            }
            DrainItem::Fullscreen { active } => {
                emits.push((
                    "player-fullscreen".to_string(),
                    json!({ "active": active, "sourceId": session_source.clone() }),
                ));
            }
            DrainItem::PipControl { action } => {
                actions.push(action);
            }
            DrainItem::GamepadExit => {
                saw_gamepad_exit = true;
            }
            DrainItem::Unknown => {}
        }
    }
    if state.lock().generation != generation {
        return;
    }
    // Fix round: collapse duplicate gamepad-exit items in this batch.
    if saw_gamepad_exit {
        emits.push((
            "player-gamepad-exit".to_string(),
            json!({ "sourceId": session_source.clone() }),
        ));
    }
    if !blocked_hosts.is_empty() {
        let raw = super::blockstats::blocked_delta_from_hosts(&blocked_hosts);
        if let Some(store) = app.try_state::<super::blockstats::BlockStatsStore>() {
            let recorded = store.record_batch(&raw.domains);
            if recorded.total > 0 {
                emits.push((
                    "blocked-stats-update".to_string(),
                    json!({
                        "total": recorded.total,
                        "domains": recorded.domains,
                        "sourceId": session_source.clone()
                    }),
                ));
            }
        }
    }
    for (event, payload) in emits {
        emit_main(app, &event, payload);
    }
    if saw_load {
        let _ = window.eval(ACK_JS.to_string());
    }
    for action in &actions {
        if state.lock().generation != generation {
            break;
        }
        perform_pip_action(app, generation, window, action);
        if action == "close" {
            break;
        }
    }
}

#[tauri::command]
pub async fn open_pip_window(
    app: AppHandle,
    _state: tauri::State<'_, PipState>,
    args: PipOpenArgs,
) -> Result<(), String> {
    validate_pip_url(&args.url)?;
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app_clone.state::<PipState>();
        open_pip_blocking(&app_clone, &state, args)
    })
    .await
    .map_err(|e| format!("open_pip_window thread failed: {e}"))?
}

/// True when a build error is the duplicate-label failure from a pip
/// window the OS is still destroying (close -> reopen race).
fn is_duplicate_label_err(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("already exists") || e.contains("duplicate")
}

/// One pip-window creation attempt on the main thread (15s bound).
/// Extracted so the caller can retry duplicate-label failures briefly.
#[allow(clippy::too_many_arguments)]
fn create_pip_window_once(
    app: &AppHandle,
    parsed_url: tauri::Url,
    hook_js: String,
    title: String,
    user_agent: Option<String>,
    captured_generation: u64,
    tracked_nav: Arc<Mutex<String>>,
) -> Result<tauri::WebviewWindow, String> {
    let (creation_tx, creation_rx) =
        std::sync::mpsc::channel::<Result<tauri::WebviewWindow, String>>();
    let app_create = app.clone();
    let app_for_new_window = app.clone();
    let app_for_page = app.clone();
    let creation_result = app.run_on_main_thread(move || {
        let tracked_nav_main = Arc::clone(&tracked_nav);
        let tracked_new_window = Arc::clone(&tracked_nav);
        let mut builder =
            tauri::WebviewWindowBuilder::new(&app_create, "pip", WebviewUrl::External(parsed_url))
                .title(title)
                .inner_size(640.0, 360.0)
                .min_inner_size(320.0, 180.0)
                .always_on_top(true)
                .background_color(tauri::window::Color(0, 0, 0, 255))
                .initialization_script_for_all_frames(hook_js)
                .on_navigation(move |url: &tauri::Url| {
                    let (allow, reason) = navigation_decision(url);
                    #[cfg(debug_assertions)]
                    eprintln!(
                        "[pip] navigation {} {} ({reason})",
                        if allow { "allow" } else { "deny" },
                        url
                    );
                    if allow && (url.scheme() == "http" || url.scheme() == "https") {
                        if let Ok(mut cur) = tracked_nav_main.lock() {
                            *cur = url.to_string();
                        }
                    }
                    allow
                })
                .on_new_window(move |url: tauri::Url, _features| {
                    let opener_host = tracked_new_window
                        .lock()
                        .ok()
                        .and_then(|guard| tauri::Url::parse(&guard).ok())
                        .and_then(|u| u.host_str().map(|h| h.to_string()))
                        .unwrap_or_default();
                    if !host_is_vidrift(&opener_host) {
                        return tauri::webview::NewWindowResponse::Deny;
                    }
                    let n = PIP_STUB_COUNTER.fetch_add(1, Ordering::SeqCst);
                    let label = format!("pip-stub-{}-{}", std::process::id(), n);
                    match tauri::WebviewWindowBuilder::new(
                        &app_for_new_window,
                        label,
                        WebviewUrl::External(
                            tauri::Url::parse("about:blank").expect("about:blank url"),
                        ),
                    )
                    .inner_size(1.0, 1.0)
                    .visible(false)
                    .build()
                    {
                        Ok(stub) => {
                            let stub_clone = stub.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_secs(5));
                                let _ = stub_clone.close();
                            });
                            let _ = url;
                            tauri::webview::NewWindowResponse::Create { window: stub }
                        }
                        Err(_) => tauri::webview::NewWindowResponse::Deny,
                    }
                })
                .on_download(|_webview, event| match event {
                    tauri::webview::DownloadEvent::Requested { .. } => false,
                    _ => true,
                })
                .on_page_load(move |_window, payload| {
                    if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
                        && (payload.url().scheme() == "http" || payload.url().scheme() == "https")
                    {
                        // Per-epoch gate: only the captured generation may
                        // open the current gate; late Finished events from
                        // a prior document are ignored (see
                        // finish_gate_for_epoch). Tweaks tracking shares
                        // this Finished signal: wry 0.58 derives it from
                        // the widget's main-frame load events (WebKitGTK
                        // connect_load_changed with url=webview.uri(),
                        // WebView2 NavigationCompleted with url=Source,
                        // WKWebView didFinishNavigation with
                        // url=webview.URL()) with no per-subframe
                        // callbacks, and record_tweaks_url_for_epoch adds
                        // the host-relation guard on top.
                        let st = app_for_page.state::<PipState>();
                        finish_gate_for_epoch(&st, captured_generation);
                        record_tweaks_url_for_epoch(
                            &st,
                            captured_generation,
                            payload.url().as_str(),
                        );
                    }
                });
        if let Some(ua) = &user_agent {
            builder = builder.user_agent(ua);
        }
        #[cfg(target_os = "windows")]
        {
            builder = builder.decorations(false);
        }
        #[cfg(target_os = "macos")]
        {
            builder = builder.title_bar_style(tauri::TitleBarStyle::Overlay);
        }
        let result = builder
            .build()
            .map_err(|e| format!("create pip window: {e}"));
        #[cfg(debug_assertions)]
        match &result {
            Ok(_) => eprintln!("[pip] window created on main thread"),
            Err(e) => eprintln!("[pip] window creation failed: {e}"),
        }
        let _ = creation_tx.send(result);
    });
    if let Err(e) = creation_result {
        return Err(format!("run_on_main_thread failed: {e}"));
    }
    match creation_rx.recv_timeout(std::time::Duration::from_secs(15)) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err("pip window creation timed out".to_string())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("pip window creation channel closed".to_string())
        }
    }
}
fn open_pip_blocking(app: &AppHandle, state: &PipState, args: PipOpenArgs) -> Result<(), String> {
    let _open_guard = state.open_lock.lock().unwrap_or_else(|p| p.into_inner());
    let parsed_url = validate_pip_url(&args.url)?;
    let title = pip_window_title(args.title.as_deref());
    let source_id = args
        .source_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "pip".to_string());
    let user_agent = args.user_agent.clone().filter(|ua| !ua.trim().is_empty());

    // Single-instance reuse (upstream index.js:708-716): navigate the live
    // pip window to the new URL and focus it. A NEW drain epoch starts
    // first (generation bump + Finished gate re-armed + per-stream state
    // cleared): in-flight batches from the prior navigation drop on the
    // generation guard and the running drain thread re-gates.
    // Known Tauri 2.13 limit: a changed userAgent only applies at creation
    // (navigate() takes no UA), unlike upstream per-load reset.
    {
        let existing = { state.lock().window.clone() };
        if let Some(win) = existing {
            let snap = state.reuse_snapshot();
            state.begin_reuse_epoch(source_id.clone(), title.clone());
            // M6-2 fix: anchor for the new epoch, set before navigate
            // so its Finished cannot race it.
            state.lock().tweaks_opened_host =
                parsed_url.host_str().map(|h| h.to_string());
            if let Err(e) = win.navigate(parsed_url.clone()) {
                state.rollback_reuse_epoch(snap);
                return Err(format!("navigate pip window: {e}"));
            }
            let _ = win.set_title(&title);
            let _ = win.set_focus();
            return Ok(());
        }
    }

    // Clear any leftover drain (window already gone) without emitting
    // closed again, then take the next generation for the new window.
    {
        let head = state.lock().generation;
        if let Some(taken) = take_pip(state, Some(head)) {
            shutdown_taken_pip(taken);
        }
    }
    let my_generation = state.lock().generation;
    let my_window_generation = state.lock().window_generation;

    // Close->reopen label race: a pip window the OS is still destroying
    // (gone from state, still in the manager) would collide with the new
    // "pip" label. Wait briefly for it to disappear before building.
    for _ in 0..PIP_CREATE_RETRIES {
        if app.get_webview_window("pip").is_some() && state.lock().window.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(PIP_CREATE_RETRY_MS));
        } else {
            break;
        }
    }

    let gamepad_enabled = app
        .try_state::<GamepadSettingsState>()
        .map(|s| s.enabled())
        .unwrap_or(true);
    let hook_js = hook_js_with_hosts(true, gamepad_enabled);
    // The Finished gate Arc lives in state and is replaced per epoch
    // (clear/begin_reuse); the page-load handler captures my_generation
    // and only opens the gate while it is still current.
    let tracked_nav: Arc<Mutex<String>> = Arc::new(Mutex::new(parsed_url.to_string()));
    {
        let mut inner = state.lock();
        inner.creating = true;
        // M6-2 fix: opened-host anchor for the new window's epoch, set
        // before creation (take_pip cleared it above with the session).
        inner.tweaks_opened_host = parsed_url.host_str().map(|h| h.to_string());
    }
    let mut created: Option<tauri::WebviewWindow> = None;
    let mut last_err: Option<String> = None;
    for attempt in 0..=PIP_CREATE_RETRIES {
        match create_pip_window_once(
            app,
            parsed_url.clone(),
            hook_js.clone(),
            title.clone(),
            user_agent.clone(),
            my_generation,
            Arc::clone(&tracked_nav),
        ) {
            Ok(w) => {
                created = Some(w);
                break;
            }
            Err(e) => {
                let retryable = is_duplicate_label_err(&e);
                last_err = Some(e);
                if !retryable || attempt == PIP_CREATE_RETRIES {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(PIP_CREATE_RETRY_MS));
            }
        }
    }
    let window = match created {
        Some(w) => w,
        None => {
            state.lock().creating = false;
            return Err(last_err.unwrap_or_else(|| "create pip window failed".to_string()));
        }
    };
    // Register lifecycle handling immediately after build: Tauri 2.13's
    // WebviewWindowBuilder has no pre-build on_window_event, so this is
    // the earliest registration point. A destroy before state assignment
    // is still caught: if the handler missed the event, the manager
    // lookup below finds no window and teardown runs (claim-deduped).
    {
        let app_ev = app.clone();
        let win_ev = window.clone();
        let wgen_ev = my_window_generation;
        window.on_window_event(move |event| match event {
            // Drain generation is read current at destroy time (reuse
            // epochs bump it on this same window); the captured window
            // generation is what proves this handler owns the instance.
            WindowEvent::Destroyed => {
                let cur = app_ev.state::<PipState>().current_generation();
                begin_pip_teardown(&app_ev, cur, wgen_ev);
            }
            WindowEvent::Resized(_) => {
                let cur = app_ev.state::<PipState>().current_generation();
                emit_pip_maximized(&app_ev, cur, &win_ev, false);
            }
            _ => {}
        });
    }
    if app.get_webview_window("pip").is_none() {
        state.lock().creating = false;
        begin_pip_teardown(app, my_generation, my_window_generation);
        return Err("pip window closed during creation".to_string());
    }
    if state.lock().generation != my_generation {
        state.lock().creating = false;
        let _ = window.close();
        return Err("superseded".to_string());
    }

    let drain_stop = Arc::new(AtomicBool::new(false));
    let drain_handle = {
        let stop = Arc::clone(&drain_stop);
        let pip_win = window.clone();
        let app_clone = app.clone();
        std::thread::spawn(move || {
            'epoch: loop {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let (generation, gate) = app_clone.state::<PipState>().epoch();
                let mut waited_ms = 0u64;
                while !gate.load(Ordering::SeqCst)
                    && waited_ms < PIP_GATE_TIMEOUT_MS
                    && !stop.load(Ordering::SeqCst)
                {
                    std::thread::sleep(std::time::Duration::from_millis(PIP_DRAIN_STEP_MS));
                    waited_ms += PIP_DRAIN_STEP_MS;
                    if app_clone.state::<PipState>().current_generation() != generation {
                        continue 'epoch;
                    }
                }
                loop {
                    for _ in 0..(PIP_DRAIN_POLL_MS / PIP_DRAIN_STEP_MS) {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(PIP_DRAIN_STEP_MS));
                        if app_clone.state::<PipState>().current_generation() != generation {
                            continue 'epoch;
                        }
                    }
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    if app_clone.state::<PipState>().current_generation() != generation {
                        continue 'epoch;
                    }
                    // Site tweaks (M6-2): re-assert the per-host CSS for
                    // the last Finished URL (commands::tweaks) every
                    // cycle, after the epoch gate above, on the same
                    // main-thread eval_with_callback path as the drain
                    // eval below. The callback drops stale epochs and
                    // logs only changes.
                    let tweaks_js = super::tweaks::tweaks_apply_js_for_url(
                        app_clone.state::<PipState>().tweaks_url().as_deref(),
                    );
                    let app_tw = app_clone.clone();
                    let pip_tw = pip_win.clone();
                    let stop_tw = stop.clone();
                    let gen_tw = generation;
                    let queued_tweaks = app_clone.run_on_main_thread(move || {
                        if stop_tw.load(Ordering::SeqCst) {
                            return;
                        }
                        // M6-2 fix: recheck the epoch generation at
                        // dispatch so a queued eval can never land CSS
                        // in a reused/newer document.
                        if app_tw.state::<PipState>().current_generation() != gen_tw {
                            return;
                        }
                        if let Err(_e) =
                            pip_tw.eval_with_callback(tweaks_js, move |res| {
                                process_tweaks_result(&app_tw, res, gen_tw);
                            })
                        {
                            // Tweaks eval errors are ignored; the next
                            // drain cycle re-asserts.
                        }
                    });
                    #[cfg(debug_assertions)]
                    if let Err(e) = &queued_tweaks {
                        eprintln!("[pip] tweaks run_on_main_thread queue failed: {e}");
                    }
                    let app_cb = app_clone.clone();
                    let pip_eval = pip_win.clone();
                    let pip_ack = pip_eval.clone();
                    let stop_cb = stop.clone();
                    let gen_cb = generation;
                    let queued = app_clone.run_on_main_thread(move || {
                        if stop_cb.load(Ordering::SeqCst) {
                            return;
                        }
                        if let Err(e) =
                            pip_eval.eval_with_callback(DRAIN_JS.to_string(), move |res| {
                                process_pip_drain_result(&app_cb, res, gen_cb, &pip_ack);
                            })
                        {
                            #[cfg(debug_assertions)]
                            eprintln!("[pip] drain eval_with_callback failed: {e}");
                        }
                    });
                    #[cfg(debug_assertions)]
                    if let Err(e) = &queued {
                        eprintln!("[pip] drain run_on_main_thread queue failed: {e}");
                    }
                }
            }
        })
    };
    {
        let mut inner = state.lock();
        if inner.generation != my_generation {
            inner.creating = false;
            drop(inner);
            drain_stop.store(true, Ordering::SeqCst);
            let _ = drain_handle.join();
            let _ = window.close();
            return Err("superseded".to_string());
        }
        inner.creating = false;
        inner.window = Some(window);
        inner.drain_stop = Some(drain_stop);
        inner.drain_handle = Some(drain_handle);
        inner.meta.clear();
        inner.meta_order.clear();
        inner.progress = None;
        inner.source_id = Some(source_id);
        inner.title = Some(title);
        inner.blocked_count = 0;
        inner.ready_sent = false;
        // Tweaks fields are NOT cleared here (M6-2 fix): already
        // cleared at epoch start (take_pip / begin_reuse_epoch,
        // before the drain spawn); clearing post-spawn would race
        // an early Finished recording its URL.
        inner.last_maximized = false;
    }
    emit_main(
        app,
        "pip-window-opened",
        json!({ "sourceId": state.session_source_id() }),
    );
    Ok(())
}

#[tauri::command]
pub fn close_pip_window(app: AppHandle, state: tauri::State<'_, PipState>) -> Result<(), String> {
    let (taken, emit_source) = match take_for_command_close(&state) {
        Some(pair) => pair,
        None => return Ok(()),
    };
    shutdown_taken_pip(taken);
    if let Some(source_id) = emit_source {
        emit_main(&app, "pip-window-closed", json!({ "sourceId": source_id }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pip_window_title_upstream_shape() {
        assert_eq!(pip_window_title(Some("Dune")), "Dune - Pop-out");
        assert_eq!(pip_window_title(None), "Pop-out Player");
        assert_eq!(pip_window_title(Some("   ")), "Pop-out Player");
        assert_eq!(pip_window_title(Some("a\u{0007}b")), "ab - Pop-out");
        let long = pip_window_title(Some(&"x".repeat(500)));
        assert_eq!(long.chars().count(), 200 + " - Pop-out".len());
    }

    #[test]
    fn validate_pip_url_accepts_http_only_with_host() {
        assert!(validate_pip_url("https://example.com/movie/1").is_ok());
        assert!(validate_pip_url("http://127.0.0.1:9/x").is_ok());
        assert!(validate_pip_url("ftp://example.com/x").is_err());
        assert!(validate_pip_url("about:blank").is_err());
        assert!(validate_pip_url("not a url").is_err());
    }

    #[test]
    fn pip_control_drain_parse_maps_known_actions_only() {
        for action in ["close", "minimize", "toggle-maximize"] {
            assert_eq!(
                parse_drain_item(&json!({"event": "pip-control", "action": action})),
                DrainItem::PipControl {
                    action: action.to_string()
                }
            );
        }
        assert_eq!(
            parse_drain_item(&json!({"event": "pip-control", "action": "quit-app"})),
            DrainItem::Unknown
        );
        assert_eq!(
            parse_drain_item(&json!({"event": "pip-control"})),
            DrainItem::Unknown
        );
        assert_eq!(parse_drain_item(&json!({"event": "load"})), DrainItem::Load);
    }

    #[test]
    fn titlebar_module_shape_and_variant_gating() {
        use super::super::player_webview::PIP_TITLEBAR_JS;
        // Module shape (verified on every platform via the source const):
        // bar container creation + padding offset + three window buttons.
        for needle in [
            "__sb_pip_bar__",
            "createElement(\"div\")",
            "var BAR_H = 32",
            "paddingTop",
            "sb-pip",
            "pip-control",
            "\"minimize\"",
            "toggle-maximize",
            "\"close\"",
            "__sb_q",
        ] {
            assert!(
                PIP_TITLEBAR_JS.contains(needle),
                "titlebar module missing {needle}"
            );
        }
        assert!(
            PIP_TITLEBAR_JS.contains("e.source !== window"),
            "sb-pip relay must require same-frame source"
        );
        assert!(
            PIP_TITLEBAR_JS.contains("__sb_pip_maximized"),
            "tick must re-apply maximized icon state"
        );
        let player = hook_js_with_hosts(false, true);
        assert!(
            !player.contains("sb-pip") && !player.contains("__sb_pip_bar__"),
            "player hook must never carry the titlebar module"
        );
        assert!(
            player.contains("__sb_q"),
            "player hook keeps its drain queue"
        );
        let pip = hook_js_with_hosts(true, true);
        #[cfg(target_os = "linux")]
        {
            // Linux: native decorations only, no custom bar appended.
            assert!(
                !pip.contains("sb-pip"),
                "linux pip hook must not append the titlebar module"
            );
            assert_eq!(pip, player);
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert!(
                pip.ends_with(PIP_TITLEBAR_JS),
                "pip hook must END with the titlebar module (suffix order pinned)"
            );
            assert!(pip.contains("sb-pip"));
            assert!(pip.contains("__sb_pip_bar__"));
            assert!(pip.contains("pip-control"));
        }
    }

    #[test]
    fn tweaks_url_tracks_finished_per_epoch_and_rolls_back() {
        let state = PipState::new();
        {
            let mut inner = state.lock();
            inner.tweaks_opened_host = Some("aether.ist".to_string());
            inner.tweaks_last_log = Some("applied:aether.ist:1:tc=none".to_string());
        }
        record_tweaks_url_for_epoch(&state, 0, "https://ads.example.com/x");
        assert_eq!(
            state.tweaks_url(),
            None,
            "cross-host Finished rejected by opened-host guard"
        );
        record_tweaks_url_for_epoch(&state, 0, "https://aether.ist/m/1");
        assert_eq!(
            state.tweaks_url().as_deref(),
            Some("https://aether.ist/m/1")
        );
        let snap = state.reuse_snapshot();
        state.begin_reuse_epoch("s".to_string(), "t".to_string());
        assert_eq!(state.tweaks_url(), None, "new epoch starts untracked");
        assert_eq!(
            state.lock().tweaks_last_log,
            None,
            "new epoch clears tweaks_last_log"
        );
        assert_eq!(
            state.lock().tweaks_opened_host,
            None,
            "new epoch clears opened host (open path re-sets it)"
        );
        record_tweaks_url_for_epoch(&state, 0, "https://old.example/");
        assert_eq!(state.tweaks_url(), None, "stale generation ignored");
        // The open path re-sets the opened host for the new epoch
        // before navigating (see open_pip_blocking reuse branch).
        state.lock().tweaks_opened_host = Some("vidnest.fun".to_string());
        record_tweaks_url_for_epoch(&state, 1, "https://ads.example.com/x");
        assert_eq!(
            state.tweaks_url(),
            None,
            "cross-host Finished rejected in the new epoch too"
        );
        record_tweaks_url_for_epoch(&state, 1, "https://vidnest.fun/e/1");
        assert_eq!(
            state.tweaks_url().as_deref(),
            Some("https://vidnest.fun/e/1")
        );
        state.rollback_reuse_epoch(snap);
        assert_eq!(
            state.tweaks_url().as_deref(),
            Some("https://aether.ist/m/1"),
            "rollback restores the still-current document's tracked URL"
        );
        assert_eq!(
            state.lock().tweaks_last_log.as_deref(),
            Some("applied:aether.ist:1:tc=none"),
            "rollback restores tweaks_last_log"
        );
        assert_eq!(
            state.lock().tweaks_opened_host.as_deref(),
            Some("aether.ist"),
            "rollback restores tweaks_opened_host"
        );
    }

    #[test]
    fn reuse_epoch_bumps_generation_rearms_gate_clears_stream() {
        let state = PipState::new();
        let gate = state.epoch().1;
        gate.store(true, Ordering::SeqCst);
        {
            let mut inner = state.lock();
            inner.meta.insert(
                "https://cdn.example.com/a.m3u8".to_string(),
                sanitize_stream_meta("https://ref.example.com/", "https://ref.example.com", "UA"),
            );
            inner.progress = Some(super::super::player_webview::Progress {
                current_time: 12.0,
                duration: 100.0,
                paused: false,
            });
            inner.blocked_count = 5;
            inner.source_id = Some("vidfast".to_string());
            inner.last_maximized = true;
        }
        let generation =
            state.begin_reuse_epoch("vidnest".to_string(), "Show - Pop-out".to_string());
        assert_eq!(generation, 1);
        assert_eq!(
            state.lock().window_generation,
            0,
            "reuse bumps only the drain epoch, never the window generation"
        );
        assert!(
            !state.epoch().1.load(Ordering::SeqCst),
            "new epoch gate starts disarmed (fresh Arc per epoch)"
        );
        assert!(
            !Arc::ptr_eq(&gate, &state.epoch().1),
            "prior document's gate Arc is orphaned by the epoch change"
        );
        let inner = state.lock();
        assert!(inner.meta.is_empty() && inner.progress.is_none());
        assert_eq!(inner.blocked_count, 0);
        assert_eq!(inner.source_id.as_deref(), Some("vidnest"));
        assert!(
            inner.last_maximized,
            "maximized is window-scoped and survives reuse"
        );
    }

    #[test]
    fn duplicate_label_err_detection() {
        assert!(is_duplicate_label_err(
            "create pip window: Window with label pip already exists"
        ));
        assert!(is_duplicate_label_err("DUPLICATE label"));
        assert!(!is_duplicate_label_err("create pip window: io error"));
        assert!(!is_duplicate_label_err("pip window creation timed out"));
    }

    #[test]
    fn closed_emit_claimed_once_per_generation() {
        let state = PipState::new();
        assert!(claim_closed_emit(&state, 0));
        assert!(
            !claim_closed_emit(&state, 0),
            "second claim for same generation is a no-op"
        );
        assert!(claim_closed_emit(&state, 1));
    }

    #[test]
    fn maximized_transition_only_on_change() {
        assert_eq!(maximized_transition(false, true), Some(true));
        assert_eq!(maximized_transition(true, false), Some(false));
        assert_eq!(maximized_transition(false, false), None);
        assert_eq!(maximized_transition(true, true), None);
    }

    #[test]
    fn take_pip_generation_guard_and_clear() {
        let state = PipState::new();
        {
            let mut inner = state.lock();
            inner.source_id = Some("vidfast".to_string());
            inner.blocked_count = 3;
            inner.last_maximized = true;
        }
        assert!(take_pip(&state, Some(99)).is_none());
        {
            let inner = state.lock();
            assert_eq!(inner.source_id.as_deref(), Some("vidfast"));
            assert_eq!(inner.blocked_count, 3);
        }
        let taken = take_pip(&state, Some(0)).expect("current generation takes");
        assert!(taken.is_empty());
        {
            let inner = state.lock();
            assert_eq!(inner.generation, 1);
            assert_eq!(inner.window_generation, 1, "take bumps window generation");
            assert!(inner.source_id.is_none());
            assert_eq!(inner.blocked_count, 0);
            assert!(!inner.last_maximized);
        }
        assert!(
            take_pip(&state, Some(0)).is_none(),
            "stale take must stay a no-op"
        );
    }

    #[test]
    fn gate_epoch_isolation_late_finished_ignored() {
        let state = PipState::new();
        let gate0 = state.epoch().1;
        finish_gate_for_epoch(&state, 0);
        assert!(gate0.load(Ordering::SeqCst));
        state.begin_reuse_epoch("s".to_string(), "t".to_string());
        let (gen1, gate1) = state.epoch();
        assert_eq!(gen1, 1);
        assert!(
            !Arc::ptr_eq(&gate0, &gate1),
            "each epoch gets its own gate Arc"
        );
        finish_gate_for_epoch(&state, 0);
        assert!(
            !gate1.load(Ordering::SeqCst),
            "late Finished from the prior document must not open the new gate"
        );
        finish_gate_for_epoch(&state, 1);
        assert!(gate1.load(Ordering::SeqCst));
    }

    #[test]
    fn reuse_rollback_restores_identity_and_arms_gate() {
        let state = PipState::new();
        {
            let mut inner = state.lock();
            inner.source_id = Some("vidfast".to_string());
            inner.title = Some("Old - Pop-out".to_string());
            inner.meta.insert(
                "https://cdn.example.com/a.m3u8".to_string(),
                sanitize_stream_meta("https://ref.example.com/", "https://ref.example.com", "UA"),
            );
            inner.progress = Some(super::super::player_webview::Progress {
                current_time: 3.0,
                duration: 90.0,
                paused: true,
            });
            inner.blocked_count = 4;
            inner.ready_sent = true;
            inner.load_gate.store(true, Ordering::SeqCst);
        }
        let snap = state.reuse_snapshot();
        let generation = state.begin_reuse_epoch("vidnest".to_string(), "New".to_string());
        assert_eq!(generation, 1);
        state.rollback_reuse_epoch(snap);
        let inner = state.lock();
        assert_eq!(
            inner.generation, 1,
            "generation stays bumped: stale batches keep dropping, monotonic epoch"
        );
        assert_eq!(inner.source_id.as_deref(), Some("vidfast"));
        assert_eq!(inner.title.as_deref(), Some("Old - Pop-out"));
        assert_eq!(inner.meta.len(), 1);
        assert_eq!(inner.blocked_count, 4);
        assert!(inner.progress.is_some() && inner.ready_sent);
        assert!(
            inner.load_gate.load(Ordering::SeqCst),
            "gate armed for the still-current document after failed navigate"
        );
    }

    #[test]
    fn command_close_take_captures_source_atomically() {
        let state = PipState::new();
        {
            let mut inner = state.lock();
            inner.source_id = Some("vidfast".to_string());
            inner.creating = true;
            inner.blocked_count = 9;
        }
        let (taken, emit) = take_for_command_close(&state).expect("close during creation takes");
        assert_eq!(
            taken.source_id, "vidfast",
            "source captured pre-clear, same lock hold"
        );
        assert_eq!(emit.as_deref(), Some("vidfast"));
        {
            let inner = state.lock();
            assert_eq!(
                inner.generation, 1,
                "exactly one epoch for capture+take+claim"
            );
            assert!(inner.source_id.is_none());
        }
        state.lock().creating = false;
        assert!(
            take_for_command_close(&state).is_none(),
            "idle close after the take is a no-op"
        );
    }
}
