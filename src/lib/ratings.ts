// Age-rating selection ported from upstream src/utils/ageRating.js:
// CERT_TO_AGE maps per country, certToMinAge (with whitespace-stripped
// fallback match), isRestricted (minAge > limit), and the movie/TV cert
// selection rules (country then US fallback; movies prefer type 3 dates).
// Pure helpers take raw settings values, mirroring getAgeLimitSetting /
// getRatingCountry semantics over an injected raw reader.

import { tmdbFetch } from "./tmdb";

export const RATING_COUNTRIES = [
  { code: "US", label: "United States (MPAA / TV Parental)" },
  { code: "DE", label: "Germany (FSK)" },
  { code: "GB", label: "United Kingdom (BBFC)" },
  { code: "FR", label: "France (CNC)" },
  { code: "AU", label: "Australia (ACB)" },
  { code: "NZ", label: "New Zealand (OFLC)" },
  { code: "BR", label: "Brazil (DEJUS)" },
  { code: "CA", label: "Canada (CRTC)" },
  { code: "JP", label: "Japan (EIRIN)" },
];

export const CERT_TO_AGE: Record<string, Record<string, number>> = {
  US: {
    g: 0, nr: 0, "not rated": 0, unrated: 0, "tv-y": 0, "tv-y7": 7, "tv-g": 0,
    pg: 7, "tv-pg": 7, "pg-13": 13, "tv-13": 13, "tv-14": 14, r: 17,
    "nc-17": 18, "tv-ma": 18, x: 18,
  },
  DE: {
    "fsk 0": 0, "0": 0, "fsk 6": 6, "6": 6, "fsk 12": 12, "12": 12,
    "fsk 16": 16, "16": 16, "fsk 18": 18, "18": 18,
    "ab 0": 0, "ab 6": 6, "ab 12": 12, "ab 16": 16, "ab 18": 18,
  },
  GB: { u: 0, uc: 0, pg: 7, "12a": 12, "12": 12, "15": 15, "18": 18, r18: 18 },
  FR: { u: 0, g: 0, "tous publics": 0, "10": 10, "12": 12, "16": 16, "18": 18 },
  AU: {
    g: 0, pg: 7, m: 15, ma: 15, "ma 15+": 15, "ma15+": 15, r: 18,
    "r 18+": 18, "r18+": 18, "x 18+": 18, "x18+": 18, rc: 18,
  },
  NZ: {
    g: 0, pg: 7, m: 0, r13: 13, r15: 15, r16: 16, r18: 18, rp13: 13, rp16: 16,
  },
  BR: { l: 0, livre: 0, "10": 10, "12": 12, "14": 14, "16": 16, "18": 18 },
  CA: {
    g: 0, pg: 7, "14a": 14, "18a": 18, r: 18, a: 18, "13+": 13, "16+": 16, "18+": 18,
  },
  JP: {
    g: 0, pg12: 12, "pg-12": 12, r15: 15, "r-15": 15, r18: 18, "r-18": 18, "rz-18": 18,
  },
};

export function certToMinAge(cert: string | null | undefined, countryCode: string): number | null {
  if (!cert || !cert.trim()) return null;
  const map = CERT_TO_AGE[countryCode] || CERT_TO_AGE.US;
  const key = cert.trim().toLowerCase();
  if (key in map) return map[key];
  const stripped = key.replace(/\s+/g, "");
  for (const [k, v] of Object.entries(map)) {
    if (k.replace(/\s+/g, "") === stripped) return v;
  }
  return null;
}

export function isRestricted(
  contentMinAge: number | null | undefined,
  ageLimitSetting: number | null | undefined,
): boolean {
  if (ageLimitSetting === null || ageLimitSetting === undefined) return false;
  if (contentMinAge === null || contentMinAge === undefined) return false;
  return contentMinAge > ageLimitSetting;
}

export function getAgeLimitSetting(raw: unknown): number | null {
  if (raw === null || raw === undefined || raw === "") return null;
  const n = Number(raw);
  return Number.isFinite(n) ? n : null;
}

export function getRatingCountry(raw: unknown): string {
  return typeof raw === "string" && raw ? raw : "US";
}

export interface MovieRatingEntry {
  iso_3166_1?: string;
  release_dates?: Array<{ certification?: string; type?: number }>;
}

export interface TvRatingEntry {
  iso_3166_1?: string;
  rating?: string;
}

export interface SelectedCert {
  cert: string | null;
  minAge: number | null;
}

export function selectMovieCert(
  results: MovieRatingEntry[] | null | undefined,
  countryCode: string,
): SelectedCert {
  const codesToTry = countryCode !== "US" ? [countryCode, "US"] : ["US"];
  for (const code of codesToTry) {
    const entry = (results || []).find((r) => r.iso_3166_1 === code);
    if (!entry) continue;
    const dates = entry.release_dates || [];
    const sorted = [
      ...dates.filter((d) => d.type === 3),
      ...dates.filter((d) => d.type !== 3),
    ];
    const certEntry = sorted.find((d) => d.certification && d.certification.trim() !== "");
    if (certEntry) {
      const cert = (certEntry.certification as string).trim();
      return { cert, minAge: certToMinAge(cert, code) };
    }
  }
  return { cert: null, minAge: null };
}

export function selectTvCert(
  results: TvRatingEntry[] | null | undefined,
  countryCode: string,
): SelectedCert {
  const codesToTry = countryCode !== "US" ? [countryCode, "US"] : ["US"];
  for (const code of codesToTry) {
    const entry = (results || []).find((r) => r.iso_3166_1 === code);
    if (entry?.rating && entry.rating.trim() !== "") {
      const cert = entry.rating.trim();
      return { cert, minAge: certToMinAge(cert, code) };
    }
  }
  return { cert: null, minAge: null };
}

export interface RatedItemRef {
  mediaType: "movie" | "tv";
  id: number | string;
}

const RATINGS_CACHE_KEY = "streambert_ratingsCache";
const RATINGS_CACHE_TTL = 7 * 24 * 60 * 60 * 1000;

export interface RatingsStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface FetchRatedDeps {
  storage?: RatingsStorageLike | null;
  fetchMovie?: (id: number | string, apiKey: string, country: string) => Promise<SelectedCert>;
  fetchTv?: (id: number | string, apiKey: string, country: string) => Promise<SelectedCert>;
  nowMs?: number;
}

// Batch cert fetch mirroring upstream useRatings cache: seed from the
// 7-day streambert_ratingsCache, fetch missing sequentially, write the
// cache back once at the end. Returns a map keyed "{mediaType}_{id}".
export async function fetchRatedItems(
  items: RatedItemRef[],
  apiKey: string,
  countryCode: string,
  deps: FetchRatedDeps = {},
): Promise<Record<string, SelectedCert>> {
  const now = deps.nowMs ?? Date.now();
  const storage =
    deps.storage !== undefined
      ? deps.storage
      : (() => {
          try {
            return (globalThis as { localStorage?: RatingsStorageLike }).localStorage ?? null;
          } catch {
            return null;
          }
        })();
  let cache: Record<string, { cert: string | null; minAge: number | null; ts: number }> = {};
  if (storage) {
    try {
      const raw = storage.getItem(RATINGS_CACHE_KEY);
      const parsed: unknown = raw ? JSON.parse(raw) : null;
      if (parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)) {
        cache = parsed as typeof cache;
      }
    } catch {}
  }
  let dirty = false;
  for (const key of Object.keys(cache)) {
    if (now - (cache[key]?.ts ?? 0) > RATINGS_CACHE_TTL) {
      delete cache[key];
      dirty = true;
    }
  }
  const out: Record<string, SelectedCert> = {};
  const missing: RatedItemRef[] = [];
  for (const item of items) {
    const mapKey = item.mediaType + "_" + item.id;
    const cacheKey = mapKey + "_" + countryCode;
    const hit = cache[cacheKey];
    if (hit && now - hit.ts <= RATINGS_CACHE_TTL) {
      out[mapKey] = { cert: hit.cert, minAge: hit.minAge };
    } else {
      missing.push(item);
    }
  }
  const fetchMovie = deps.fetchMovie ?? fetchMovieRating;
  const fetchTv = deps.fetchTv ?? fetchTvRating;
  for (const item of missing) {
    const mapKey = item.mediaType + "_" + item.id;
    const cacheKey = mapKey + "_" + countryCode;
    try {
      const result =
        item.mediaType === "tv"
          ? await fetchTv(item.id, apiKey, countryCode)
          : await fetchMovie(item.id, apiKey, countryCode);
      cache[cacheKey] = { cert: result.cert, minAge: result.minAge, ts: now };
      dirty = true;
      out[mapKey] = result;
    } catch {
      out[mapKey] = { cert: null, minAge: null };
    }
  }
  if (dirty && storage) {
    try {
      storage.setItem(RATINGS_CACHE_KEY, JSON.stringify(cache));
    } catch {}
  }
  return out;
}

export function itemRestrictedFor(
  ratingsMap: Record<string, SelectedCert>,
  mediaType: "movie" | "tv",
  id: number | string,
  ageLimitSetting: number | null | undefined,
): boolean {
  const entry = ratingsMap[mediaType + "_" + id];
  return isRestricted(entry?.minAge, ageLimitSetting);
}

// Home row order/visibility pure logic (upstream homeLayout.js):
// order = saved known keys in saved positions, missing known keys
// appended in default position; visibility defaults true per row.
export function normalizeHomeRowOrder(
  saved: unknown,
  knownIds: string[],
  defaultOrder: string[],
): string[] {
  if (!Array.isArray(saved)) return [...defaultOrder];
  const known = new Set(knownIds);
  const filtered = saved.filter((x): x is string => typeof x === "string" && known.has(x));
  return [...filtered, ...defaultOrder.filter((id) => known.has(id) && !filtered.includes(id))];
}

export function resolveHomeVisibility(
  saved: unknown,
  knownIds: string[],
): Record<string, boolean> {
  const out: Record<string, boolean> = {};
  for (const id of knownIds) out[id] = true;
  if (saved !== null && typeof saved === "object" && !Array.isArray(saved)) {
    for (const [key, value] of Object.entries(saved as Record<string, unknown>)) {
      if (knownIds.includes(key)) out[key] = !!value;
    }
  }
  return out;
}

export async function fetchMovieRating(
  movieId: number | string,
  apiKey: string,
  countryCode: string,
): Promise<SelectedCert> {
  try {
    const data = await tmdbFetch<{ results?: MovieRatingEntry[] }>(
      "/movie/" + movieId + "/release_dates",
      apiKey,
    );
    return selectMovieCert(data.results || [], countryCode);
  } catch {
    return { cert: null, minAge: null };
  }
}

export async function fetchTvRating(
  tvId: number | string,
  apiKey: string,
  countryCode: string,
): Promise<SelectedCert> {
  try {
    const data = await tmdbFetch<{ results?: TvRatingEntry[] }>(
      "/tv/" + tvId + "/content_ratings",
      apiKey,
    );
    return selectTvCert(data.results || [], countryCode);
  } catch {
    return { cert: null, minAge: null };
  }
}
