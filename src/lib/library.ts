// Pure storage helpers for library (saved/watchlist, history, continue
// watching), mirroring upstream formats exactly (upstream clone:
// src/App.jsx toggleSave/addHistory/removeHistory/inProgress/savedList,
// src/pages/LibraryPage.jsx sections, src/utils/storage.js keys).
// Storage injected like progress.ts; reads tolerate corrupt/missing JSON
// (upstream storage.get yields null -> page defaults {} / [] / null).

import {
  getProgressMap,
  getProgressSeconds,
  getWatchedMap,
  isWatched,
  type StorageLike,
} from "./progress";

export type { StorageLike };

export interface SavedEntry {
  id: number | string;
  title: string;
  poster_path?: string | null;
  media_type: "movie" | "tv";
  vote_average?: number | null;
  year: string;
}

export type SavedMap = Record<string, SavedEntry>;

export interface HistoryEntry {
  id: number | string;
  title: string;
  poster_path?: string | null;
  media_type: "movie" | "tv";
  watchedAt: number;
  season: number | null;
  episode: number | null;
  episodeName: string | null;
}

export interface HistoryInput {
  id: number | string;
  title: string;
  poster_path?: string | null;
  media_type: "movie" | "tv";
  season?: number | null;
  episode?: number | null;
  episodeName?: string | null;
}

export type LibrarySortMode = "manual" | "title" | "rating" | "year";

export interface ContinueItem {
  mediaType: "movie" | "tv";
  id: number | string;
  title: string;
  posterPath: string | null;
  season: number | null;
  episode: number | null;
  episodeName: string | null;
  pct: number;
  seconds: number;
  watchedAt: number;
}

const PREFIX = "streambert_";
const SAVED_KEY = "saved";
const SAVED_ORDER_KEY = "savedOrder";
const HISTORY_KEY = "history";
const LIBRARY_SORT_KEY = "librarySort";
const HISTORY_ENABLED_KEY = "historyEnabled";
const HISTORY_CAP = 100;

function defaultStorage(): StorageLike {
  const storage = (globalThis as { localStorage?: StorageLike }).localStorage;
  if (!storage) {
    throw new Error("localStorage is not available; pass a StorageLike explicitly");
  }
  return storage;
}

function storageGet(storage: StorageLike, key: string): unknown {
  try {
    const raw = storage.getItem(PREFIX + key);
    return raw ? (JSON.parse(raw) as unknown) : null;
  } catch {
    return null;
  }
}

function storageSet(storage: StorageLike, key: string, value: unknown): void {
  try {
    storage.setItem(PREFIX + key, JSON.stringify(value));
  } catch {}
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function savedKeyFor(mediaType: "movie" | "tv", id: number | string): string {
  return mediaType + "_" + id;
}

function asSavedEntry(value: unknown): SavedEntry | null {
  if (!isRecord(value)) return null;
  const mediaType = value.media_type;
  if (mediaType !== "movie" && mediaType !== "tv") return null;
  const id = value.id;
  if (typeof id !== "number" && typeof id !== "string") return null;
  return {
    id,
    title: typeof value.title === "string" ? value.title : "",
    poster_path: typeof value.poster_path === "string" ? value.poster_path : null,
    media_type: mediaType,
    vote_average:
      typeof value.vote_average === "number" && Number.isFinite(value.vote_average)
        ? value.vote_average
        : 0,
    year: typeof value.year === "string" ? value.year : "",
  };
}

export function getSavedMap(storage: StorageLike = defaultStorage()): SavedMap {
  const raw = storageGet(storage, SAVED_KEY);
  if (!isRecord(raw)) return {};
  const out: SavedMap = {};
  for (const [key, value] of Object.entries(raw)) {
    const entry = asSavedEntry(value);
    if (entry) out[key] = entry;
  }
  return out;
}

export function getSavedOrder(storage: StorageLike = defaultStorage()): string[] | null {
  const raw = storageGet(storage, SAVED_ORDER_KEY);
  if (!Array.isArray(raw)) return null;
  return raw.filter((k): k is string => typeof k === "string");
}

export function isSaved(
  storage: StorageLike,
  mediaType: "movie" | "tv",
  id: number | string,
): boolean {
  return !!getSavedMap(storage)[savedKeyFor(mediaType, id)];
}

export interface ToggleSavedMeta {
  title: string;
  posterPath?: string | null;
  voteAverage?: number | null;
  year?: string | null;
}

// Upstream toggleSave (App.jsx:808-845): remove deletes the entry and
// filters the key out of savedOrder; save appends the key to the order
// (order seed = previous savedOrder ?? Object.keys(saved before adding)).
export function toggleSaved(
  storage: StorageLike,
  mediaType: "movie" | "tv",
  id: number | string,
  meta?: ToggleSavedMeta,
): { saved: boolean; map: SavedMap; order: string[] } {
  const key = savedKeyFor(mediaType, id);
  const current = getSavedMap(storage);
  const currentOrder = getSavedOrder(storage) ?? Object.keys(current);
  const next: SavedMap = { ...current };
  if (next[key]) {
    delete next[key];
    const order = currentOrder.filter((k) => k !== key);
    storageSet(storage, SAVED_ORDER_KEY, order);
    storageSet(storage, SAVED_KEY, next);
    return { saved: false, map: next, order };
  }
  next[key] = {
    id,
    title: meta?.title ?? "",
    poster_path: meta?.posterPath ?? null,
    media_type: mediaType,
    vote_average: meta?.voteAverage ?? null,
    year: meta?.year ?? "",
  };
  const order = [...currentOrder.filter((k) => k !== key), key];
  storageSet(storage, SAVED_ORDER_KEY, order);
  storageSet(storage, SAVED_KEY, next);
  return { saved: true, map: next, order };
}

export function getLibrarySort(storage: StorageLike = defaultStorage()): LibrarySortMode {
  const raw = storageGet(storage, LIBRARY_SORT_KEY);
  return raw === "title" || raw === "rating" || raw === "year" ? raw : "manual";
}

// Upstream savedList (App.jsx savedList memo): savedOrder-filtered keys
// else map insertion order; title A-Z / rating desc / year desc sorts.
export function getSaved(
  storage: StorageLike = defaultStorage(),
  sort: LibrarySortMode = getLibrarySort(storage),
): SavedEntry[] {
  const map = getSavedMap(storage);
  const order = getSavedOrder(storage);
  const keys = order ? order.filter((k) => map[k]) : Object.keys(map);
  const list = keys.map((k) => map[k]).filter((e): e is SavedEntry => !!e);
  if (sort === "title") {
    return [...list].sort((a, b) => (a.title || "").localeCompare(b.title || ""));
  }
  if (sort === "rating") {
    return [...list].sort((a, b) => (b.vote_average || 0) - (a.vote_average || 0));
  }
  if (sort === "year") {
    return [...list].sort((a, b) => (b.year || "").localeCompare(a.year || ""));
  }
  return list;
}

function asHistoryEntry(value: unknown): HistoryEntry | null {
  if (!isRecord(value)) return null;
  const mediaType = value.media_type;
  if (mediaType !== "movie" && mediaType !== "tv") return null;
  const id = value.id;
  if (typeof id !== "number" && typeof id !== "string") return null;
  return {
    id,
    title: typeof value.title === "string" ? value.title : "",
    poster_path: typeof value.poster_path === "string" ? value.poster_path : null,
    media_type: mediaType,
    watchedAt: typeof value.watchedAt === "number" ? value.watchedAt : 0,
    season: typeof value.season === "number" ? value.season : null,
    episode: typeof value.episode === "number" ? value.episode : null,
    episodeName: typeof value.episodeName === "string" ? value.episodeName : null,
  };
}

export function getHistory(storage: StorageLike = defaultStorage()): HistoryEntry[] {
  const raw = storageGet(storage, HISTORY_KEY);
  if (!Array.isArray(raw)) return [];
  const out: HistoryEntry[] = [];
  for (const item of raw) {
    const entry = asHistoryEntry(item);
    if (entry) out.push(entry);
  }
  return out;
}

// Upstream HISTORY_ENABLED gate (App.jsx addHistory): only 0/false block.
export function isHistoryEnabled(storage: StorageLike = defaultStorage()): boolean {
  const v = storageGet(storage, HISTORY_ENABLED_KEY);
  return !(v === 0 || v === false);
}

// Upstream addHistory (App.jsx:856-888): prepend, dedupe (tv per
// season+episode, movie per id+media_type), cap 100. Returns the stored
// entry, or null when history is disabled (nothing written).
export function recordHistory(
  storage: StorageLike,
  input: HistoryInput,
  now: number = Date.now(),
): HistoryEntry | null {
  if (!isHistoryEnabled(storage)) return null;
  const entry: HistoryEntry = {
    id: input.id,
    title: input.title,
    poster_path: input.poster_path ?? null,
    media_type: input.media_type,
    watchedAt: now,
    season: input.season != null ? Number(input.season) : null,
    episode: input.episode != null ? Number(input.episode) : null,
    episodeName: input.episodeName || null,
  };
  const filtered = getHistory(storage).filter((h) => {
    if (h.id !== entry.id || h.media_type !== entry.media_type) return true;
    if (entry.media_type === "tv") {
      return !(h.season === entry.season && h.episode === entry.episode);
    }
    return false;
  });
  const next = [entry, ...filtered].slice(0, HISTORY_CAP);
  storageSet(storage, HISTORY_KEY, next);
  return entry;
}

// Upstream removeHistory (App.jsx:921-931): drop the matching entry
// (tv matched per season+episode, movie per id+media_type).
export function removeHistory(
  storage: StorageLike,
  target: Pick<HistoryEntry, "id" | "media_type" | "season" | "episode">,
): HistoryEntry[] {
  const next = getHistory(storage).filter((h) => {
    if (h.id !== target.id || h.media_type !== target.media_type) return true;
    if (target.media_type === "tv") {
      return !(h.season === target.season && h.episode === target.episode);
    }
    return false;
  });
  storageSet(storage, HISTORY_KEY, next);
  return next;
}

// Upstream inProgress (App.jsx:952-961): history entries (tv needs
// season+episode) with pct > 2 && pct < 98 and not watched, newest first
// (upstream arrays are prepend-sorted, so the watchedAt-desc sort below
// is a no-op on upstream-written data), joined with pct + dlTime seconds.
export function getContinueWatching(storage: StorageLike = defaultStorage()): ContinueItem[] {
  const progress = getProgressMap(storage);
  const watched = getWatchedMap(storage);
  const out: ContinueItem[] = [];
  for (const entry of getHistory(storage)) {
    if (entry.media_type === "tv" && (entry.season == null || entry.episode == null)) continue;
    const pk =
      entry.media_type === "movie"
        ? "movie_" + entry.id
        : "tv_" + entry.id + "_s" + entry.season + "e" + entry.episode;
    if (isWatched(pk, watched)) continue;
    const pct = progress[pk];
    if (pct == null || !(pct > 2 && pct < 98)) continue;
    out.push({
      mediaType: entry.media_type,
      id: entry.id,
      title: entry.title,
      posterPath: entry.poster_path ?? null,
      season: entry.season,
      episode: entry.episode,
      episodeName: entry.episodeName,
      pct,
      seconds: getProgressSeconds(pk, storage),
      watchedAt: entry.watchedAt,
    });
  }
  out.sort((a, b) => b.watchedAt - a.watchedAt);
  return out;
}
