// Player sources: faithful TypeScript port of the upstream Electron
// PLAYER_SOURCES table and helpers (streambert src/utils/api.js lines
// 136-515, plus buildCleanUserAgent in the upstream main process index.js).
//
// Intentional Tauri adaptations (behaviour otherwise identical):
// - fetchImdbId uses tmdbFetch from ./tmdb (the M1 port of upstream's
//   same-file tmdbFetch, with its cache/queue/error handling) instead of a
//   second local copy. Error messages are unchanged.
// - CLEAN_USER_AGENT mirrors upstream's load-time computation, but derives
//   the value from navigator.userAgent via cleanUserAgentFor() instead of
//   the Electron preload value. In Tauri the authoritative per-source UA is
//   set Rust-side at webview creation (M2-3); this renderer value is the
//   closest equivalent.

import { tmdbFetch } from "./tmdb";

export type SourceIdType = "tmdb" | "imdb" | "kinopoisk";

export type SourceId =
  | "vidsrc"
  | "vidfast"
  | "vidlove"
  | "aether"
  | "vidrift"
  | "vidnest"
  | "devideosrc"
  | "frembed"
  | "kinohub"
  | "hianime";

export interface PlayerSource {
  id: SourceId;
  label: string;
  tag: string | null;
  note: string | null;
  supportsProgress: boolean;
  progressViaFrames?: boolean;
  cleanUserAgent?: boolean;
  colorParam?: string | null;
  colorWithHash?: boolean;
  langParam?: string | null;
  params: Record<string, string>;
  movieUrl: (id: string | number) => string;
  tvUrl?: (
    id: string | number,
    season: string | number | null | undefined,
    ep: string | number | null | undefined,
  ) => string;
  animeUrl?: (anilistId: string | number, ep: string | number, lang: string) => string;
  idType?: SourceIdType;
  movieOnly?: boolean;
  skipResetGuard?: boolean;
  supportsAnime?: boolean;
  async?: boolean;
}

// ── Player Sources ────────────────────────────────────────────────────────────
// supportsProgress: true = executeJavaScript tracking works for this source
// cleanUserAgent:   true = load this source with the cleaned Chromium UA
//                   (default Electron UA minus the "Electron/x.y.z" and app
//                   tokens). Omit/false = Electron's untouched default UA.
// Documentation: https://vsembed.su/api/ , https://vidfast.vc ,
// https://vidlove.cc/#embed , https://rentry.co/aetherdomains ,
// https://vidrift.net/docs , https://vidnest.fun ,
// https://devideosrc.co/docs , https://frembed.bar/api-docs ,
// https://on.kinohub.vip/
export const PLAYER_SOURCES: PlayerSource[] = [
  {
    id: "vidsrc",
    label: "VidSrc",
    tag: null,
    note: null,
    supportsProgress: true,
    progressViaFrames: true, // video is in a nested iframe, needs main-process frame query
    colorParam: null, // vidsrc doesn't support color param
    langParam: "ds_lang", // ISO 639-1 language code
    params: {
      autoplay: "1",
    },
    movieUrl: (id) => `https://vsembed.su/embed/movie/${id}`,
    tvUrl: (id, season, ep) =>
      `https://vsembed.su/embed/tv/${id}/${season}/${ep}`,
  },
  {
    id: "vidfast",
    label: "Vidfast",
    tag: null,
    note: null,
    supportsProgress: true,
    cleanUserAgent: true,
    colorParam: "theme", // hex without # → e.g. "e50914"
    langParam: "sub",
    params: {
      autoPlay: "true",
      poster: "true",
      title: "true",
      pip: "hide",
    },
    movieUrl: (id) => `https://vidfast.vc/movie/${id}`,
    tvUrl: (id, season, ep) =>
      `https://vidfast.vc/tv/${id}/${season}/${ep}`,
  },
  {
    id: "vidlove",
    label: "Vidlove",
    tag: null,
    note: null,
    supportsProgress: true,
    colorParam: "primarycolor", // hex without # → e.g. "e50914"
    params: {
      autoplay: "true",
      autonext: "false",
      tour: "true",
      showNextEpisode: "false",
      hideautonext: "true",
      hidenextbutton: "true",
    },
    movieUrl: (id) => `https://player.vidlove.cc/embed/movie/${id}`,
    tvUrl: (id, season, ep) =>
      `https://player.vidlove.cc/embed/tv/${id}/${season}/${ep}`,
  },
  {
    id: "aether",
    label: "Aether",
    tag: null,
    note: "Multi Lang", // Has multiple audio languages
    supportsProgress: true,
    colorParam: null,
    langParam: null,
    params: {},
    movieUrl: (id) => `https://aether.ist/media/tmdb-movie-${id}`,
    tvUrl: (id, season, ep) =>
      `https://aether.ist/media/tmdb-tv-${id}/${season}/${ep}`,
  },
  {
    id: "vidrift",
    label: "Vidrift",
    tag: null,
    note: "Multi Lang, Anime ✓", // Has Anime sub/dub and multi language support but not with anilistId
    supportsProgress: true,
    colorParam: "brandColor",
    langParam: "sub",
    params: {
      title: "true",
      hide: "next,episodes,cast",
    },
    movieUrl: (id) => `https://embed.vidrift.net/embed/movie/${id}`,
    tvUrl: (id, season, ep) =>
      `https://embed.vidrift.net/embed/tv/${id}/${season}/${ep}`,
  },
  {
    id: "vidnest",
    label: "Vidnest",
    tag: null, // not anime-only -> works for movies/TV as well
    note: "Anime ✓",
    supportsProgress: true,
    progressViaFrames: false,
    supportsAnime: true, // has a dedicated anime route (AniList id + sub/dub)
    colorParam: null, // no accent-colour query param documented
    langParam: null,
    params: {},
    movieUrl: (id) => `https://vidnest.fun/movie/${id}`,
    tvUrl: (id, season, ep) => `https://vidnest.fun/tv/${id}/${season}/${ep}`,
    // Anime route: AniList id (not TMDB), episode number, "sub" | "dub"
    animeUrl: (anilistId, ep, lang) =>
      `https://vidnest.fun/anime/${anilistId}/${ep}/${lang}`,
  },
  {
    id: "devideosrc",
    label: "DeVideoSrc",
    tag: null,
    note: "🇩🇪",
    supportsProgress: true,
    progressViaFrames: true, // player may sit in a nested provider iframe -> main-process frame query
    skipResetGuard: true, // no quality-change reset -> don't "seek back" after a manual rewind
    idType: "imdb", // needs an IMDb ID (tt…) instead of the TMDB ID
    colorParam: "color", // hex WITH # (URLSearchParams encodes it as %23)
    colorWithHash: true,
    langParam: null,
    params: {
      autoplay: "1",
      muted: "0",
    },
    movieUrl: (id) => `https://devideosrc.co/custom/movie/${id}`,
    tvUrl: (id, season, ep) =>
      `https://devideosrc.co/custom/serial/${id}/${season}/${ep}`,
  },
  {
    id: "frembed",
    label: "Frembed",
    tag: null, // movies, TV and anime (anime uses the normal movie/serie endpoints)
    note: "🇫🇷",
    supportsProgress: true,
    progressViaFrames: true,
    skipResetGuard: true, // no quality-change reset -> don't "seek back" after a manual rewind
    colorParam: null,
    langParam: null,
    params: {},
    movieUrl: (id) => `https://frembed.uno/embed/movie/${id}`,
    tvUrl: (id, season, ep) =>
      `https://frembed.uno/embed/serie/${id}?sa=${season}&epi=${ep}`,
  },
  {
    id: "kinohub",
    label: "KinoHub",
    tag: null,
    note: "🇷🇺",
    supportsProgress: true,
    progressViaFrames: true, // player may sit in a nested iframe -> main-process frame query
    idType: "kinopoisk", // needs a Kinopoisk ID (resolved via Wikidata)
    movieOnly: true, // series support not implemented yet
    colorParam: null,
    langParam: null,
    params: {},
    movieUrl: (id) => `https://on.kinohub.vip/movie/${id}`,
  },
  {
    id: "hianime",
    label: "HiAnime",
    tag: "ANIME",
    note: null,
    supportsProgress: true,
    async: true,
    params: {},
    movieUrl: (_id) => "https://hianime.at",
    tvUrl: (_id, _season, _ep) => "https://hianime.at",
  },
];

// Sources that require a transparent webRequest intercept to load properly
export const NEEDS_INTERCEPT: SourceId[] = ["vidsrc", "devideosrc", "frembed", "kinohub"];

export function getSourceUrl(
  sourceId: SourceId | (string & {}),
  type: string,
  id: string | number | null | undefined,
  season?: string | number | null,
  ep?: string | number | null,
  extraParams: Record<string, string | number | boolean | null | undefined> = {},
  // Optional: accent hex (with or without #) and subtitle ISO lang code
  accentColor: string | null = null,
  subtitleLang: string | null = null,
): string | null {
  const src =
    PLAYER_SOURCES.find((s) => s.id === sourceId) ?? PLAYER_SOURCES[0];
  // No usable ID yet (e.g. IMDb/Kinopoisk ID still being resolved) -> no URL
  if (!id) return null;
  // Movie-only source requested for a series -> no URL
  if (type !== "movie" && !src.tvUrl) return null;
  const baseUrl =
    type === "movie" ? src.movieUrl(id) : src.tvUrl!(id, season, ep);
  const url = new URL(baseUrl);

  Object.entries(src.params).forEach(([key, value]) => {
    url.searchParams.set(key, value);
  });

  // Inject accent color into the player if the source supports it
  if (accentColor && src.colorParam) {
    const hex = accentColor.replace(/^#/, "");
    url.searchParams.set(src.colorParam, src.colorWithHash ? `#${hex}` : hex);
  }

  if (subtitleLang && src.langParam) {
    url.searchParams.set(src.langParam, subtitleLang);
  }

  Object.entries(extraParams).forEach(([key, value]) => {
    if (value != null) {
      url.searchParams.set(key, String(value));
    }
  });

  return url.toString();
}

// ── Per-source user agent ─────────────────────────────────────────────────────
// Upstream buildCleanUserAgent() (main process): the default UA minus the
// "Electron/x.y.z" and "streambert/x.y.z" tokens. Regexes are ported
// exactly (case-insensitive, first occurrence only, no /g flag).
export function cleanUserAgentFor(navUserAgent: string): string {
  return navUserAgent
    .replace(/\s?Electron\/\S+/i, "")
    .replace(/\s?streambert\/\S+/i, "")
    .trim();
}

// Upstream: (typeof window !== "undefined" && window.electron?.cleanUserAgent) || ""
// Tauri adaptation: UA source is navigator.userAgent; the authoritative
// per-source UA is set Rust-side at webview creation (M2-3).
export const CLEAN_USER_AGENT: string = cleanUserAgentFor(
  typeof navigator !== "undefined" && typeof navigator.userAgent === "string"
    ? navigator.userAgent
    : "",
);

// Source should be loaded with the cleaned Chromium UA
export const sourceUsesCleanUa = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.cleanUserAgent ?? false;

export const sourceNeedsImdb = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.idType === "imdb";

// ── TMDB -> IMDb ID conversion ────────────────────────────────────────────────
// IMDb IDs never change, so they are cached for the whole session (separately
// from the 5 min tmdbFetch cache). In-flight requests are de-duplicated.
const _imdbCache = new Map<string, string>(); // "movie:123" -> "tt0123456"
const _imdbPending = new Map<string, Promise<string>>(); // "movie:123" -> Promise<string>

/**
 * Resolve the IMDb ID for a TMDB movie / TV show.
 * @param type "movie" | "tv" (any non-"movie" value is treated as "tv", as upstream)
 * @returns e.g. "tt0133093" (rejects if TMDB has none)
 */
export function fetchImdbId(
  type: string,
  tmdbId: string | number,
  apiKey: string,
): Promise<string> {
  const kind = type === "movie" ? "movie" : "tv";
  const key = `${kind}:${tmdbId}`;
  if (_imdbCache.has(key)) return Promise.resolve(_imdbCache.get(key)!);
  if (_imdbPending.has(key)) return _imdbPending.get(key)!;

  const p = tmdbFetch<{ imdb_id?: string | null }>(
    `/${kind}/${tmdbId}/external_ids`,
    apiKey,
  )
    .then((data) => {
      const imdb = data?.imdb_id;
      if (!imdb || !/^tt\d+$/.test(imdb)) {
        throw new Error(`No IMDb ID found for TMDB ${kind} ${tmdbId}`);
      }
      _imdbCache.set(key, imdb);
      return imdb;
    })
    .finally(() => _imdbPending.delete(key));
  _imdbPending.set(key, p);
  return p;
}

// Which ID a source expects: "tmdb" (default) | "imdb" | "kinopoisk"
export const sourceIdType = (sourceId: SourceId | (string & {})): SourceIdType =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.idType ?? "tmdb";

export const sourceNeedsKinopoisk = (sourceId: SourceId | (string & {})): boolean =>
  sourceIdType(sourceId) === "kinopoisk";

// Source can only play movies (no series route yet)
export const sourceIsMovieOnly = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.movieOnly ?? false;

// ── TMDB -> Kinopoisk ID conversion (via Wikidata) ────────────────────────────
// Wikidata properties: P2603 Kinopoisk film ID, P4947 TMDB movie ID,
// P4983 TMDB TV series ID, P345 IMDb ID.
// Kinopoisk IDs never change -> cached for the whole session, in-flight
// requests are de-duplicated.
const WIKIDATA_SPARQL = "https://query.wikidata.org/sparql";
const _kpCache = new Map<string, string>(); // "movie:123" -> "5494049"
const _kpPending = new Map<string, Promise<string>>(); // "movie:123" -> Promise<string>

type WikidataResponse = {
  results?: { bindings?: Array<{ kp?: { value?: string } }> };
};

// value is validated by the callers (digits / tt+digits) before interpolation
async function _wikidataKinopoisk(
  prop: string,
  value: string,
): Promise<string | null> {
  const query = `SELECT ?kp WHERE { ?item wdt:${prop} "${value}" . ?item wdt:P2603 ?kp . } LIMIT 1`;
  const res = await fetch(
    `${WIKIDATA_SPARQL}?format=json&query=${encodeURIComponent(query)}`,
  );
  if (!res.ok) throw new Error(`Wikidata ${res.status}`);
  const data = (await res.json()) as WikidataResponse;
  const kp = data?.results?.bindings?.[0]?.kp?.value;
  return typeof kp === "string" && /^\d+$/.test(kp) ? kp : null;
}

/**
 * Resolve the Kinopoisk ID for a TMDB movie / TV show via Wikidata.
 * 1st try: TMDB ID, 2nd try (fallback): IMDb ID.
 * @returns e.g. "5494049" (rejects if Wikidata has none)
 */
export function fetchKinopoiskId(
  type: string,
  tmdbId: string | number,
  apiKey: string,
): Promise<string> {
  const kind = type === "movie" ? "movie" : "tv";
  const key = `${kind}:${tmdbId}`;
  if (_kpCache.has(key)) return Promise.resolve(_kpCache.get(key)!);
  if (_kpPending.has(key)) return _kpPending.get(key)!;

  const p = (async () => {
    if (!/^\d+$/.test(String(tmdbId))) {
      throw new Error(`Invalid TMDB id ${tmdbId}`);
    }
    const tmdbProp = kind === "movie" ? "P4947" : "P4983";
    let kp = await _wikidataKinopoisk(tmdbProp, String(tmdbId));
    if (!kp) {
      // Fallback: some Wikidata items only carry the IMDb ID
      const imdb = await fetchImdbId(kind, tmdbId, apiKey).catch(() => null);
      if (imdb && /^tt\d+$/.test(imdb)) {
        kp = await _wikidataKinopoisk("P345", imdb);
      }
    }
    if (!kp) throw new Error(`No Kinopoisk ID found for TMDB ${kind} ${tmdbId}`);
    _kpCache.set(key, kp);
    return kp;
  })().finally(() => _kpPending.delete(key));
  _kpPending.set(key, p);
  return p;
}

export const sourceSupportsProgress = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.supportsProgress ?? false;

export const sourceProgressViaFrames = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.progressViaFrames ?? false;

export const sourceSkipsResetGuard = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.skipResetGuard ?? false;

export const sourceIsAsync = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.async ?? false;

// Source has its own anime route (AniList id + sub/dub) but is not anime-only
export const sourceSupportsAnime = (sourceId: SourceId | (string & {})): boolean =>
  PLAYER_SOURCES.find((s) => s.id === sourceId)?.supportsAnime ?? false;

// Source is usable for anime: anime-only (tagged) or anime-capable
export const sourceIsAnimeCapable = (sourceId: SourceId | (string & {})): boolean => {
  const src = PLAYER_SOURCES.find((s) => s.id === sourceId);
  return !!(src && (src.tag || src.supportsAnime));
};

/**
 * Build the anime-route URL for sources that support it (e.g. Vidnest).
 * @param anilistId AniList media id of the season/movie
 * @param episode   episode number inside that AniList entry
 * @param dubMode   "sub" (default) | "dub" (any non-"dub" value becomes "sub")
 * @returns null if the source has no anime route or id is missing
 */
export function getAnimeSourceUrl(
  sourceId: SourceId | (string & {}),
  anilistId: string | number | null | undefined,
  episode: string | number | null | undefined,
  dubMode: string = "sub",
  extraParams: Record<string, string | number | boolean | null | undefined> = {},
): string | null {
  const src = PLAYER_SOURCES.find((s) => s.id === sourceId);
  if (!src?.animeUrl || !anilistId || !episode) return null;
  const url = new URL(
    src.animeUrl(anilistId, episode, dubMode === "dub" ? "dub" : "sub"),
  );
  Object.entries(src.params).forEach(([k, v]) =>
    url.searchParams.set(k, v),
  );
  Object.entries(extraParams).forEach(([k, v]) => {
    if (v != null) url.searchParams.set(k, String(v));
  });
  return url.toString();
}

// Return the next non-async source after `currentId` in PLAYER_SOURCES order
export function getNextNonAsyncSource(currentId: SourceId | (string & {})): SourceId | null {
  const nonAsync = PLAYER_SOURCES.filter((s) => !s.async);
  if (nonAsync.length === 0) return null;
  const idx = nonAsync.findIndex((s) => s.id === currentId);
  // If currentId is itself non-async, return the next one (wrap around).
  // If currentId is async (e.g. HiAnime), just return the first non-async.
  if (idx < 0) return nonAsync[0].id;
  return nonAsync[(idx + 1) % nonAsync.length].id;
}
