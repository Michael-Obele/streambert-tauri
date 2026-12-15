//! Block stats store (M6-3): all-time blocked-request counters persisted to
//! `blockStats.json` in app_data, byte-compatible with the Electron store
//! (src/ipc/blockStats.js): `{"total":N,"domains":{host:count}}`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::Manager;

pub const BLOCK_STATS_FILE: &str = "blockStats.json";
/// Debounced disk flush: written ~3s after the last recorded block
/// (upstream blockSaveTimer), coalesced into a single worker thread.
const FLUSH_DEBOUNCE: Duration = Duration::from_secs(3);

/// Snapshot shape shared with the on-disk file and the `get_block_stats`
/// command. Fields are single words, so camelCase == snake_case here.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BlockStatsSnapshot {
    pub total: u64,
    pub domains: BTreeMap<String, u64>,
}

fn poison<'a, T>(r: std::sync::LockResult<std::sync::MutexGuard<'a, T>>) -> std::sync::MutexGuard<'a, T> {
    r.unwrap_or_else(|p| p.into_inner())
}

struct Inner {
    total: u64,
    /// Startup-loaded snapshot: the pristine baseline merge_imported_snapshot
    /// compares against to decide adopt-vs-add.
    baseline: BlockStatsSnapshot,
    domains: BTreeMap<String, u64>,
    dirty: bool,
    stop: bool,
    last_record: Option<Instant>,
}

pub struct BlockStatsStore {
    path: PathBuf,
    inner: Arc<Mutex<Inner>>,
    cond: Arc<Condvar>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl BlockStatsStore {
    /// Load once from `path` (tolerant: missing/corrupt -> zero; loading
    /// never writes) and start the single debounced flush worker.
    pub fn new(path: PathBuf) -> Self {
        Self::new_with_debounce(path, FLUSH_DEBOUNCE)
    }

    pub fn new_with_debounce(path: PathBuf, debounce: Duration) -> Self {
        let loaded = load_snapshot(&path);
        let inner = Arc::new(Mutex::new(Inner {
            total: loaded.total,
            baseline: loaded.clone(),
            domains: loaded.domains,
            dirty: false,
            stop: false,
            last_record: None,
        }));
        let cond = Arc::new(Condvar::new());
        let worker_inner = Arc::clone(&inner);
        let worker_cond = Arc::clone(&cond);
        let worker_path = path.clone();
        let handle = std::thread::spawn(move || {
            loop {
                let snap = {
                    let mut g = poison(worker_inner.lock());
                    loop {
                        if g.stop {
                            return;
                        }
                        if g.dirty {
                            let due = match g.last_record {
                                Some(t) => t.elapsed() >= debounce,
                                None => true,
                            };
                            if due {
                                break BlockStatsSnapshot {
                                    total: g.total,
                                    domains: g.domains.clone(),
                                };
                            }
                            let remaining = match g.last_record {
                                Some(t) => debounce.saturating_sub(t.elapsed()),
                                None => debounce,
                            };
                            let (guard, _) = worker_cond
                                .wait_timeout(g, remaining)
                                .unwrap_or_else(|p| p.into_inner());
                            g = guard;
                            continue;
                        }
                        g = poison(worker_cond.wait(g));
                    }
                };
                match write_snapshot_file(&worker_path, &snap) {
                    Ok(()) => {
                        // Clear dirty only when nothing recorded since the
                        // snapshot; newer records stay dirty for the next pass.
                        let mut g = poison(worker_inner.lock());
                        if g.total == snap.total && g.domains == snap.domains {
                            g.dirty = false;
                        }
                    }
                    Err(_) => {
                        // Keep dirty and retry after another debounce window
                        // (last_record pushed forward; no tight loop, no panic).
                        let mut g = poison(worker_inner.lock());
                        g.last_record = Some(Instant::now());
                    }
                }
            }
        });
        Self {
            path,
            inner,
            cond,
            worker: Mutex::new(Some(handle)),
        }
    }

    pub fn snapshot(&self) -> BlockStatsSnapshot {
        let g = poison(self.inner.lock());
        BlockStatsSnapshot {
            total: g.total,
            domains: g.domains.clone(),
        }
    }

    /// Increment all-time totals by a per-host delta. Keys are normalized
    /// (trim/lowercase/port stripped/leading www. removed); empty or
    /// invalid hosts and zero counts are skipped. Returns the sanitized
    /// delta actually recorded. Marks the store dirty; the worker flushes
    /// ~3s after the last record.
    pub fn record_batch(&self, delta: &BTreeMap<String, u64>) -> BlockStatsSnapshot {
        let mut clean: BTreeMap<String, u64> = BTreeMap::new();
        let mut total: u64 = 0;
        for (host, count) in delta {
            if *count == 0 {
                continue;
            }
            let Some(key) = normalize_host_key(host) else {
                continue;
            };
            {
                let e = clean.entry(key).or_insert(0);
                *e = e.saturating_add(*count);
            }
            total = total.saturating_add(*count);
        }
        if total == 0 {
            return BlockStatsSnapshot::default();
        }
        {
            let mut g = poison(self.inner.lock());
            g.total = g.total.saturating_add(total);
            for (host, count) in &clean {
                *g.domains.entry(host.clone()).or_insert(0) = g
                    .domains
                    .get(host)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(*count);
            }
            g.dirty = true;
            g.last_record = Some(Instant::now());
        }
        self.cond.notify_all();
        BlockStatsSnapshot {
            total,
            domains: clean,
        }
    }

    /// Record one blocked URL by its hostname (leading www. stripped).
    /// Invalid URLs are skipped. Returns the recorded domain, if any.
    pub fn record_url(&self, url: &str) -> Option<String> {
        // Pass the RAW Url host (unbracketed IPv6 canonical) into
        // record_batch — the single normalization point — and return its
        // sanitized key, so www.www.x strips exactly once everywhere.
        let parsed = tauri::Url::parse(url).ok()?;
        let raw_host = parsed.host_str()?;
        let mut delta = BTreeMap::new();
        delta.insert(raw_host.to_string(), 1u64);
        let recorded = self.record_batch(&delta);
        recorded.domains.into_keys().next()
    }

    /// Merge a legacy-import snapshot copied to disk after startup.
    /// Pristine store (still exactly its startup baseline): ADOPT the
    /// imported snapshot as current + baseline. Otherwise saturating-add
    /// it as a delta. Marks dirty so the worker persists the result.
    /// Returns true when the imported snapshot was adopted.
    pub fn merge_imported_snapshot(&self, imported: &BlockStatsSnapshot) -> bool {
        let adopted;
        {
            let mut g = poison(self.inner.lock());
            let pristine = g.total == g.baseline.total && g.domains == g.baseline.domains;
            if pristine {
                g.total = imported.total;
                g.domains = imported.domains.clone();
                g.baseline = imported.clone();
                adopted = true;
            } else {
                g.total = g.total.saturating_add(imported.total);
                for (host, count) in &imported.domains {
                    let e = g.domains.entry(host.clone()).or_insert(0);
                    *e = e.saturating_add(*count);
                }
                adopted = false;
            }
            if g.total > 0 || !g.domains.is_empty() {
                g.dirty = true;
                g.last_record = Some(Instant::now());
            }
        }
        if adopted || self.snapshot().total > 0 {
            self.cond.notify_all();
        }
        adopted
    }

    /// Synchronous flush (tests + shutdown paths). No-op when clean.
    /// On IO error the error propagates and dirty is retained for retry.
    pub fn flush(&self) -> Result<(), String> {
        let snap = {
            let g = poison(self.inner.lock());
            if !g.dirty {
                return Ok(());
            }
            BlockStatsSnapshot {
                total: g.total,
                domains: g.domains.clone(),
            }
        };
        write_snapshot_file(&self.path, &snap)?;
        let mut g = poison(self.inner.lock());
        if g.total == snap.total && g.domains == snap.domains {
            g.dirty = false;
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        // Flush pending dirty state BEFORE stopping/joining the worker.
        let _ = self.flush();
        {
            let mut g = poison(self.inner.lock());
            g.stop = true;
        }
        self.cond.notify_all();
        if let Some(handle) = poison(self.worker.lock()).take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BlockStatsStore {
    fn drop(&mut self) {
        // Best-effort flush of pending dirty state; never panic in drop.
        let _ = self.flush();
        {
            let mut g = poison(self.inner.lock());
            g.stop = true;
        }
        self.cond.notify_all();
        if let Some(handle) = poison(self.worker.lock()).take() {
            let _ = handle.join();
        }
    }
}

/// app_data/blockStats.json (same destination the copy-on-migration in
/// storage.rs writes).
pub fn block_stats_file(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join(BLOCK_STATS_FILE))
}

/// Tolerant load: missing/corrupt -> zero; partial fields -> present
/// fields kept, numeric values coerced (negative/non-numeric domains
/// dropped). Read-only: never clobbers the file on load.
pub fn load_snapshot(path: &Path) -> BlockStatsSnapshot {
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return BlockStatsSnapshot::default(),
    };
    let value: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return BlockStatsSnapshot::default(),
    };
    let parsed_total = value.get("total").and_then(coerce_u64).unwrap_or(0);
    // Normalize keys on load and saturating-MERGE collisions (e.g.
    // "WWW.Example.com:8080" and "example.com" both land on example.com).
    // Zero/invalid counts and invalid hosts are dropped.
    let mut domains: BTreeMap<String, u64> = BTreeMap::new();
    if let Some(obj) = value.get("domains").and_then(|d| d.as_object()) {
        for (host, count) in obj {
            let Some(n) = coerce_u64(count) else { continue };
            if n == 0 {
                continue;
            }
            let Some(key) = normalize_host_key(host) else {
                continue;
            };
            let e = domains.entry(key).or_insert(0);
            *e = e.saturating_add(n);
        }
    }
    // Coherence: total reconciles to max(parsed, domain sum); an empty
    // domain map keeps the parsed total (host-less legacy files).
    let domain_sum = domains
        .values()
        .fold(0u64, |acc, n| acc.saturating_add(*n));
    let total = if domains.is_empty() {
        parsed_total
    } else {
        parsed_total.max(domain_sum)
    };
    BlockStatsSnapshot { total, domains }
}

fn coerce_u64(v: &serde_json::Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(n) = v.as_i64() {
        return if n >= 0 { Some(n as u64) } else { None };
    }
    if let Some(n) = v.as_f64() {
        if n.is_finite() && n >= 0.0 {
            return Some(n as u64);
        }
    }
    None
}

/// Normalize a host key: trim, lowercase, strip any port, strip one
/// leading "www.". Rejects empties and keys containing whitespace or
/// path/query separators.
pub fn normalize_host_key(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_lowercase();
    if lowered.is_empty()
        || lowered.chars().any(|c| c.is_whitespace() || c == '/' || c == '?' || c == '#' || c == '@')
    {
        return None;
    }
    let host = if lowered.starts_with('[') {
        match lowered.find(']') {
            // Canonical form is unbracketed ("::1"), matching URL hostnames.
            Some(end) => lowered[1..end].to_string(),
            None => return None,
        }
    } else if lowered.matches(':').count() >= 2 {
        // Bare IPv6 literal (e.g. "::1" from Url::host_str): no port strip.
        lowered.clone()
    } else {
        match lowered.find(':') {
            Some(idx) => lowered[..idx].to_string(),
            None => lowered,
        }
    };
    let stripped = host.strip_prefix("www.").map(|s| s.to_string()).unwrap_or(host);
    if stripped.is_empty() {
        None
    } else {
        Some(stripped)
    }
}

/// Hostname of a URL with leading www. stripped (upstream:
/// `new URL(url).hostname.replace(/^www\./, "")`). Port is dropped by
/// URL parsing. Invalid URLs -> None.
pub fn hostname_from_url(url: &str) -> Option<String> {
    let parsed = tauri::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    normalize_host_key(host)
}

/// Coalesce one drain cycle's blocked hosts into RAW per-host counts.
/// Normalization happens exactly once, in record_batch; drains emit
/// record_batch's sanitized return value so emitted == stored.
pub fn blocked_delta_from_hosts(hosts: &[String]) -> BlockStatsSnapshot {
    let mut domains: BTreeMap<String, u64> = BTreeMap::new();
    for host in hosts {
        let e = domains.entry(host.clone()).or_insert(0);
        *e = e.saturating_add(1);
    }
    let total = domains
        .values()
        .fold(0u64, |acc, n| acc.saturating_add(*n));
    BlockStatsSnapshot { total, domains }
}

fn write_snapshot_file(path: &Path, snap: &BlockStatsSnapshot) -> Result<(), String> {
    // Compact JSON like Electron's JSON.stringify({total, domains}).
    let text = serde_json::to_string(snap)
        .map_err(|e| format!("failed to serialize block stats: {e}"))?;
    super::storage::atomic_write_text(path, &text)
}

#[tauri::command]
pub fn get_block_stats(app: tauri::AppHandle) -> BlockStatsSnapshot {
    match app.try_state::<BlockStatsStore>() {
        Some(store) => store.snapshot(),
        None => BlockStatsSnapshot::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "streambert-blockstats-{}-{n}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> PathBuf {
            self.0.join(BLOCK_STATS_FILE)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn load_missing_file_is_zero_and_not_created() {
        let dir = TempDir::new();
        let snap = load_snapshot(&dir.file());
        assert_eq!(snap, BlockStatsSnapshot::default());
        assert!(!dir.file().exists(), "load must never clobber/create");
    }

    #[test]
    fn load_corrupt_json_is_zero_and_file_untouched() {
        let dir = TempDir::new();
        fs::write(dir.file(), "{not json!!!").unwrap();
        let snap = load_snapshot(&dir.file());
        assert_eq!(snap.total, 0);
        assert!(snap.domains.is_empty());
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), "{not json!!!");
    }

    #[test]
    fn load_partial_fields_keeps_present_values() {
        let dir = TempDir::new();
        fs::write(dir.file(), r#"{"total": 5}"#).unwrap();
        let snap = load_snapshot(&dir.file());
        assert_eq!(snap.total, 5);
        assert!(snap.domains.is_empty());

        fs::write(dir.file(), r#"{"domains": {"a.com": 2}}"#).unwrap();
        let snap = load_snapshot(&dir.file());
        // Coherence: total = max(parsed 0, domain sum 2).
        assert_eq!(snap.total, 2);
        assert_eq!(snap.domains.get("a.com"), Some(&2));

        fs::write(
            dir.file(),
            r#"{"total": "x", "domains": {"a.com": "y", "b.com": 3, "neg.com": -1}}"#,
        )
        .unwrap();
        let snap = load_snapshot(&dir.file());
        assert_eq!(snap.total, 3, "coherence: max(parsed 0, domain sum 3)");
        assert_eq!(snap.domains, BTreeMap::from([("b.com".to_string(), 3u64)]));
    }

    #[test]
    fn record_url_strips_www_and_port_and_skips_invalid() {
        assert_eq!(
            hostname_from_url("https://www.ads.example.com:8443/track.js?x=1"),
            Some("ads.example.com".to_string())
        );
        assert_eq!(
            hostname_from_url("https://stats.example.com/pixel"),
            Some("stats.example.com".to_string())
        );
        assert_eq!(hostname_from_url("not a url"), None);
        assert_eq!(hostname_from_url(""), None);
        assert_eq!(hostname_from_url("/relative/path"), None);

        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        assert_eq!(
            store.record_url("https://www.doubleclick.net/ads"),
            Some("doubleclick.net".to_string())
        );
        assert_eq!(store.record_url("garbage"), None);
        let snap = store.snapshot();
        assert_eq!(snap.total, 1);
        assert_eq!(snap.domains.get("doubleclick.net"), Some(&1));
        store.shutdown();
    }

    #[test]
    fn record_batch_accumulates_totals_and_normalizes_keys() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        let d1: BTreeMap<String, u64> = [
            ("www.ads.example.com".to_string(), 2),
            ("ads.example.com:8080".to_string(), 1),
            ("".to_string(), 5),
            ("zero.example.com".to_string(), 0),
        ]
        .into_iter()
        .collect();
        let recorded = store.record_batch(&d1);
        assert_eq!(recorded.total, 3);
        assert_eq!(recorded.domains, BTreeMap::from([("ads.example.com".to_string(), 3u64)]));

        let d2: BTreeMap<String, u64> = [("other.example.com".to_string(), 4)].into_iter().collect();
        store.record_batch(&d2);
        let snap = store.snapshot();
        assert_eq!(snap.total, 7);
        assert_eq!(snap.domains.get("ads.example.com"), Some(&3));
        assert_eq!(snap.domains.get("other.example.com"), Some(&4));
        store.shutdown();
    }

    #[test]
    fn flush_roundtrip_writes_electron_shape_and_loads_back() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        let delta: BTreeMap<String, u64> = [
            ("b.example.com".to_string(), 1),
            ("a.example.com".to_string(), 2),
        ]
        .into_iter()
        .collect();
        store.record_batch(&delta);
        store.flush().unwrap();

        let raw = fs::read_to_string(dir.file()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"total": 3, "domains": {"a.example.com": 2, "b.example.com": 1}})
        );

        let loaded = load_snapshot(&dir.file());
        assert_eq!(loaded, store.snapshot());
        store.shutdown();
    }

    #[test]
    fn migration_copied_file_loads_prior_totals_without_reset() {
        let dir = TempDir::new();
        // Seed exactly what copy-on-migration (storage.rs) placed there.
        fs::write(
            dir.file(),
            r#"{"total":7,"domains":{"old.example.com":7}}"#,
        )
        .unwrap();
        let store = BlockStatsStore::new(dir.file());
        let snap = store.snapshot();
        assert_eq!(snap.total, 7);
        assert_eq!(snap.domains.get("old.example.com"), Some(&7));

        store.record_url("https://new.example.com/x").unwrap();
        store.flush().unwrap();
        let after = load_snapshot(&dir.file());
        assert_eq!(after.total, 8);
        assert_eq!(after.domains.get("old.example.com"), Some(&7));
        assert_eq!(after.domains.get("new.example.com"), Some(&1));
        store.shutdown();
    }

    #[test]
    fn blocked_delta_from_hosts_coalesces_raw_counts_only() {
        // RAW coalesce: normalization is record_batch's single job, so
        // distinct raw spellings stay distinct here.
        let hosts = vec![
            "www.a.example.com".to_string(),
            "a.example.com".to_string(),
            "B.Example.COM:1234".to_string(),
            "bad host".to_string(),
            "".to_string(),
        ];
        let delta = blocked_delta_from_hosts(&hosts);
        assert_eq!(delta.total, 5);
        assert_eq!(
            delta.domains,
            BTreeMap::from([
                ("".to_string(), 1u64),
                ("B.Example.COM:1234".to_string(), 1u64),
                ("a.example.com".to_string(), 1u64),
                ("bad host".to_string(), 1u64),
                ("www.a.example.com".to_string(), 1u64),
            ])
        );
    }

    #[test]
    fn load_coherence_merges_collisions_and_reconciles_total() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            r#"{"total":3,"domains":{"WWW.Example.com:8080":2,"example.com":10,"zero.com":0}}"#,
        )
        .unwrap();
        let snap = load_snapshot(&dir.file());
        assert_eq!(snap.domains, BTreeMap::from([("example.com".to_string(), 12u64)]));
        assert_eq!(snap.total, 12);

        fs::write(dir.file(), r#"{"total":7,"domains":{}}"#).unwrap();
        let snap = load_snapshot(&dir.file());
        assert_eq!(snap.total, 7);
        assert!(snap.domains.is_empty());
    }

    #[test]
    fn record_batch_single_www_strip_stored_equals_returned() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        let raw: BTreeMap<String, u64> = [("www.www.x.example.com".to_string(), 2)].into_iter().collect();
        let recorded = store.record_batch(&raw);
        // Exactly ONE www. strip, identically in the returned (emitted)
        // delta and the stored totals.
        assert_eq!(recorded.domains, BTreeMap::from([("www.x.example.com".to_string(), 2u64)]));
        assert_eq!(store.snapshot().domains, recorded.domains.clone());
        assert_eq!(store.snapshot().total, recorded.total);
        store.shutdown();
    }

    #[test]
    fn record_url_double_www_single_strip_stored_and_returned() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        assert_eq!(
            store.record_url("https://www.www.example.com/x"),
            Some("www.example.com".to_string())
        );
        assert_eq!(
            store.snapshot().domains,
            BTreeMap::from([("www.example.com".to_string(), 1u64)])
        );
        store.shutdown();
    }

    #[test]
    fn ipv6_canonical_key_same_via_url_and_host_paths() {
        assert_eq!(hostname_from_url("http://[::1]:8080/x"), Some("::1".to_string()));
        assert_eq!(normalize_host_key("[::1]:8080"), Some("::1".to_string()));
        assert_eq!(normalize_host_key("::1"), Some("::1".to_string()));
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        assert_eq!(store.record_url("http://[::1]:8080/x"), Some("::1".to_string()));
        let raw: BTreeMap<String, u64> = [("[::1]:9090".to_string(), 1)].into_iter().collect();
        store.record_batch(&raw);
        assert_eq!(store.snapshot().domains, BTreeMap::from([("::1".to_string(), 2u64)]));
        store.shutdown();
    }

    #[test]
    fn saturating_totals_overflow_stays_max() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        let a: BTreeMap<String, u64> = [("a.example.com".to_string(), u64::MAX)].into_iter().collect();
        store.record_batch(&a);
        let b: BTreeMap<String, u64> = [("a.example.com".to_string(), 1)].into_iter().collect();
        let recorded = store.record_batch(&b);
        assert_eq!(recorded.total, 1);
        let snap = store.snapshot();
        assert_eq!(snap.total, u64::MAX);
        assert_eq!(snap.domains.get("a.example.com"), Some(&u64::MAX));
        store.shutdown();
    }

    #[test]
    fn merge_imported_pristine_adopts_and_survives_later_flush() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new(dir.file());
        let imported = BlockStatsSnapshot {
            total: 7,
            domains: BTreeMap::from([("a.example.com".to_string(), 7u64)]),
        };
        assert!(store.merge_imported_snapshot(&imported), "pristine store adopts");
        let snap = store.snapshot();
        assert_eq!(snap.total, 7);
        assert_eq!(snap.domains.get("a.example.com"), Some(&7));
        store.record_url("https://new.example.com/x").unwrap();
        store.flush().unwrap();
        let after = load_snapshot(&dir.file());
        assert_eq!(after.total, 8);
        assert_eq!(after.domains.get("a.example.com"), Some(&7));
        assert_eq!(after.domains.get("new.example.com"), Some(&1));
        store.shutdown();
    }

    #[test]
    fn merge_imported_non_pristine_saturating_adds() {
        let dir = TempDir::new();
        fs::write(dir.file(), r#"{"total":5,"domains":{"a.example.com":5}}"#).unwrap();
        let store = BlockStatsStore::new(dir.file());
        let one: BTreeMap<String, u64> = [("b.example.com".to_string(), 1)].into_iter().collect();
        store.record_batch(&one);
        let imported = BlockStatsSnapshot {
            total: 7,
            domains: BTreeMap::from([("a.example.com".to_string(), 7u64)]),
        };
        assert!(!store.merge_imported_snapshot(&imported), "recorded store adds");
        let snap = store.snapshot();
        assert_eq!(snap.total, 13);
        assert_eq!(snap.domains.get("a.example.com"), Some(&12));
        assert_eq!(snap.domains.get("b.example.com"), Some(&1));
        store.shutdown();
    }

    #[test]
    fn flush_failure_retains_dirty_and_recovers() {
        let dir = TempDir::new();
        let blocker = dir.0.join("blocker");
        fs::write(&blocker, "file, not a dir").unwrap();
        let path = blocker.join(BLOCK_STATS_FILE);
        let store = BlockStatsStore::new(path.clone());
        store.record_url("https://a.example.com/x").unwrap();
        assert!(store.flush().is_err(), "parent is a file: flush must fail");
        fs::remove_file(&blocker).unwrap();
        fs::create_dir_all(&blocker).unwrap();
        store.flush().unwrap();
        assert_eq!(load_snapshot(&path).total, 1, "dirty retained across failed flush");
        store.shutdown();
    }

    #[test]
    fn drop_flushes_pending_totals() {
        let dir = TempDir::new();
        {
            let store = BlockStatsStore::new(dir.file());
            store.record_url("https://dropped.example.com/x").unwrap();
            // No explicit flush/shutdown: Drop must persist.
        }
        let after = load_snapshot(&dir.file());
        assert_eq!(after.total, 1);
        assert_eq!(after.domains.get("dropped.example.com"), Some(&1));
    }

    #[test]
    fn worker_flushes_after_injected_debounce() {
        let dir = TempDir::new();
        let store = BlockStatsStore::new_with_debounce(dir.file(), Duration::from_millis(30));
        store.record_url("https://debounced.example.com/x").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut flushed = false;
        while Instant::now() < deadline {
            if load_snapshot(&dir.file()).total == 1 {
                flushed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(flushed, "worker should flush within the polling deadline");
        store.shutdown();
    }
}
