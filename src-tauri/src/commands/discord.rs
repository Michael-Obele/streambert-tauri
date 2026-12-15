//! Discord Rich Presence IPC client — port of upstream `src/ipc/discordRpc.js`.
//!
//! Protocol: frame = uint32LE opcode + uint32LE payloadLength + JSON payload.
//! Opcodes: 0 HANDSHAKE, 1 FRAME, 2 CLOSE. A single connection-loop thread
//! owns the socket: it connects, handshakes, services reads with a 250ms
//! tick, and flushes the latest pending activity at most every 15s
//! (upstream MIN_SEND_INTERVAL_MS throttle with trailing coalesced send).
//! Set DISCORD_RPC_DEBUG to any non-empty (trimmed) value — matching
//! upstream's `!!env` check (unset/empty = disabled) — to log connection
//! steps to stderr.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CLIENT_ID: &str = "1522558650076627076";

const MIN_SEND_INTERVAL_MS: u64 = 15_000;
const RECONNECT_DELAY_MS: u64 = 15_000;
const MAX_FRAME_LEN: usize = 1_048_576;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
type PipeStream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type PipeStream = std::fs::File;
#[cfg(not(any(unix, windows)))]
type PipeStream = std::fs::File;

#[cfg(unix)]
fn connect_pipe(path: &str) -> std::io::Result<PipeStream> {
    std::os::unix::net::UnixStream::connect(path)
}

#[cfg(windows)]
fn connect_pipe(path: &str) -> std::io::Result<PipeStream> {
    // Named-pipe IPC endpoints accept a File open with read+write access.
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn connect_pipe(path: &str) -> std::io::Result<PipeStream> {
    let _ = path;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "discord ipc unsupported on this platform",
    ))
}

fn set_read_timeout_cfg(stream: &PipeStream, dur: Duration) {
    #[cfg(unix)]
    {
        let _ = stream.set_read_timeout(Some(dur));
    }
    #[cfg(not(unix))]
    {
        // Windows named-pipe File has no read timeout; reads block until
        // data/EOF. The flush tick then only runs on traffic — accepted
        // limitation of the cfg(windows) path (not compiled on Linux CI).
        let _ = (stream, dur);
    }
}

pub struct DiscordState {
    pub enabled: Arc<AtomicBool>,
    /// Bumped on every enable/disable transition. The connection loop
    /// captures its generation and exits when it changes, so a rapid
    /// disable->enable cannot leave two loops racing (re-enable race).
    pub generation: Arc<AtomicU64>,
    latest: Arc<Mutex<Option<Value>>>,
    last_sent: Arc<Mutex<Option<Instant>>>,
    thread: Mutex<Option<(u64, std::thread::JoinHandle<()>)>>,
    pub debug: bool,
}

/// Upstream: `!!process.env.DISCORD_RPC_DEBUG` — unset/empty = disabled,
/// any non-empty (trimmed) value incl. "0" = enabled.
fn debug_enabled_from_env(value: Option<&str>) -> bool {
    value.map(|v| !v.trim().is_empty()).unwrap_or(false)
}

fn should_store_handle(slot_generation: Option<u64>, my_generation: u64) -> bool {
    match slot_generation {
        None => true,
        Some(g) => my_generation > g,
    }
}

fn should_spawn_loop(
    slot_generation: Option<u64>,
    handle_finished: bool,
    current_generation: u64,
) -> bool {
    match slot_generation {
        None => true,
        Some(g) => g != current_generation || handle_finished,
    }
}

fn loop_alive(enabled: &AtomicBool, generation: &AtomicU64, mine: u64) -> bool {
    generation.load(Ordering::SeqCst) == mine && enabled.load(Ordering::SeqCst)
}

impl DiscordState {
    pub fn new() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            latest: Arc::new(Mutex::new(None)),
            last_sent: Arc::new(Mutex::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
            thread: Mutex::new(None),
            debug: debug_enabled_from_env(
                std::env::var_os("DISCORD_RPC_DEBUG")
                    .as_deref()
                    .map(|v| v.to_string_lossy().into_owned())
                    .as_deref(),
            ),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn env_nonempty(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Candidate IPC pipe/socket paths. Windows: `\\.\pipe\discord-ipc-0..9`.
/// Unix: `$XDG_RUNTIME_DIR` > `$TMPDIR` > `$TMP` > `$TEMP` > `/tmp`, each
/// with subdirs root, Vesktop flatpak xdg-run, Discord flatpak app dir, and
/// snap dir — order and subpaths ported verbatim from upstream
/// `candidatePipePaths()` (discordRpc.js:33-54).
fn candidate_pipe_paths() -> Vec<String> {
    #[cfg(windows)]
    {
        (0..10)
            .map(|i| format!(r"\\.\pipe\discord-ipc-{i}"))
            .collect()
    }
    #[cfg(not(windows))]
    {
        let base = env_nonempty("XDG_RUNTIME_DIR")
            .or_else(|| env_nonempty("TMPDIR"))
            .or_else(|| env_nonempty("TMP"))
            .or_else(|| env_nonempty("TEMP"))
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        candidate_paths_from_base(&base)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }
}

#[cfg(not(windows))]
fn candidate_paths_from_base(base: &Path) -> Vec<PathBuf> {
    let dirs = [
        base.to_path_buf(),
        base.join(".flatpak/dev.vencord.Vesktop/xdg-run"),
        base.join("app/com.discordapp.Discord"),
        base.join("snap.discord"),
    ];
    let mut out = Vec::new();
    for dir in &dirs {
        for i in 0..10 {
            out.push(dir.join(format!("discord-ipc-{i}")));
        }
    }
    out
}

fn encode_frame(op: u32, payload: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

enum FrameDecode {
    Incomplete,
    Frame(u32, Value),
    BadJson,
}

fn decode_next_frame(buffer: &mut Vec<u8>) -> FrameDecode {
    if buffer.len() < 8 {
        return FrameDecode::Incomplete;
    }
    let op = u32::from_le_bytes(buffer[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(buffer[4..8].try_into().unwrap()) as usize;
    if len > MAX_FRAME_LEN {
        buffer.clear();
        return FrameDecode::BadJson;
    }
    if buffer.len() < 8 + len {
        return FrameDecode::Incomplete;
    }
    let payload: Vec<u8> = buffer[8..8 + len].to_vec();
    buffer.drain(..8 + len);
    match serde_json::from_slice(&payload) {
        Ok(v) => FrameDecode::Frame(op, v),
        Err(_) => FrameDecode::BadJson,
    }
}

fn activity_or_null(value: &Value) -> Value {
    // Upstream: `activity: activity || null` — JS-falsy values (null,
    // false, numeric 0, "") all map to null; everything else passes through.
    if value.is_null() || *value == json!(false) {
        return Value::Null;
    }
    if let Some(n) = value.as_number() {
        if n.as_f64() == Some(0.0) {
            return Value::Null;
        }
    }
    if let Some(s) = value.as_str() {
        if s.is_empty() {
            return Value::Null;
        }
    }
    value.clone()
}

fn set_activity_value(pid: u32, activity: &Value, nonce: &str) -> Value {
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": pid, "activity": activity_or_null(activity) },
        "nonce": nonce,
    })
}

fn make_nonce(now_ms: u64, counter: u64) -> String {
    format!("{now_ms:x}{counter:x}")
}

fn sleep_reconnect(enabled: &AtomicBool, generation: &AtomicU64, mine: u64) {
    let deadline = Instant::now() + Duration::from_millis(RECONNECT_DELAY_MS);
    while loop_alive(enabled, generation, mine) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(windows)]
fn read_tick(stream: &mut PipeStream, buf: &mut [u8]) -> ReadTick {
    // UNVERIFIED on Windows — compile/logic reviewed only; cannot be
    // exercised on this Linux host. PeekNamedPipe (windows-sys 0.52,
    // Win32::System::Pipes, signature verified in vendored source) polls
    // availability with a null buffer so the loop stays responsive to
    // enable/generation changes instead of blocking forever in
    // File::read (named-pipe File has no read timeout). A normal read is
    // issued only when bytes are available.
    use std::os::windows::io::AsRawHandle;
    let mut avail: u32 = 0;
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::PeekNamedPipe(
            stream.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut avail,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return ReadTick::Failed;
    }
    if avail == 0 {
        std::thread::sleep(Duration::from_millis(25));
        return ReadTick::Blocked;
    }
    match stream.read(buf) {
        Ok(0) => ReadTick::Eof,
        Ok(n) => ReadTick::Data(n),
        Err(_) => ReadTick::Failed,
    }
}

#[cfg(not(windows))]
fn read_tick(stream: &mut PipeStream, buf: &mut [u8]) -> ReadTick {
    match stream.read(buf) {
        Ok(0) => ReadTick::Eof,
        Ok(n) => ReadTick::Data(n),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            ReadTick::Blocked
        }
        Err(_) => ReadTick::Failed,
    }
}

enum ReadTick {
    Data(usize),
    Blocked,
    Eof,
    Failed,
}

fn connection_loop(
    enabled: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    my_generation: u64,
    latest: Arc<Mutex<Option<Value>>>,
    last_sent: Arc<Mutex<Option<Instant>>>,
    debug: bool,
) {
    let log = |msg: String| {
        if debug {
            eprintln!("[discord-rpc] {msg}");
        }
    };
    while loop_alive(&enabled, &generation, my_generation) {
        // Connect: try each candidate path in order.
        let mut stream_opt: Option<PipeStream> = None;
        for path in candidate_pipe_paths() {
            if !loop_alive(&enabled, &generation, my_generation) {
                break;
            }
            match connect_pipe(&path) {
                Ok(s) => {
                    log(format!("connected to {path}"));
                    stream_opt = Some(s);
                    break;
                }
                Err(e) => {
                    // Upstream only logs non-ENOENT failures (ENOENT floods).
                    if e.kind() != std::io::ErrorKind::NotFound {
                        log(format!("failed to connect {path}: {:?}", e.kind()));
                    }
                }
            }
        }
        let Some(mut stream) = stream_opt else {
            if loop_alive(&enabled, &generation, my_generation) {
                log(format!(
                    "no connection, retrying in {RECONNECT_DELAY_MS} ms"
                ));
                sleep_reconnect(&enabled, &generation, my_generation);
            }
            continue;
        };

        set_read_timeout_cfg(&stream, Duration::from_millis(250));
        let handshake = encode_frame(OP_HANDSHAKE, &json!({ "v": 1, "client_id": CLIENT_ID }));
        let mut disconnected = stream.write_all(&handshake).is_err();
        let mut ready = false;
        let mut recv: Vec<u8> = Vec::new();

        while loop_alive(&enabled, &generation, my_generation) && !disconnected {
            // Trailing flush respecting the 15s minimum send interval.
            if ready {
                let should_send = {
                    let pending = latest.lock().unwrap_or_else(|e| e.into_inner());
                    pending.is_some()
                        && match &*last_sent.lock().unwrap_or_else(|e| e.into_inner()) {
                            None => true,
                            Some(t) => t.elapsed() >= Duration::from_millis(MIN_SEND_INTERVAL_MS),
                        }
                };
                if should_send {
                    let activity = latest
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                        .unwrap_or(Value::Null);
                    let nonce = make_nonce(now_ms(), NONCE_COUNTER.fetch_add(1, Ordering::SeqCst));
                    let frame = encode_frame(
                        OP_FRAME,
                        &set_activity_value(std::process::id(), &activity, &nonce),
                    );
                    match stream.write_all(&frame) {
                        Ok(()) => {
                            *last_sent.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(Instant::now());
                            log("sent SET_ACTIVITY".to_string());
                        }
                        Err(_) => disconnected = true,
                    }
                }
            }

            let mut chunk = [0u8; 8192];
            match read_tick(&mut stream, &mut chunk) {
                ReadTick::Data(n) => {
                    recv.extend_from_slice(&chunk[..n]);
                    loop {
                        match decode_next_frame(&mut recv) {
                            FrameDecode::Incomplete => break,
                            FrameDecode::BadJson => {
                                log("failed to parse frame".to_string());
                                continue;
                            }
                            FrameDecode::Frame(op, obj) => {
                                let cmd = obj.get("cmd");
                                let evt = obj.get("evt");
                                log(format!(
                                    "received frame op={op} cmd={} evt={}",
                                    cmd.and_then(|v| v.as_str()).unwrap_or(""),
                                    evt.and_then(|v| v.as_str()).unwrap_or("")
                                ));
                                if op == OP_FRAME
                                    && cmd == Some(&json!("DISPATCH"))
                                    && evt == Some(&json!("READY"))
                                {
                                    ready = true;
                                }
                            }
                        }
                    }
                }
                ReadTick::Blocked => {
                    // Tick: loop back to flush / generation checks.
                }
                ReadTick::Eof | ReadTick::Failed => disconnected = true,
            }
        }

        if loop_alive(&enabled, &generation, my_generation) {
            log("socket closed or errored".to_string());
            sleep_reconnect(&enabled, &generation, my_generation);
        }
    }
}

fn apply_enabled(state: &DiscordState, enabled: bool) {
    let prev = state.enabled.swap(enabled, Ordering::SeqCst);
    if prev == enabled {
        return;
    }
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    if enabled {
        let (needs_spawn, stale_handle) = {
            let mut slot = state.thread.lock().unwrap_or_else(|e| e.into_inner());
            let (slot_generation, finished) = match &*slot {
                None => (None, true),
                Some((g, h)) => (Some(*g), h.is_finished()),
            };
            if should_spawn_loop(slot_generation, finished, generation) {
                (true, slot.take().map(|(_, h)| h))
            } else {
                (false, None)
            }
        };
        if needs_spawn {
            // Reap the stale-generation loop first (bounded: it checks
            // generation/enabled on every tick) so two loops never race.
            if let Some(handle) = stale_handle {
                let _ = handle.join();
            }
            let enabled_arc = state.enabled.clone();
            let generation_arc = state.generation.clone();
            let latest_arc = state.latest.clone();
            let last_sent_arc = state.last_sent.clone();
            let debug = state.debug;
            let handle = std::thread::spawn(move || {
                connection_loop(
                    enabled_arc,
                    generation_arc,
                    generation,
                    latest_arc,
                    last_sent_arc,
                    debug,
                )
            });
            // Store our handle only if no newer generation claimed the
            // slot during the join/spawn window (rapid toggle): a newer
            // loop's handle must never be overwritten by ours. If a newer
            // generation already occupies the slot, drop our handle
            // without joining — our loop exits via its generation guard
            // on its next tick check.
            let mut slot = state.thread.lock().unwrap_or_else(|e| e.into_inner());
            let slot_generation = slot.as_ref().map(|(g, _)| *g);
            if should_store_handle(slot_generation, generation) {
                *slot = Some((generation, handle));
            } else {
                drop(handle);
            }
        }
    } else {
        // Upstream setEnabled(false): clear pending activity; the loop
        // thread observes the generation change / enabled=false and exits.
        if let Ok(mut pending) = state.latest.lock() {
            *pending = None;
        }
    }
}

/// Stop the connection loop and join it (used by reset_app). Idempotent.
pub(crate) fn stop_discord_rpc(state: &DiscordState) {
    apply_enabled(state, false);
    let handle = state
        .thread
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .map(|(_, h)| h);
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

#[tauri::command]
pub fn discord_rpc_set_enabled(state: tauri::State<'_, DiscordState>, enabled: bool) {
    apply_enabled(&state, enabled);
}

#[tauri::command]
pub fn discord_rpc_update_activity(state: tauri::State<'_, DiscordState>, activity: Value) {
    if !state.enabled.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(mut pending) = state.latest.lock() {
        *pending = Some(activity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_frame_golden_layout() {
        let frame = encode_frame(OP_HANDSHAKE, &json!({ "v": 1, "client_id": CLIENT_ID }));
        // Literal payload bytes written by hand from the protocol spec,
        // independent of the production serde construction path below is
        // compared against (serde_json preserve_order: v, then client_id).
        let expected_payload: &[u8] = br#"{"v":1,"client_id":"1522558650076627076"}"#;
        let expected_payload = expected_payload.to_vec();
        assert_eq!(frame.len(), 8 + expected_payload.len());
        assert_eq!(&frame[0..4], &[0, 0, 0, 0], "opcode 0 HANDSHAKE LE");
        assert_eq!(
            &frame[4..8],
            &(expected_payload.len() as u32).to_le_bytes(),
            "payload length LE"
        );
        assert_eq!(&frame[8..], expected_payload.as_slice());
        assert_eq!(CLIENT_ID, "1522558650076627076");
    }

    #[test]
    fn activity_frame_wrap_and_null_clear() {
        let value = set_activity_value(4242, &json!({"details": "x"}), "nonce123");
        assert_eq!(
            value,
            json!({
                "cmd": "SET_ACTIVITY",
                "args": { "pid": 4242, "activity": { "details": "x" } },
                "nonce": "nonce123",
            })
        );
        let cleared = set_activity_value(7, &Value::Null, "n");
        assert_eq!(cleared["args"]["activity"], Value::Null);
        assert_eq!(cleared["args"]["pid"], json!(7));
        // JS-falsy mapping beyond null: false, numeric 0, "" -> null;
        // everything else passes through (incl. empty array/object).
        assert_eq!(
            set_activity_value(1, &json!(false), "n")["args"]["activity"],
            Value::Null
        );
        assert_eq!(
            set_activity_value(1, &json!(0), "n")["args"]["activity"],
            Value::Null
        );
        assert_eq!(
            set_activity_value(1, &json!(0.0), "n")["args"]["activity"],
            Value::Null
        );
        assert_eq!(
            set_activity_value(1, &json!(""), "n")["args"]["activity"],
            Value::Null
        );
        assert_eq!(
            set_activity_value(1, &json!(1), "n")["args"]["activity"],
            json!(1)
        );
        assert_eq!(
            set_activity_value(1, &json!("x"), "n")["args"]["activity"],
            json!("x")
        );
        assert_eq!(
            set_activity_value(1, &json!([]), "n")["args"]["activity"],
            json!([])
        );
    }

    #[test]
    fn encode_frame_activity_golden_header() {
        let value = set_activity_value(1, &json!({"details": "hi"}), "abc");
        let frame = encode_frame(OP_FRAME, &value);
        assert_eq!(&frame[0..4], &1u32.to_le_bytes());
        let len = u32::from_le_bytes(frame[4..8].try_into().unwrap()) as usize;
        assert_eq!(len, frame.len() - 8);
        let decoded: Value = serde_json::from_slice(&frame[8..]).unwrap();
        assert_eq!(decoded, value);
    }

    #[test]
    fn decode_frames_incremental_and_bad_json() {
        let f1 = encode_frame(0, &json!({"v": 1}));
        let f2 = encode_frame(1, &json!({"cmd": "PING"}));
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(&f1[..5]);
        assert!(matches!(
            decode_next_frame(&mut buf),
            FrameDecode::Incomplete
        ));
        buf.extend_from_slice(&f1[5..]);
        buf.extend_from_slice(&f2);
        match decode_next_frame(&mut buf) {
            FrameDecode::Frame(op, obj) => {
                assert_eq!(op, 0);
                assert_eq!(obj, json!({"v": 1}));
            }
            _ => panic!("expected first frame"),
        }
        match decode_next_frame(&mut buf) {
            FrameDecode::Frame(op, obj) => {
                assert_eq!(op, 1);
                assert_eq!(obj["cmd"], json!("PING"));
            }
            _ => panic!("expected second frame"),
        }
        assert!(buf.is_empty());
        // Bad JSON payload is consumed and reported, not fatal.
        let mut bad: Vec<u8> = Vec::new();
        bad.extend_from_slice(&9u32.to_le_bytes());
        bad.extend_from_slice(&3u32.to_le_bytes());
        bad.extend_from_slice(b"xxx");
        assert!(matches!(decode_next_frame(&mut bad), FrameDecode::BadJson));
        assert!(bad.is_empty());
    }

    #[test]
    fn make_nonce_deterministic_shape() {
        assert_eq!(make_nonce(0, 0), "00");
        assert_eq!(make_nonce(255, 16), "ff10");
        assert!(!make_nonce(123, 1).is_empty());
    }

    #[cfg(not(windows))]
    #[test]
    fn candidate_paths_from_base_order() {
        let paths = candidate_paths_from_base(Path::new("/tmp/xdg"));
        assert_eq!(paths.len(), 40);
        assert_eq!(paths[0], PathBuf::from("/tmp/xdg/discord-ipc-0"));
        assert_eq!(paths[9], PathBuf::from("/tmp/xdg/discord-ipc-9"));
        assert_eq!(
            paths[10],
            PathBuf::from("/tmp/xdg/.flatpak/dev.vencord.Vesktop/xdg-run/discord-ipc-0")
        );
        assert_eq!(
            paths[20],
            PathBuf::from("/tmp/xdg/app/com.discordapp.Discord/discord-ipc-0")
        );
        assert_eq!(
            paths[30],
            PathBuf::from("/tmp/xdg/snap.discord/discord-ipc-0")
        );
        assert_eq!(
            paths[39],
            PathBuf::from("/tmp/xdg/snap.discord/discord-ipc-9")
        );
    }

    #[cfg(windows)]
    #[test]
    fn candidate_paths_windows_pipes() {
        let paths = candidate_pipe_paths();
        assert_eq!(paths.len(), 10);
        assert_eq!(paths[0], r"\\.\pipe\discord-ipc-0");
        assert_eq!(paths[9], r"\\.\pipe\discord-ipc-9");
    }
    #[test]
    fn should_store_handle_cases() {
        assert!(should_store_handle(None, 5));
        assert!(should_store_handle(Some(4), 5));
        assert!(!should_store_handle(Some(5), 5));
        assert!(!should_store_handle(Some(6), 5));
    }

    #[test]
    fn should_spawn_loop_cases() {
        assert!(should_spawn_loop(None, true, 5));
        assert!(should_spawn_loop(None, false, 5));
        assert!(!should_spawn_loop(Some(5), false, 5));
        assert!(should_spawn_loop(Some(5), true, 5));
        assert!(should_spawn_loop(Some(4), false, 5));
    }

    #[test]
    fn debug_env_enabled_cases() {
        assert!(!debug_enabled_from_env(None));
        assert!(!debug_enabled_from_env(Some("")));
        assert!(!debug_enabled_from_env(Some("   ")));
        assert!(debug_enabled_from_env(Some("0")));
        assert!(debug_enabled_from_env(Some("1")));
    }

    #[test]
    fn stop_discord_rpc_disables_and_joins() {
        let state = DiscordState::new();
        apply_enabled(&state, true);
        assert!(state.enabled.load(Ordering::SeqCst));
        {
            let mut latest = state.latest.lock().unwrap();
            *latest = Some(json!({"details": "x"}));
        }
        let gen_before = state.generation.load(Ordering::SeqCst);
        stop_discord_rpc(&state);
        assert!(!state.enabled.load(Ordering::SeqCst));
        assert!(state.generation.load(Ordering::SeqCst) > gen_before);
        assert!(state.latest.lock().unwrap().is_none());
        assert!(state.thread.lock().unwrap().is_none());
        stop_discord_rpc(&state);
    }
}
