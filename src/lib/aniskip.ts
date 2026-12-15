// AniSkip API v2 port (upstream src/utils/aniSkip.js): endpoint, params,
// response mapping, 7-day localStorage cache, and failure tolerance are
// mirrored; any fetch/parse failure yields null (no skip UI, silent).
// Pure decision helpers (rangeAt/decideAutoSkip) are factored for tests.

export interface SkipRange {
  startTime: number;
  endTime: number;
}

export interface SkipTimings {
  intro?: SkipRange;
  outro?: SkipRange;
}

export type SkipSegment = "intro" | "outro";
export type IntroSkipMode = "off" | "auto" | "manual";

export interface SkipStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

const ANISKIP_API = "https://api.aniskip.com/v2";
const CACHE_KEY = "streambert_aniskipCache";
const CACHE_TTL = 1000 * 60 * 60 * 24 * 7; // 7 days

export function normalizeIntroSkipMode(value: unknown): IntroSkipMode {
  return value === "auto" || value === "manual" ? value : "off";
}

function finiteRange(value: unknown): SkipRange | null {
  if (value === null || typeof value !== "object") return null;
  const rec = value as Record<string, unknown>;
  const start = rec.startTime;
  const end = rec.endTime;
  if (typeof start !== "number" || typeof end !== "number") return null;
  if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return null;
  return { startTime: start, endTime: end };
}

// Map an AniSkip results array to timings: op/mixed-op -> intro,
// ed/mixed-ed -> outro (upstream aniSkip.js mapping). Malformed entries
// are skipped; an empty mapping yields null.
export function mapSkipRanges(results: unknown): SkipTimings | null {
  if (!Array.isArray(results)) return null;
  const out: SkipTimings = {};
  for (const entry of results) {
    if (entry === null || typeof entry !== "object") continue;
    const rec = entry as Record<string, unknown>;
    const range = finiteRange(rec.interval);
    if (!range) continue;
    if (rec.skipType === "op" || rec.skipType === "mixed-op") out.intro = range;
    else if (rec.skipType === "ed" || rec.skipType === "mixed-ed") out.outro = range;
  }
  return out.intro || out.outro ? out : null;
}

// Inside-range check mirroring upstream TVPage tick: ct >= startTime &&
// ct < endTime - 1 (1s safety margin before the segment end).
export function rangeAt(
  timings: SkipTimings | null | undefined,
  currentTime: number,
): { segment: SkipSegment; range: SkipRange } | null {
  if (!timings || !Number.isFinite(currentTime)) return null;
  const intro = timings.intro;
  if (intro && currentTime >= intro.startTime && currentTime < intro.endTime - 1) {
    return { segment: "intro", range: intro };
  }
  const outro = timings.outro;
  if (outro && currentTime >= outro.startTime && currentTime < outro.endTime - 1) {
    return { segment: "outro", range: outro };
  }
  return null;
}

export function segmentKey(episodeKey: string, segment: SkipSegment): string {
  return episodeKey + ":" + segment;
}

export type AutoSkipDecision =
  | { action: "seek"; segment: SkipSegment; endTime: number; key: string }
  | { action: "rearm" }
  | { action: "none" };

// Auto-skip decision: seek once per range entry (tracked by segment key);
// seeking back before a range start re-arms it. Manual/off never seek.
export function decideAutoSkip(args: {
  mode: IntroSkipMode;
  timings: SkipTimings | null | undefined;
  currentTime: number;
  lastSkippedKey: string | null;
  episodeKey: string;
}): AutoSkipDecision {
  if (args.mode !== "auto" || !args.timings) return { action: "none" };
  const hit = rangeAt(args.timings, args.currentTime);
  if (hit) {
    const key = segmentKey(args.episodeKey, hit.segment);
    if (args.lastSkippedKey === key) return { action: "none" };
    return { action: "seek", segment: hit.segment, endTime: hit.range.endTime, key };
  }
  const last = args.lastSkippedKey;
  if (last) {
    for (const segment of ["intro", "outro"] as SkipSegment[]) {
      if (last === segmentKey(args.episodeKey, segment)) {
        const range = args.timings[segment];
        if (range && args.currentTime < range.startTime) return { action: "rearm" };
      }
    }
  }
  return { action: "none" };
}

interface CacheEntry { data: SkipTimings | null; expiresAt: number }

function defaultStorage(): SkipStorageLike | null {
  try {
    const s = (globalThis as { localStorage?: SkipStorageLike }).localStorage;
    return s ?? null;
  } catch {
    return null;
  }
}

function getCache(storage: SkipStorageLike | null): Record<string, CacheEntry> {
  if (!storage) return {};
  try {
    const raw = storage.getItem(CACHE_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : {};
    return parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, CacheEntry>)
      : {};
  } catch {
    return {};
  }
}

function setCache(storage: SkipStorageLike | null, cache: Record<string, CacheEntry>): void {
  if (!storage) return;
  try {
    storage.setItem(CACHE_KEY, JSON.stringify(cache));
  } catch {}
}

export interface AniSkipDeps {
  fetchFn?: (url: string) => Promise<Response>; 
  storage?: SkipStorageLike | null;
}

// Fetch intro/outro timings for a MAL episode with the upstream 7-day
// cache. 404/no-data caches null; any other failure returns null uncached
// (upstream aniSkip.js semantics). Never throws.
export async function fetchAniSkipTimings(
  malId: number | null | undefined,
  episodeNumber: number | null | undefined,
  deps: AniSkipDeps = {},
): Promise<SkipTimings | null> {
  if (!malId || !episodeNumber) return null;
  const storage = deps.storage !== undefined ? deps.storage : defaultStorage();
  const cacheKey = malId + "_" + episodeNumber;
  const cache = getCache(storage);
  const hit = cache[cacheKey];
  if (hit && Date.now() < hit.expiresAt) return hit.data;
  const doFetch = deps.fetchFn ?? ((url: string) => fetch(url));
  try {
    const url =
      ANISKIP_API + "/skip-times/" + malId + "/" + episodeNumber +
      "?types[]=op&types[]=ed&types[]=mixed-op&types[]=mixed-ed&episodeLength=0";
    const res = await doFetch(url);
    if (res.status === 404) {
      cache[cacheKey] = { data: null, expiresAt: Date.now() + CACHE_TTL };
      setCache(storage, cache);
      return null;
    }
    if (!res.ok) return null;
    const data: unknown = await res.json();
    if (data === null || typeof data !== "object") return null;
    const rec = data as Record<string, unknown>;
    if (!rec.found || !Array.isArray(rec.results) || rec.results.length === 0) {
      cache[cacheKey] = { data: null, expiresAt: Date.now() + CACHE_TTL };
      setCache(storage, cache);
      return null;
    }
    const timings = mapSkipRanges(rec.results);
    cache[cacheKey] = { data: timings, expiresAt: Date.now() + CACHE_TTL };
    setCache(storage, cache);
    return timings;
  } catch {
    return null;
  }
}
