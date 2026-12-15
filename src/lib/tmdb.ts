const TMDB_BASE = "https://api.themoviedb.org/3";
const IMG_BASE = "https://image.tmdb.org/t/p";

// Read lazily from localStorage so it always reflects the current setting.
function getTmdbLanguage(): string {
  try {
    const raw = localStorage.getItem("streambert_tmdbLang");
    return raw ? (JSON.parse(raw) as string) : "en-US";
  } catch {
    return "en-US";
  }
}

function withLanguage(path: string): string {
  const lang = getTmdbLanguage();
  const sep = path.includes("?") ? "&" : "?";
  return `${path}${sep}language=${encodeURIComponent(lang)}`;
}

export function imgUrl(path: string | null | undefined, size = "w500"): string | null {
  return path ? `${IMG_BASE}/${size}${path}` : null;
}

type ErrorHandler = () => void;
let _onAuthError: ErrorHandler | null = null;
let _onUnreachable: ErrorHandler | null = null;

// Upstream parity extension point: intentionally unused in M1's single-writer
// design — the page classifies failures from thrown TmdbError codes instead.
export function setApiErrorHandlers(onAuth: ErrorHandler, onUnreachable: ErrorHandler): void {
  _onAuthError = onAuth;
  _onUnreachable = onUnreachable;
}

// In-memory TMDB response cache (session-scoped); TTL 5 minutes.
const _tmdbCache = new Map<string, { data: unknown; expiresAt: number }>();
const TMDB_CACHE_TTL = 5 * 60 * 1000;

export function clearTmdbCache(): void {
  _tmdbCache.clear();
  try {
    localStorage.removeItem("streambert_trendingCache");
  } catch {}
}

// Request queue: max 4 concurrent TMDB fetches.
let _inflight = 0;
const MAX_INFLIGHT = 4;
const _waiters: Array<() => void> = [];

function _acquireSlot(): Promise<void> {
  if (_inflight < MAX_INFLIGHT) {
    _inflight++;
    return Promise.resolve();
  }
  return new Promise((resolve) => _waiters.push(resolve));
}

function _releaseSlot(): void {
  _inflight--;
  if (_waiters.length > 0) {
    _inflight++;
    _waiters.shift()?.();
  }
}

export type TmdbErrorCode = "auth" | "unreachable" | "http";

export class TmdbError extends Error {
  readonly code: TmdbErrorCode;
  readonly status: number | undefined;
  constructor(code: TmdbErrorCode, message: string, status?: number) {
    super(message);
    this.name = "TmdbError";
    this.code = code;
    this.status = status;
  }
}

// Small non-crypto hash so raw bearer tokens never sit in cache keys.
function hashKey(input: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < input.length; i++) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h.toString(16).padStart(8, "0");
}

export async function tmdbFetch<T = unknown>(path: string, apiKey: string): Promise<T> {
  const localizedPath = withLanguage(path);
  const cacheKey = `${hashKey(apiKey)}|${localizedPath}`;
  const cached = _tmdbCache.get(cacheKey);
  if (cached && Date.now() < cached.expiresAt) return cached.data as T;

  await _acquireSlot();

  // Manual timeout controller: AbortSignal.timeout is missing in older WebKit.
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 15000);

  let res: Response;
  try {
    res = await fetch(`${TMDB_BASE}${localizedPath}`, {
      headers: { Authorization: `Bearer ${apiKey}` },
      signal: controller.signal,
    });
  } catch {
    clearTimeout(timer);
    _releaseSlot();
    _onUnreachable?.();
    throw new TmdbError("unreachable", "TMDB unreachable");
  }

  // Slot held only during the in-flight request, not during res.json().
  // The timeout stays armed until the body parse settles (finally below).
  _releaseSlot();

  try {
    if (res.status === 401 || res.status === 403) {
      _onAuthError?.();
      throw new TmdbError("auth", `TMDB ${res.status}`, res.status);
    }

    if (!res.ok) throw new TmdbError("http", `TMDB ${res.status}`, res.status);
    const data = (await res.json()) as T;
    _tmdbCache.set(cacheKey, { data, expiresAt: Date.now() + TMDB_CACHE_TTL });

    // Evict stale entries first; if still over cap, evict oldest-inserted.
    if (_tmdbCache.size > 80) {
      const now = Date.now();
      for (const [k, v] of _tmdbCache) {
        if (now >= v.expiresAt) _tmdbCache.delete(k);
      }
      for (const k of _tmdbCache.keys()) {
        if (_tmdbCache.size <= 80) break;
        _tmdbCache.delete(k);
      }
    }

    return data;
  } finally {
    clearTimeout(timer);
  }
}
