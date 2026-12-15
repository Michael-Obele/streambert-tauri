// Pure storage helpers for watch progress, mirroring upstream streambert
// formats exactly (upstream clone: src/utils/storage.js, src/App.jsx,
// src/pages/MoviePage.jsx, src/pages/TVPage.jsx; see .nonstop/task-8-report.md
// for file:line citations).
//
// Upstream formats written by these helpers:
// - "streambert_progress": JSON map { [progressKey]: pct:number } where
//   pct = Math.min(Math.floor(currentTime / duration * 100), 100).
// - "streambert_dlTime_<progressKey>": JSON number, Math.floor(currentTime).
//   (storage.set("dlTime_" + key, ...) adds the "streambert_" prefix.)
// - "streambert_watched": JSON map { [progressKey]: true }.
// - "streambert_watchedThreshold": JSON number, seconds remaining; read
//   with upstream page default 20 when unset (MoviePage/TVPage ?? 20).
//
// No DOM/Tauri imports: storage is injected. The default (used lazily, only
// when a caller omits it) is globalThis.localStorage.

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface ProgressSnapshot {
  currentTime: number;
  duration: number;
  paused?: boolean;
}

export interface StoredProgress {
  /** Percent map value from "streambert_progress" (0 when absent). */
  pct: number;
  /** Seconds value from "streambert_dlTime_<key>" (0 when absent/null). */
  currentTime: number;
}

export type ProgressMap = Record<string, number>;
export type WatchedMap = Record<string, unknown>;

export const DEFAULT_WATCHED_THRESHOLD_SECONDS = 20;

const PREFIX = "streambert_";
const PROGRESS_KEY = "progress";
const WATCHED_KEY = "watched";
const WATCHED_THRESHOLD_KEY = "watchedThreshold";

function defaultStorage(): StorageLike {
  const storage = (globalThis as { localStorage?: StorageLike }).localStorage;
  if (!storage) {
    throw new Error("localStorage is not available; pass a StorageLike explicitly");
  }
  return storage;
}

// Mirror upstream storage.get: JSON.parse of "streambert_<key>", any
// failure (missing, corrupt JSON, throwing storage) yields null
// (upstream storage.js get, try/catch -> null).
function storageGet(storage: StorageLike, key: string): unknown {
  try {
    const raw = storage.getItem(PREFIX + key);
    return raw ? (JSON.parse(raw) as unknown) : null;
  } catch {
    return null;
  }
}

// Mirror upstream storage.set: JSON.stringify under "streambert_<key>",
// failures are swallowed (upstream storage.js set, try/catch {}).
function storageSet(storage: StorageLike, key: string, value: unknown): void {
  try {
    storage.setItem(PREFIX + key, JSON.stringify(value));
  } catch {}
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function progressKeyFor(
  mediaType: "movie" | "tv",
  id: number | string,
  season?: number,
  episode?: number,
): string {
  if (mediaType === "movie") return `movie_${id}`;
  if (mediaType === "tv") {
    if (season == null || episode == null) {
      throw new TypeError("progressKeyFor: tv requires season and episode");
    }
    return `tv_${id}_s${season}e${episode}`;
  }
  throw new TypeError(`progressKeyFor: unknown mediaType ${String(mediaType)}`);
}

// Verbatim stored progress record for rewrites: non-number foreign entries
// are preserved as-is on write; numeric filtering applies only when READing
// a specific key (getProgressMap/getProgressPct). Corrupt top-level -> {}.
function getRawProgressRecord(storage: StorageLike): Record<string, unknown> {
  const raw = storageGet(storage, PROGRESS_KEY);
  if (!isRecord(raw)) return {};
  return { ...raw };
}

function numericEntry(map: Record<string, unknown>, key: string): number | undefined {
  const value: unknown = map[key];
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** Full upstream percent map, tolerantly: corrupt/non-object -> {}. */
export function getProgressMap(storage: StorageLike = defaultStorage()): ProgressMap {
  const raw = storageGet(storage, PROGRESS_KEY);
  if (!isRecord(raw)) return {};
  const out: ProgressMap = {};
  for (const [key, value] of Object.entries(raw)) {
    if (typeof value === "number" && Number.isFinite(value)) out[key] = value;
  }
  return out;
}

/** Full upstream watched map, tolerantly: corrupt/non-object -> {}. */
export function getWatchedMap(storage: StorageLike = defaultStorage()): WatchedMap {
  const raw = storageGet(storage, WATCHED_KEY);
  if (!isRecord(raw)) return {};
  return { ...raw };
}

/** Seconds persisted under "streambert_dlTime_<key>" (0 when absent/null/non-number). */
export function getProgressSeconds(
  key: string,
  storage: StorageLike = defaultStorage(),
): number {
  const raw = storageGet(storage, "dlTime_" + key);
  return typeof raw === "number" && Number.isFinite(raw) ? raw : 0;
}

/** Percent for one key (0 when absent). */
export function getProgressPct(key: string, storage: StorageLike = defaultStorage()): number {
  return getProgressMap(storage)[key] ?? 0;
}

/**
 * Stored progress for one key, zero-defaulted exactly as upstream page
 * reads do (progress[key] || 0, storage.get("dlTime_" + key) || 0).
 */
export function getProgress(key: string, storage: StorageLike = defaultStorage()): StoredProgress {
  return {
    pct: getProgressPct(key, storage),
    currentTime: getProgressSeconds(key, storage),
  };
}

/**
 * Upstream percent formula: Math.floor(ct / duration * 100), capped at
 * 100 via Math.min (MoviePage.jsx:696-697, TVPage.jsx:1493-1494).
 * Upstream only calls this when duration > 0; here duration <= 0 or
 * non-finite inputs yield 0. currentTime is clamped at 0: a deliberate
 * divergence from upstream (media currentTime is >= 0 in practice, but
 * backend payloads could in theory send negative values).
 */
export function pctOf(progress: ProgressSnapshot): number {
  if (!progress) return 0;
  const { currentTime, duration } = progress;
  if (!Number.isFinite(currentTime) || !Number.isFinite(duration) || duration <= 0) return 0;
  const clamped = Math.max(0, currentTime);
  return Math.min(Math.floor((clamped / duration) * 100), 100);
}

/**
 * Write one progress snapshot in upstream format. Mirrors the upstream
 * 5s tick body (MoviePage.jsx:696-699): pct into the "progress" map and
 * Math.floor(currentTime) into "dlTime_<key>". Upstream App.saveProgress
 * skips rewriting the progress map when pct is unchanged (App.jsx:893);
 * dlTime is written unconditionally, as upstream does.
 *
 * Returns the stored shape, or null (writing nothing) when duration is
 * not > 0 / inputs are non-finite, mirroring upstream's duration > 0
 * gate. The paused field is accepted to match player-progress
 * payloads but is never persisted (upstream storage has no paused).
 */
export function setProgress(
  key: string,
  progress: ProgressSnapshot,
  storage: StorageLike = defaultStorage(),
): StoredProgress | null {
  if (
    !progress ||
    !Number.isFinite(progress.currentTime) ||
    !Number.isFinite(progress.duration) ||
    progress.duration <= 0
  ) {
    return null;
  }
  const pct = pctOf(progress);
  const seconds = Math.floor(Math.max(0, progress.currentTime));
  const map = getRawProgressRecord(storage);
  if (numericEntry(map, key) !== pct) {
    storageSet(storage, PROGRESS_KEY, { ...map, [key]: pct });
  }
  storageSet(storage, "dlTime_" + key, seconds);
  return { pct, currentTime: seconds };
}

/**
 * Upstream "not started" reset (MoviePage.jsx:965-966,
 * TVPage.jsx:2713-2714): progress map entry set to 0 (skipped when
 * already 0, per App.saveProgress) and "dlTime_<key>" set to null --
 * NOT removeItem, and the watched map is left untouched here
 * (TV's context-menu handler additionally calls markUnwatched).
 */
export function clearProgress(key: string, storage: StorageLike = defaultStorage()): StoredProgress {
  const map = getRawProgressRecord(storage);
  if (numericEntry(map, key) !== 0) {
    storageSet(storage, PROGRESS_KEY, { ...map, [key]: 0 });
  }
  storageSet(storage, "dlTime_" + key, null);
  return { pct: 0, currentTime: 0 };
}

/** Upstream !!watched?.[key] (MoviePage.jsx:220). Pure; no storage access. */
export function isWatched(key: string, watchedMap: WatchedMap | null | undefined): boolean {
  return !!watchedMap?.[key];
}

/**
 * Upstream App.markWatched (App.jsx:900-906): fresh watched map with
 * {[key]: true} written back to "streambert_watched". Progress and
 * dlTime are NOT deleted or altered -- upstream display suppresses
 * continue-watching for watched keys instead (MoviePage.jsx:220).
 * Returns the new watched map.
 */
export function markWatched(key: string, storage: StorageLike = defaultStorage()): WatchedMap {
  const next = { ...getWatchedMap(storage), [key]: true };
  storageSet(storage, WATCHED_KEY, next);
  return next;
}

/**
 * Upstream App.markUnwatched (App.jsx:910-919): watched map copy minus
 * the key, written back to "streambert_watched". Other entries preserved;
 * corrupt/non-object stored maps read as {} via getWatchedMap tolerance.
 * Returns the new watched map (unchanged content when key was absent).
 */
export function markUnwatched(key: string, storage: StorageLike = defaultStorage()): WatchedMap {
  const next = { ...getWatchedMap(storage) };
  delete next[key];
  storageSet(storage, WATCHED_KEY, next);
  return next;
}

/**
 * Watched threshold in seconds remaining. Mirrors the upstream page
 * read storage.get("watchedThreshold") ?? 20 (MoviePage.jsx:257-259,
 * TVPage.jsx:564-566): unset/null -> 20. Finite numbers pass through
 * unclamped on read (upstream clamping to 1..300 happens only when
 * Settings saves: SettingsPage.jsx handleSaveThreshold). Per task,
 * invalid stored values (non-finite/non-numeric) also fall back to 20;
 * a numeric string is coerced, matching upstream comparison coercion.
 */
export function getWatchedThreshold(storage: StorageLike = defaultStorage()): number {
  const raw = storageGet(storage, WATCHED_THRESHOLD_KEY);
  if (typeof raw === "number" && Number.isFinite(raw)) return raw;
  if (typeof raw === "string" && raw.trim() !== "") {
    const n = Number(raw);
    if (Number.isFinite(n)) return n;
  }
  return DEFAULT_WATCHED_THRESHOLD_SECONDS;
}

/**
 * Upstream auto-watched condition (MoviePage.jsx:701-710,
 * TVPage.jsx:1500-1507): duration > 0, remaining >= 0, and
 * remaining <= threshold. At exactly the threshold counts as watched;
 * currentTime beyond duration (negative remaining) does not.
 * The upstream !autoMarkedRef guard is caller state, not part of
 * this pure check. A non-finite threshold makes the comparison false,
 * matching upstream JS semantics.
 */
export function shouldMarkWatched(
  progress: ProgressSnapshot,
  threshold: number = DEFAULT_WATCHED_THRESHOLD_SECONDS,
): boolean {
  if (!progress) return false;
  const { currentTime, duration } = progress;
  if (!Number.isFinite(currentTime) || !Number.isFinite(duration) || duration <= 0) return false;
  const remaining = duration - currentTime;
  return remaining >= 0 && remaining <= threshold;
}