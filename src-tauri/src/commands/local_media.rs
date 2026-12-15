//! Local media server (M3): serves files already inside known download
//! folders to the embedded webview player over loopback HTTP with Range
//! support. Token-keyed only: the URL carries an opaque uuid, never a
//! filesystem path, so traversal is impossible by construction.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::State;

use crate::commands::downloads::DownloadsState;

/// One minted media URL: the canonical file path at mint time, the
/// download-root snapshot taken at mint, and the mint instant (TTL/cap).
#[derive(Clone, Debug)]
pub struct TokenEntry {
    pub path: PathBuf,
    pub roots: Vec<PathBuf>,
    pub minted: Instant,
}

type TokenMap = Arc<Mutex<HashMap<String, TokenEntry>>>;

const TOKEN_TTL: Duration = Duration::from_secs(3600);
const TOKEN_CAP: usize = 256;
const MAX_CONCURRENT_HANDLERS: usize = 16;

/// Insert a token, evicting the oldest-minted entry when at capacity.
fn insert_token(map: &mut HashMap<String, TokenEntry>, token: String, entry: TokenEntry) {
    if !map.contains_key(&token) && map.len() >= TOKEN_CAP {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, e)| e.minted)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(token, entry);
}

fn token_age(now: Instant, minted: Instant) -> Duration {
    if now >= minted {
        now.duration_since(minted)
    } else {
        Duration::ZERO
    }
}

/// Look up a token with a SLIDING TTL: every successful lookup refreshes
/// minted=now, so range requests during long playback keep the token alive
/// (an absolute TTL 404s mid-playback after 1 h). The 256-entry cap evicts
/// oldest-minted, which under sliding refresh is least-recently-used.
/// Expired entries are evicted (404). Time is injected for tests.
fn lookup_token_at(
    map: &mut HashMap<String, TokenEntry>,
    token: &str,
    now: Instant,
) -> Option<TokenEntry> {
    let entry = map.get(token)?.clone();
    if token_age(now, entry.minted) > TOKEN_TTL {
        map.remove(token);
        return None;
    }
    let refreshed = TokenEntry {
        minted: now,
        ..entry
    };
    map.insert(token.to_string(), refreshed.clone());
    Some(refreshed)
}

fn lookup_token(map: &mut HashMap<String, TokenEntry>, token: &str) -> Option<TokenEntry> {
    lookup_token_at(map, token, Instant::now())
}

/// Mint-time allowance: inside a download root, OR exactly a known file.
pub fn file_allowed(file: &Path, roots: &[PathBuf], exact_files: &[PathBuf]) -> bool {
    is_inside_roots(file, roots) || exact_files.iter().any(|f| f == file)
}

/// Serve-time revalidation + open, atomic against check-to-open TOCTOU:
/// canonicalize the stored path NOW (a swapped symlink escaping the roots
/// must not be served), require an existing regular file and containment
/// (snapshot root, or still exactly the mint-time canonical path for the
/// exact-known-file allowance), then OPEN the canonical path and return
/// the handle with its length. Serving reads only from this handle — the
/// path is never reopened by name after validation.
fn open_serving_file(stored: &Path, roots: &[PathBuf]) -> Option<(PathBuf, std::fs::File, u64)> {
    let canon = stored.canonicalize().ok()?;
    if !canon.is_file() {
        return None;
    }
    if !(is_inside_roots(&canon, roots) || canon == stored) {
        return None;
    }
    let file = std::fs::File::open(&canon).ok()?;
    let len = file.metadata().ok()?.len();
    Some((canon, file, len))
}

#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub port: u16,
}

pub struct LocalMediaState {
    tokens: TokenMap,
    server: OnceLock<ServerInfo>,
    start_lock: Mutex<()>,
}

impl LocalMediaState {
    pub fn new() -> Self {
        Self {
            tokens: Arc::new(Mutex::new(HashMap::new())),
            server: OnceLock::new(),
            start_lock: Mutex::new(()),
        }
    }

    fn lock_tokens(&self) -> std::sync::MutexGuard<'_, HashMap<String, TokenEntry>> {
        self.tokens.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Start the loopback server on first use; subsequent calls reuse the
    /// bound port. Bind failure leaves the OnceLock unset so a later call
    /// may retry.
    pub fn ensure_server(&self) -> Result<u16, String> {
        if let Some(info) = self.server.get() {
            return Ok(info.port);
        }
        // OnceLock::get_or_try_init is unstable; guard first-init with a
        // mutex instead. Bind failure leaves the OnceLock unset (retryable).
        let _guard = self.start_lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(info) = self.server.get() {
            return Ok(info.port);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("local media server bind failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("local media server addr failed: {e}"))?
            .port();
        let tokens = Arc::clone(&self.tokens);
        std::thread::spawn(move || serve_loop(listener, tokens));
        match self.server.set(ServerInfo { port }) {
            Ok(()) => Ok(port),
            Err(_) => Ok(self.server.get().map(|i| i.port).unwrap_or(port)),
        }
    }
}

impl Default for LocalMediaState {
    fn default() -> Self {
        Self::new()
    }
}

/// Component-wise containment: true when the canonical file path equals a
/// root or sits under it. Path::starts_with compares whole components, so
/// "/dl2/movie.mp4" is not inside "/dl".
pub fn is_inside_roots(file: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| file.starts_with(root))
}

/// Parse a single-range Range header against a file length.
///
/// Returns Some((start, end)) inclusive. Invalid input (unparseable numbers,
/// end < start, suffix 0, start at/past EOF, or a multi-range list) returns
/// None, meaning "ignore the header and serve the full document with 200".
/// That is the documented choice for this server: webview media elements
/// tolerate a 200 full response, and clamping/ignoring keeps the parser
/// total (no partial-error surface).
pub fn parse_range(header: Option<&str>, len: u64) -> Option<(u64, u64)> {
    let header = header?;
    let header = header.trim();
    if header.is_empty() || len == 0 {
        return None;
    }
    let spec = header.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None; // multi-range: ignore header, serve full document
    }
    let mut parts = spec.splitn(2, '-');
    let start_s = parts.next()?.trim();
    let end_s = parts.next()?.trim();
    if parts.next().is_some() {
        return None;
    }
    if start_s.is_empty() && end_s.is_empty() {
        return None;
    }
    if start_s.is_empty() {
        // Suffix range: last N bytes; N > len clamps to the whole file.
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = len.saturating_sub(suffix);
        return Some((start, len - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= len {
        return None; // invalid for this file: ignore header, serve 200
    }
    if end_s.is_empty() {
        return Some((start, len - 1));
    }
    let end: u64 = end_s.parse().ok()?;
    if end < start {
        return None;
    }
    Some((start, end.min(len - 1)))
}

/// Content-Type by file extension. Known media containers get their media
/// type (webview <video> refuses bare octet-stream for some containers);
/// everything else is application/octet-stream.
pub fn content_type_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "ts" => "video/mp2t",
        "avi" => "video/x-msvideo",
        "m3u8" => "application/vnd.apple.mpegurl",
        _ => "application/octet-stream",
    }
}

fn serve_loop(listener: TcpListener, tokens: TokenMap) {
    let counter = Arc::new(AtomicUsize::new(0));
    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                // Cap BEFORE spawn (single check point): excess connections
                // are closed immediately without spawning a handler thread.
                // The guard moves into the handler and releases on drop.
                let guard = match ConnGuard::try_acquire(&counter) {
                    Some(g) => g,
                    None => continue, // stream drops here -> closed
                };
                let tokens = Arc::clone(&tokens);
                std::thread::spawn(move || {
                    let _guard = guard;
                    handle_conn(stream, &tokens);
                });
            }
            Err(_) => continue,
        }
    }
}

const MAX_HEADER_BYTES: usize = 8192;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Absolute deadline for reading the full request header, from accept.
const HEADER_DEADLINE: Duration = Duration::from_secs(5);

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

fn write_response(stream: &mut TcpStream, head: &str) {
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.flush();
}

fn not_found(stream: &mut TcpStream) {
    write_response(
        stream,
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
    );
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

fn handle_conn(mut stream: TcpStream, tokens: &TokenMap) {
    // Concurrency slot was acquired in serve_loop before spawn (ConnGuard
    // owned by this thread); no in-handler check (single check point).
    let header_deadline = Instant::now() + HEADER_DEADLINE;
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let headers = match read_headers(&mut stream, header_deadline) {
        Some(h) => h,
        None => return,
    };
    let mut lines = headers.lines();
    let request_line = lines.next().unwrap_or("");
    let mut rl = request_line.split_whitespace();
    let method = rl.next().unwrap_or("");
    let target = rl.next().unwrap_or("");
    let path_only = target.split('?').next().unwrap_or("");
    let token_opt = path_only.strip_prefix("/f/");
    let token = match token_opt {
        Some(t) if !t.is_empty() && !t.contains('/') => t,
        _ => {
            not_found(&mut stream);
            return;
        }
    };
    if method != "GET" && method != "HEAD" {
        not_found(&mut stream);
        return;
    }
    let entry = {
        let mut map = tokens.lock().unwrap_or_else(|p| p.into_inner());
        lookup_token(&mut map, token)
    };
    let entry = match entry {
        Some(e) => e,
        None => {
            not_found(&mut stream);
            return;
        }
    };
    // Serve-time revalidation + open in one step (no check-to-open TOCTOU):
    // a symlink swapped in after mint escaping the snapshot roots is
    // refused (404); serving reads only from the returned handle.
    let (file_path, mut file, len) = match open_serving_file(&entry.path, &entry.roots) {
        Some(v) => v,
        None => {
            not_found(&mut stream);
            return;
        }
    };
    let range_header: Option<String> = lines.find_map(|line| {
        let mut kv = line.splitn(2, ':');
        let name = kv.next()?.trim();
        if name.eq_ignore_ascii_case("range") {
            kv.next().map(|v| v.trim().to_string())
        } else {
            None
        }
    });
    let ctype = content_type_for(&file_path);
    let (status, range_desc, start, count) = match parse_range(range_header.as_deref(), len) {
        Some((s, e)) => (
            "206 Partial Content",
            format!("Content-Range: bytes {s}-{e}/{len}\r\n"),
            s,
            e - s + 1,
        ),
        None => ("200 OK", String::new(), 0, len),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {count}\r\nAccept-Ranges: bytes\r\n{range_desc}Connection: close\r\n\r\n"
    );
    write_response(&mut stream, &head);
    if method == "HEAD" || count == 0 {
        return;
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut remaining = count;
    let mut buf = [0u8; 8192];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                remaining -= n as u64;
            }
            Err(_) => break,
        }
    }
    let _ = stream.flush();
}

/// Mint a loopback URL for a file inside a known download folder.
/// The file must exist and canonicalize inside one of the download roots
/// (entry downloadPath values only) OR be exactly a known download file
/// (entry filePath / subtitlePaths[].path); otherwise Err. The server is
/// started BEFORE the token is inserted, and the token snapshots the roots
/// at mint for serve-time revalidation.
#[tauri::command]
pub fn local_media_url(
    state: State<'_, LocalMediaState>,
    downloads: State<'_, DownloadsState>,
    path: String,
) -> Result<String, String> {
    let canonical = Path::new(&path)
        .canonicalize()
        .map_err(|e| format!("file not found: {e}"))?;
    let metadata = std::fs::metadata(&canonical).map_err(|e| format!("file not found: {e}"))?;
    if !metadata.is_file() {
        return Err("not a file".to_string());
    }
    let roots = downloads.known_download_roots();
    let exact_files = downloads.known_download_files();
    if !file_allowed(&canonical, &roots, &exact_files) {
        return Err("file is outside download folders".to_string());
    }
    let port = state.ensure_server()?;
    let token = uuid::Uuid::new_v4().to_string();
    let entry = TokenEntry {
        path: canonical,
        roots,
        minted: Instant::now(),
    };
    insert_token(&mut state.lock_tokens(), token.clone(), entry);
    Ok(format!("http://127.0.0.1:{port}/f/{token}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpStream as TestStream;
    use std::time::SystemTime as StdSystemTime;

    #[test]
    fn parse_range_table() {
        // (header, len, expected inclusive range)
        let cases: Vec<(Option<&str>, u64, Option<(u64, u64)>)> = vec![
            (Some("bytes=0-99"), 200, Some((0, 99))),
            (Some("bytes=100-"), 200, Some((100, 199))),
            (Some("bytes=-50"), 200, Some((150, 199))),
            (Some("bytes=-999"), 200, Some((0, 199))), // suffix > len clamps
            (Some("bytes=0-9999"), 200, Some((0, 199))), // end clamps
            (Some("bytes=199-199"), 200, Some((199, 199))),
            (Some("bytes=200-"), 200, None), // start == len: ignore header
            (Some("bytes=500-600"), 200, None), // start past EOF
            (Some("bytes=90-10"), 200, None), // end < start
            (Some("bytes=-0"), 200, None),   // zero suffix invalid
            (Some("bytes=-"), 200, None),
            (Some("bytes="), 200, None),
            (Some("bytes=abc-def"), 200, None),
            (Some("bytes=0-10,20-30"), 200, None), // multi-range ignored
            (Some("items=0-10"), 200, None),
            (Some("garbage"), 200, None),
            (None, 200, None),
            (Some("bytes=0-0"), 1, Some((0, 0))),
            (Some("bytes=0-"), 0, None), // empty file
        ];
        for (header, len, expected) in cases {
            assert_eq!(
                parse_range(header, len),
                expected,
                "parse_range({header:?}, {len})"
            );
        }
    }

    #[test]
    fn content_type_mapping() {
        assert_eq!(content_type_for(Path::new("a.mp4")), "video/mp4");
        assert_eq!(content_type_for(Path::new("a.m4v")), "video/mp4");
        assert_eq!(content_type_for(Path::new("a.webm")), "video/webm");
        assert_eq!(content_type_for(Path::new("a.mov")), "video/quicktime");
        assert_eq!(content_type_for(Path::new("a.MP4")), "video/mp4");
        assert_eq!(content_type_for(Path::new("a.mkv")), "video/x-matroska");
        assert_eq!(content_type_for(Path::new("a.ts")), "video/mp2t");
        assert_eq!(content_type_for(Path::new("a.avi")), "video/x-msvideo");
        assert_eq!(
            content_type_for(Path::new("a.m3u8")),
            "application/vnd.apple.mpegurl"
        );
        assert_eq!(
            content_type_for(Path::new("a.txt")),
            "application/octet-stream"
        );
        assert_eq!(
            content_type_for(Path::new("noext")),
            "application/octet-stream"
        );
    }

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "streambert_media_{}_{}_{}",
            tag,
            std::process::id(),
            StdSystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn inside_root_check_cases() {
        let base = test_dir("roots");
        let root = base.join("dl");
        let sibling = base.join("dl2");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let roots = vec![root.canonicalize().unwrap()];
        // Canonicalize a real file to compare like production does.
        std::fs::write(root.join("sub").join("movie.mp4"), b"x").unwrap();
        let inside_c = root.join("sub").join("movie.mp4").canonicalize().unwrap();
        assert!(is_inside_roots(&inside_c, &roots));
        assert!(is_inside_roots(&roots[0], &roots)); // root itself counts
        let outside = sibling.join("movie.mp4");
        std::fs::write(&outside, b"x").unwrap();
        let outside_c = outside.canonicalize().unwrap();
        assert!(!is_inside_roots(&outside_c, &roots)); // sibling prefix dl2 vs dl
        assert!(!is_inside_roots(&base.canonicalize().unwrap(), &roots)); // parent
        assert!(!is_inside_roots(&inside_c, &[]));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn integration_range_get_and_head() {
        let dir = test_dir("serve");
        let file = dir.join("clip.mp4");
        std::fs::write(&file, b"0123456789abcdef").unwrap();
        let served_canon = file.canonicalize().unwrap();
        let tokens: TokenMap = Arc::new(Mutex::new(HashMap::from([(
            "testtoken".to_string(),
            TokenEntry {
                path: served_canon,
                roots: vec![dir.canonicalize().unwrap()],
                minted: Instant::now(),
            },
        )])));
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral");
        let port = listener.local_addr().unwrap().port();
        let server_tokens = Arc::clone(&tokens);
        std::thread::spawn(move || serve_loop(listener, server_tokens));

        // Range GET -> 206 with exact slice.
        let mut stream = TestStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(b"GET /f/testtoken HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=4-9\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        assert!(response.starts_with("HTTP/1.1 206"), "got: {response}");
        assert!(
            response.contains("Content-Range: bytes 4-9/16"),
            "got: {response}"
        );
        assert!(response.contains("Content-Length: 6"), "got: {response}");
        assert!(response.contains("video/mp4"), "got: {response}");
        assert!(response.ends_with("456789"), "got: {response}");

        // HEAD -> headers only, full length.
        let mut stream = TestStream::connect(("127.0.0.1", port)).expect("connect 2");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(
                b"HEAD /f/testtoken HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read head response");
        assert!(response.starts_with("HTTP/1.1 200"), "got: {response}");
        assert!(response.contains("Content-Length: 16"), "got: {response}");
        assert!(response.contains("Accept-Ranges: bytes"), "got: {response}");
        assert!(
            !response.contains("0123456789abcdef"),
            "HEAD must have no body: {response}"
        );

        // Unknown token -> 404.
        let mut stream = TestStream::connect(("127.0.0.1", port)).expect("connect 3");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(b"GET /f/nope HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read 404 response");
        assert!(response.starts_with("HTTP/1.1 404"), "got: {response}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_allowed_narrowing_cases() {
        // Roots are downloadPath dirs ONLY; exact known files may sit outside.
        let root = PathBuf::from("/dl");
        let exact = vec![PathBuf::from("/other/movie.mp4")];
        assert!(file_allowed(
            Path::new("/dl/movie.mp4"),
            std::slice::from_ref(&root),
            &exact
        ));
        assert!(file_allowed(
            Path::new("/other/movie.mp4"),
            std::slice::from_ref(&root),
            &exact
        )); // exact file
        // Parent tree of an exact file is NOT granted by exactness.
        assert!(!file_allowed(
            Path::new("/other/sibling.mp4"),
            std::slice::from_ref(&root),
            &exact
        ));
        assert!(!file_allowed(
            Path::new("/dl2/movie.mp4"),
            std::slice::from_ref(&root),
            &exact
        ));
        assert!(!file_allowed(Path::new("/other/movie.mp4"), &[], &[]));
    }

    #[test]
    fn token_ttl_evicts_and_cap_evicts_oldest() {
        let mut map: HashMap<String, TokenEntry> = HashMap::new();
        let entry = |path: &str, minted: Instant| TokenEntry {
            path: PathBuf::from(path),
            roots: Vec::new(),
            minted,
        };
        // Expired (minted > TTL ago) -> lookup None + evicted.
        let old = Instant::now()
            .checked_sub(TOKEN_TTL + Duration::from_secs(1))
            .expect("past instant");
        insert_token(&mut map, "old".to_string(), entry("/dl/a.mp4", old));
        assert!(lookup_token(&mut map, "old").is_none());
        assert!(!map.contains_key("old"));
        // Fresh -> found.
        insert_token(
            &mut map,
            "fresh".to_string(),
            entry("/dl/b.mp4", Instant::now()),
        );
        assert!(lookup_token(&mut map, "fresh").is_some());
        // Cap: inserting past 256 evicts oldest-minted, keeps newest.
        let mut map2: HashMap<String, TokenEntry> = HashMap::new();
        let base = Instant::now();
        for i in 0..(TOKEN_CAP + 1) {
            let minted = base + Duration::from_millis(i as u64);
            insert_token(&mut map2, format!("t{i}"), entry("/dl/x.mp4", minted));
        }
        assert_eq!(map2.len(), TOKEN_CAP);
        assert!(!map2.contains_key("t0"), "oldest must be evicted");
        assert!(
            map2.contains_key(&format!("t{TOKEN_CAP}")),
            "newest must be kept"
        );
    }

    #[test]
    fn sliding_ttl_refresh_keeps_active_token_alive() {
        // Fake clock via injected Instant: lookup at t+50m refreshes, so
        // t+100m (past absolute TTL from mint) still succeeds; idle tokens
        // still expire. Cap eviction is then least-recently-used.
        let t0 = Instant::now();
        let min = Duration::from_secs(60);
        let mut map: HashMap<String, TokenEntry> = HashMap::new();
        insert_token(
            &mut map,
            "tok".to_string(),
            TokenEntry {
                path: PathBuf::from("/dl/a.mp4"),
                roots: Vec::new(),
                minted: t0,
            },
        );
        // t0+50m: alive, and minted refreshes to now.
        let hit = lookup_token_at(&mut map, "tok", t0 + min * 50).expect("alive at +50m");
        assert_eq!(hit.minted, t0 + min * 50);
        assert_eq!(map.get("tok").expect("stored").minted, t0 + min * 50);
        // t0+100m: absolute age > TTL, but sliding age is 50m -> alive.
        assert!(lookup_token_at(&mut map, "tok", t0 + min * 100).is_some());
        // t0+100m+61m idle (last refresh t0+100m): expired + evicted.
        assert!(lookup_token_at(&mut map, "tok", t0 + min * 161).is_none());
        assert!(!map.contains_key("tok"));
        // Never-refreshed token expires absolutely at TTL+epsilon.
        insert_token(
            &mut map,
            "idle".to_string(),
            TokenEntry {
                path: PathBuf::from("/dl/b.mp4"),
                roots: Vec::new(),
                minted: t0,
            },
        );
        assert!(lookup_token_at(&mut map, "idle", t0 + TOKEN_TTL + min).is_none());
    }

    #[test]
    fn concurrency_cap_acquire_logic() {
        let counter = Arc::new(AtomicUsize::new(0));
        let mut guards: Vec<ConnGuard> = Vec::new();
        for _ in 0..MAX_CONCURRENT_HANDLERS {
            guards.push(ConnGuard::try_acquire(&counter).expect("slot within cap"));
        }
        assert_eq!(counter.load(Ordering::SeqCst), MAX_CONCURRENT_HANDLERS);
        assert!(
            ConnGuard::try_acquire(&counter).is_none(),
            "over cap must be refused"
        );
        drop(guards.pop());
        assert_eq!(counter.load(Ordering::SeqCst), MAX_CONCURRENT_HANDLERS - 1);
        let _again = ConnGuard::try_acquire(&counter).expect("slot freed by drop");
        assert_eq!(counter.load(Ordering::SeqCst), MAX_CONCURRENT_HANDLERS);
    }

    #[cfg(unix)]
    #[test]
    fn serve_time_symlink_swap_escaping_roots_rejected() {
        let base = test_dir("swap");
        let root = base.join("dl");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        // Mint-time state: real file inside the root.
        let inside = root.join("movie.mp4");
        std::fs::write(&inside, b"inside-bytes").unwrap();
        let outside_file = outside.join("secret.mp4");
        std::fs::write(&outside_file, b"secret-bytes").unwrap();
        let stored = inside.canonicalize().unwrap();
        let roots = vec![root.canonicalize().unwrap()];
        // Before swap: opens and returns the canonical path + handle.
        let opened = open_serving_file(&stored, &roots).expect("open before swap");
        assert_eq!(opened.0, stored);
        // Swap: replace the inside file with a symlink to outside the roots.
        std::fs::remove_file(&inside).unwrap();
        std::os::unix::fs::symlink(&outside_file, &inside).expect("symlink swap");
        // Serve-time canonicalization now resolves outside roots -> rejected.
        assert!(open_serving_file(&stored, &roots).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
