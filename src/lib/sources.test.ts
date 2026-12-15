// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  CLEAN_USER_AGENT,
  NEEDS_INTERCEPT,
  PLAYER_SOURCES,
  cleanUserAgentFor,
  fetchImdbId,
  fetchKinopoiskId,
  getAnimeSourceUrl,
  getNextNonAsyncSource,
  getSourceUrl,
  sourceIdType,
  sourceIsAnimeCapable,
  sourceIsAsync,
  sourceIsMovieOnly,
  sourceNeedsImdb,
  sourceNeedsKinopoisk,
  sourceProgressViaFrames,
  sourceSkipsResetGuard,
  sourceSupportsAnime,
  sourceSupportsProgress,
  sourceUsesCleanUa,
} from "./sources";
import type { PlayerSource } from "./sources";

function byId(id: string): PlayerSource {
  const src = PLAYER_SOURCES.find((s) => s.id === id);
  if (!src) throw new Error(`unknown source ${id}`);
  return src;
}

// ── PLAYER_SOURCES table ──────────────────────────────────────────────────────

test("PLAYER_SOURCES carries all 10 sources in upstream order", () => {
  expect(PLAYER_SOURCES.map((s) => s.id)).toEqual([
    "vidsrc",
    "vidfast",
    "vidlove",
    "aether",
    "vidrift",
    "vidnest",
    "devideosrc",
    "frembed",
    "kinohub",
    "hianime",
  ]);
});

test("NEEDS_INTERCEPT matches upstream exactly", () => {
  expect(NEEDS_INTERCEPT).toEqual(["vidsrc", "devideosrc", "frembed", "kinohub"]);
});

test("field-level fidelity spot checks", () => {
  const vidfast = byId("vidfast");
  expect(vidfast.cleanUserAgent).toBe(true);
  expect(vidfast.colorParam).toBe("theme");
  expect(vidfast.langParam).toBe("sub");
  expect(vidfast.label).toBe("Vidfast");

  const devideosrc = byId("devideosrc");
  expect(devideosrc.colorWithHash).toBe(true);
  expect(devideosrc.colorParam).toBe("color");
  expect(devideosrc.idType).toBe("imdb");
  expect(devideosrc.skipResetGuard).toBe(true);
  expect(devideosrc.note).toBe("🇩🇪");

  const vidnest = byId("vidnest");
  expect(vidnest.progressViaFrames).toBe(false);
  expect(vidnest.supportsAnime).toBe(true);
  expect(vidnest.note).toBe("Anime ✓");

  const hianime = byId("hianime");
  expect(hianime.tag).toBe("ANIME");
  expect(hianime.async).toBe(true);
  // Upstream hianime entries carry no color/lang fields at all
  expect(hianime.colorParam).toBeUndefined();
  expect(hianime.langParam).toBeUndefined();

  // Upstream vidlove carries no langParam field
  expect(byId("vidlove").langParam).toBeUndefined();
  expect(byId("vidlove").colorParam).toBe("primarycolor");

  expect(byId("aether").note).toBe("Multi Lang");
  expect(byId("vidrift").note).toBe("Multi Lang, Anime ✓");
  expect(byId("vidrift").colorParam).toBe("brandColor");
  expect(byId("vidsrc").langParam).toBe("ds_lang");
  expect(byId("vidsrc").colorParam).toBeNull();
  expect(byId("kinohub").note).toBe("🇷🇺");
  expect(byId("frembed").note).toBe("🇫🇷");
});

// ── URL builders (direct) ─────────────────────────────────────────────────────

const BUILDER_CASES: Array<[string, string, string | null]> = [
  ["vidsrc", "https://vsembed.su/embed/movie/550", "https://vsembed.su/embed/tv/1396/2/5"],
  ["vidfast", "https://vidfast.vc/movie/550", "https://vidfast.vc/tv/1396/2/5"],
  ["vidlove", "https://player.vidlove.cc/embed/movie/550", "https://player.vidlove.cc/embed/tv/1396/2/5"],
  ["aether", "https://aether.ist/media/tmdb-movie-550", "https://aether.ist/media/tmdb-tv-1396/2/5"],
  ["vidrift", "https://embed.vidrift.net/embed/movie/550", "https://embed.vidrift.net/embed/tv/1396/2/5"],
  ["vidnest", "https://vidnest.fun/movie/550", "https://vidnest.fun/tv/1396/2/5"],
  ["devideosrc", "https://devideosrc.co/custom/movie/550", "https://devideosrc.co/custom/serial/1396/2/5"],
  ["frembed", "https://frembed.uno/embed/movie/550", "https://frembed.uno/embed/serie/1396?sa=2&epi=5"],
  ["kinohub", "https://on.kinohub.vip/movie/550", null],
  ["hianime", "https://hianime.at", "https://hianime.at"],
];

for (const [id, movie, tv] of BUILDER_CASES) {
  test(`${id} movieUrl/tvUrl`, () => {
    const src = byId(id);
    expect(src.movieUrl(550)).toBe(movie);
    if (tv === null) {
      expect(src.tvUrl).toBeUndefined();
    } else {
      expect(src.tvUrl?.(1396, 2, 5)).toBe(tv);
    }
  });
}

test("devideosrc builders take an IMDb id", () => {
  const src = byId("devideosrc");
  expect(src.movieUrl("tt0137523")).toBe("https://devideosrc.co/custom/movie/tt0137523");
  expect(src.tvUrl?.("tt0137523", 2, 5)).toBe(
    "https://devideosrc.co/custom/serial/tt0137523/2/5",
  );
});

test("kinohub movieUrl takes a Kinopoisk id", () => {
  expect(byId("kinohub").movieUrl("5494049")).toBe(
    "https://on.kinohub.vip/movie/5494049",
  );
  expect(byId("kinohub").movieOnly).toBe(true);
});

test("vidnest animeUrl builds the AniList sub/dub route", () => {
  const animeUrl = byId("vidnest").animeUrl;
  expect(animeUrl?.(21087, 3, "sub")).toBe("https://vidnest.fun/anime/21087/3/sub");
  expect(animeUrl?.(21087, 3, "dub")).toBe("https://vidnest.fun/anime/21087/3/dub");
  expect(byId("vidsrc").animeUrl).toBeUndefined();
});

// ── getSourceUrl param assembly ───────────────────────────────────────────────

test("getSourceUrl vidfast: theme without hash, sub lang, ordered params", () => {
  const url = getSourceUrl("vidfast", "movie", 550, null, null, {}, "e50914", "en");
  expect(url).toBe(
    "https://vidfast.vc/movie/550?autoPlay=true&poster=true&title=true&pip=hide&theme=e50914&sub=en",
  );
});

test("getSourceUrl vidfast: hash accent is stripped before theme", () => {
  const url = getSourceUrl("vidfast", "movie", 550, null, null, {}, "#e50914");
  expect(url).not.toBeNull();
  expect(new URL(url!).searchParams.get("theme")).toBe("e50914");
});

test("getSourceUrl devideosrc: color with hash encodes as %23", () => {
  const withHash = getSourceUrl("devideosrc", "movie", "tt0137523", null, null, {}, "#f5c518");
  expect(withHash).toBe(
    "https://devideosrc.co/custom/movie/tt0137523?autoplay=1&muted=0&color=%23f5c518",
  );
  expect(new URL(withHash!).searchParams.get("color")).toBe("#f5c518");

  const withoutHash = getSourceUrl("devideosrc", "movie", "tt0137523", null, null, {}, "f5c518");
  expect(new URL(withoutHash!).searchParams.get("color")).toBe("#f5c518");
});

test("getSourceUrl vidsrc: ds_lang, color ignored (colorParam null)", () => {
  const url = getSourceUrl("vidsrc", "movie", 550, null, null, {}, "e50914", "de");
  expect(url).toBe("https://vsembed.su/embed/movie/550?autoplay=1&ds_lang=de");
});

test("getSourceUrl vidrift: exact URL with title/hide encoded, brandColor, sub lang", () => {
  expect(getSourceUrl("vidrift", "movie", 550, null, null, {}, "#e50914", "en")).toBe(
    "https://embed.vidrift.net/embed/movie/550?title=true&hide=next%2Cepisodes%2Ccast&brandColor=e50914&sub=en",
  );
});

test("getSourceUrl vidlove: exact full movie URL in upstream query order", () => {
  expect(getSourceUrl("vidlove", "movie", 550, null, null)).toBe(
    "https://player.vidlove.cc/embed/movie/550?autoplay=true&autonext=false&tour=true&showNextEpisode=false&hideautonext=true&hidenextbutton=true",
  );
});

test("getSourceUrl aether: no colorParam/langParam, accent and lang ignored", () => {
  const url = getSourceUrl("aether", "movie", 550, null, null, {}, "e50914", "en");
  expect(url).toBe("https://aether.ist/media/tmdb-movie-550");
});

test("getSourceUrl vidlove: primarycolor without hash", () => {
  const url = getSourceUrl("vidlove", "movie", 550, null, null, {}, "#00ff00");
  expect(url).not.toBeNull();
  expect(new URL(url!).searchParams.get("primarycolor")).toBe("00ff00");
});

test("getSourceUrl frembed tv keeps ?sa=&epi= query through URL parsing", () => {
  expect(getSourceUrl("frembed", "tv", 1396, 2, 5)).toBe(
    "https://frembed.uno/embed/serie/1396?sa=2&epi=5",
  );
});

test("getSourceUrl kinohub: tv request returns null (movie-only)", () => {
  expect(getSourceUrl("kinohub", "tv", "5494049", 1, 1)).toBeNull();
  expect(getSourceUrl("kinohub", "movie", "5494049", null, null)).toBe(
    "https://on.kinohub.vip/movie/5494049",
  );
});

test("getSourceUrl unknown source falls back to vidsrc (upstream behaviour)", () => {
  expect(getSourceUrl("nope", "movie", 550, null, null)).toBe(
    "https://vsembed.su/embed/movie/550?autoplay=1",
  );
});

test("getSourceUrl missing id returns null", () => {
  expect(getSourceUrl("vidsrc", "movie", null)).toBeNull();
  expect(getSourceUrl("vidsrc", "movie", undefined)).toBeNull();
  expect(getSourceUrl("vidsrc", "movie", "")).toBeNull();
});

test("getSourceUrl extraParams override src params, null values skipped", () => {
  const url = getSourceUrl("vidlove", "movie", 550, null, null, {
    autoplay: "0",
    skipped: null,
    empty: "",
  });
  expect(url).not.toBeNull();
  const parsed = new URL(url!);
  expect(parsed.searchParams.get("autoplay")).toBe("0");
  expect(parsed.searchParams.has("skipped")).toBe(false);
  expect(parsed.searchParams.get("empty")).toBe("");
  expect(parsed.searchParams.get("tour")).toBe("true");
});

test("getSourceUrl hianime returns the bare site URL", () => {
  expect(getSourceUrl("hianime", "movie", 550, null, null)).toBe("https://hianime.at/");
});

// ── Flag helpers ──────────────────────────────────────────────────────────────

test("sourceUsesCleanUa: vidfast only", () => {
  expect(sourceUsesCleanUa("vidfast")).toBe(true);
  expect(sourceUsesCleanUa("vidsrc")).toBe(false);
  expect(sourceUsesCleanUa("vidlove")).toBe(false);
  expect(sourceUsesCleanUa("unknown")).toBe(false);
});

test("sourceProgressViaFrames: vidsrc/devideosrc/frembed/kinohub true", () => {
  for (const id of ["vidsrc", "devideosrc", "frembed", "kinohub"]) {
    expect(sourceProgressViaFrames(id)).toBe(true);
  }
  // vidnest carries explicit false; the rest omit the field (upstream ?? false)
  for (const id of ["vidnest", "vidfast", "vidlove", "aether", "vidrift", "hianime"]) {
    expect(sourceProgressViaFrames(id)).toBe(false);
  }
  expect(sourceProgressViaFrames("unknown")).toBe(false);
});

test("sourceSupportsProgress: true for every source, false for unknown", () => {
  for (const src of PLAYER_SOURCES) {
    expect(sourceSupportsProgress(src.id)).toBe(true);
  }
  expect(sourceSupportsProgress("unknown")).toBe(false);
});

test("sourceIsMovieOnly: kinohub only", () => {
  expect(sourceIsMovieOnly("kinohub")).toBe(true);
  expect(sourceIsMovieOnly("vidsrc")).toBe(false);
  expect(sourceIsMovieOnly("hianime")).toBe(false);
  expect(sourceIsMovieOnly("unknown")).toBe(false);
});

test("sourceSupportsAnime / sourceIsAnimeCapable", () => {
  expect(sourceSupportsAnime("vidnest")).toBe(true);
  expect(sourceSupportsAnime("hianime")).toBe(false);
  expect(sourceSupportsAnime("vidsrc")).toBe(false);
  expect(sourceIsAnimeCapable("vidnest")).toBe(true);
  expect(sourceIsAnimeCapable("hianime")).toBe(true);
  expect(sourceIsAnimeCapable("vidsrc")).toBe(false);
  expect(sourceIsAnimeCapable("unknown")).toBe(false);
});

test("sourceIdType / sourceNeedsImdb / sourceNeedsKinopoisk", () => {
  expect(sourceIdType("devideosrc")).toBe("imdb");
  expect(sourceNeedsImdb("devideosrc")).toBe(true);
  expect(sourceIdType("kinohub")).toBe("kinopoisk");
  expect(sourceNeedsKinopoisk("kinohub")).toBe(true);
  expect(sourceNeedsKinopoisk("devideosrc")).toBe(false);
  expect(sourceIdType("vidsrc")).toBe("tmdb");
  expect(sourceIdType("unknown")).toBe("tmdb");
  expect(sourceNeedsImdb("vidsrc")).toBe(false);
  expect(sourceNeedsKinopoisk("unknown")).toBe(false);
});

test("sourceSkipsResetGuard: devideosrc/frembed true", () => {
  expect(sourceSkipsResetGuard("devideosrc")).toBe(true);
  expect(sourceSkipsResetGuard("frembed")).toBe(true);
  expect(sourceSkipsResetGuard("kinohub")).toBe(false);
  expect(sourceSkipsResetGuard("vidsrc")).toBe(false);
  expect(sourceSkipsResetGuard("unknown")).toBe(false);
});

test("sourceIsAsync: hianime only", () => {
  expect(sourceIsAsync("hianime")).toBe(true);
  expect(sourceIsAsync("vidsrc")).toBe(false);
  expect(sourceIsAsync("unknown")).toBe(false);
});

test("getNextNonAsyncSource skips async sources and wraps around", () => {
  expect(getNextNonAsyncSource("vidsrc")).toBe("vidfast");
  expect(getNextNonAsyncSource("hianime")).toBe("vidsrc");
  expect(getNextNonAsyncSource("unknown")).toBe("vidsrc");
});

test("getNextNonAsyncSource wraps kinohub -> vidsrc and steps mid-list vidnest -> devideosrc", () => {
  expect(getNextNonAsyncSource("kinohub")).toBe("vidsrc");
  expect(getNextNonAsyncSource("vidnest")).toBe("devideosrc");
});

test("getAnimeSourceUrl: vidnest route, defaults, and null cases", () => {
  expect(getAnimeSourceUrl("vidnest", 21087, 3, "dub")).toBe(
    "https://vidnest.fun/anime/21087/3/dub",
  );
  expect(getAnimeSourceUrl("vidnest", 21087, 3)).toBe(
    "https://vidnest.fun/anime/21087/3/sub",
  );
  expect(getAnimeSourceUrl("vidsrc", 21087, 3)).toBeNull();
  expect(getAnimeSourceUrl("vidnest", null, 3)).toBeNull();
  expect(getAnimeSourceUrl("vidnest", 21087, 0)).toBeNull();
});

test("getAnimeSourceUrl: extraParams applied after src params (null skipped)", () => {
  expect(
    getAnimeSourceUrl("vidnest", 21087, 3, "sub", { lang: "en", override: "yes", skipped: null }),
  ).toBe("https://vidnest.fun/anime/21087/3/sub?lang=en&override=yes");
});

test("getAnimeSourceUrl: invalid dubMode falls back to sub", () => {
  expect(getAnimeSourceUrl("vidnest", 21087, 3, "bogus")).toBe(
    "https://vidnest.fun/anime/21087/3/sub",
  );
  expect(getAnimeSourceUrl("vidnest", 21087, 3, "DUB")).toBe(
    "https://vidnest.fun/anime/21087/3/sub",
  );
});

// ── cleanUserAgentFor ─────────────────────────────────────────────────────────

test("cleanUserAgentFor strips Electron and streambert tokens", () => {
  const input =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36 Electron/40.0.0 Streambert/2.7.0";
  expect(cleanUserAgentFor(input)).toBe(
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
  );
});

test("cleanUserAgentFor leaves a clean UA unchanged", () => {
  const clean =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";
  expect(cleanUserAgentFor(clean)).toBe(clean);
});

test("cleanUserAgentFor is case-insensitive and first-occurrence only (upstream regexes)", () => {
  expect(cleanUserAgentFor("UA electron/1.0 ELECTRON/2.0 streambert/3.0")).toBe(
    "UA ELECTRON/2.0",
  );
  expect(cleanUserAgentFor("")).toBe("");
});

test("CLEAN_USER_AGENT is a string in the test runtime", () => {
  expect(typeof CLEAN_USER_AGENT).toBe("string");
});

test("CLEAN_USER_AGENT equals cleanUserAgentFor(navigator.userAgent) when it is a string", () => {
  if (typeof navigator !== "undefined" && typeof navigator.userAgent === "string") {
    expect(CLEAN_USER_AGENT).toBe(cleanUserAgentFor(navigator.userAgent));
  } else {
    expect(CLEAN_USER_AGENT).toBe(cleanUserAgentFor(""));
  }
});

// ── fetchImdbId / fetchKinopoiskId (stubbed fetch, no network) ───────────────

type StubResponse = { ok: boolean; status: number; json: () => Promise<unknown> };
type FetchHandler = (url: string, init: unknown) => StubResponse;

const originalFetch = globalThis.fetch;
let handler: FetchHandler = () => {
  throw new Error("unexpected fetch (stub not installed)");
};
let calls: Array<{ url: string; init: unknown }> = [];

function jsonResponse(body: unknown, ok = true, status = 200): StubResponse {
  return { ok, status, json: async () => body };
}

function installFetch(h: FetchHandler): void {
  handler = h;
  calls = [];
  globalThis.fetch = (async (input: unknown, init?: unknown) => {
    const url = String(input);
    calls.push({ url, init });
    return handler(url, init);
  }) as unknown as typeof fetch;
}

beforeEach(() => {
  handler = () => {
    throw new Error("unexpected fetch (stub not installed)");
  };
  calls = [];
});

afterEach(() => {
  globalThis.fetch = originalFetch;
});

async function catchMessage(p: Promise<unknown>): Promise<string> {
  try {
    await p;
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
  throw new Error("expected promise to reject, but it resolved");
}

function wikidataBody(kp: string | null): unknown {
  return kp === null
    ? { results: { bindings: [] } }
    : { results: { bindings: [{ kp: { value: kp } }] } };
}

function wikidataQuery(url: string): string {
  const marker = "query=";
  const idx = url.indexOf(marker);
  return idx === -1 ? "" : decodeURIComponent(url.slice(idx + marker.length));
}

function tmdbAndWikidata(route: {
  imdb?: unknown;
  tmdbStatus?: number;
  kpByProp?: Record<string, string | null>;
  wikidataStatus?: number;
}): FetchHandler {
  return (url) => {
    if (url.includes("query.wikidata.org")) {
      if (route.wikidataStatus !== undefined && route.wikidataStatus !== 200) {
        return jsonResponse({}, false, route.wikidataStatus);
      }
      const q = wikidataQuery(url);
      for (const [prop, kp] of Object.entries(route.kpByProp ?? {})) {
        if (q.includes(`wdt:${prop}`)) return jsonResponse(wikidataBody(kp));
      }
      return jsonResponse(wikidataBody(null));
    }
    if (url.includes("api.themoviedb.org")) {
      const status = route.tmdbStatus ?? 200;
      return status === 200
        ? jsonResponse(route.imdb ?? {})
        : jsonResponse({}, false, status);
    }
    throw new Error(`unexpected url ${url}`);
  };
}

test("fetchImdbId(movie) resolves via external_ids with bearer auth, then caches", async () => {
  installFetch(tmdbAndWikidata({ imdb: { imdb_id: "tt0137523" } }));
  const id = await fetchImdbId("movie", 771001, "test-key");
  expect(id).toBe("tt0137523");
  expect(calls.length).toBe(1);
  expect(calls[0].url.startsWith("https://api.themoviedb.org/3/movie/771001/external_ids?")).toBe(true);
  expect(calls[0].url.includes("language=en-US")).toBe(true);
  const init = calls[0].init as { headers?: Record<string, string> } | undefined;
  expect(init?.headers?.Authorization).toBe("Bearer test-key");

  const again = await fetchImdbId("movie", 771001, "test-key");
  expect(again).toBe("tt0137523");
  expect(calls.length).toBe(1);
});

test("fetchImdbId(tv) uses the tv external_ids route", async () => {
  installFetch(tmdbAndWikidata({ imdb: { imdb_id: "tt0944947" } }));
  expect(await fetchImdbId("tv", 771002, "test-key")).toBe("tt0944947");
  expect(calls[0].url.includes("/tv/771002/external_ids")).toBe(true);
});

test("fetchImdbId dedupes concurrent in-flight requests", async () => {
  installFetch(tmdbAndWikidata({ imdb: { imdb_id: "tt0137523" } }));
  const a = fetchImdbId("movie", 771005, "test-key");
  const b = fetchImdbId("movie", 771005, "test-key");
  expect(await a).toBe("tt0137523");
  expect(await b).toBe("tt0137523");
  expect(calls.filter((c) => c.url.includes("themoviedb.org")).length).toBe(1);
});

test("fetchImdbId rejects when TMDB has no IMDb id", async () => {
  installFetch(tmdbAndWikidata({ imdb: {} }));
  expect(await catchMessage(fetchImdbId("movie", 771003, "test-key"))).toBe(
    "No IMDb ID found for TMDB movie 771003",
  );
});

test("fetchImdbId rejects a malformed IMDb id", async () => {
  installFetch(tmdbAndWikidata({ imdb: { imdb_id: "nm0001" } }));
  expect(await catchMessage(fetchImdbId("movie", 771004, "test-key"))).toBe(
    "No IMDb ID found for TMDB movie 771004",
  );
});

test("fetchImdbId propagates TMDB auth errors (upstream message)", async () => {
  installFetch(tmdbAndWikidata({ tmdbStatus: 401 }));
  expect(await catchMessage(fetchImdbId("movie", 771006, "test-key"))).toBe(
    "TMDB 401",
  );
});

test("fetchKinopoiskId resolves via Wikidata TMDB-movie property P4947", async () => {
  installFetch(
    tmdbAndWikidata({ kpByProp: { P4947: "5494049" }, imdb: { imdb_id: "tt0137523" } }),
  );
  expect(await fetchKinopoiskId("movie", 771011, "test-key")).toBe("5494049");
  expect(calls.length).toBe(1);
  expect(calls[0].url.includes("query.wikidata.org")).toBe(true);
  expect(calls[0].url.includes("format=json")).toBe(true);
  const q = wikidataQuery(calls[0].url);
  expect(q.includes("wdt:P4947")).toBe(true);
  expect(q.includes('"771011"')).toBe(true);
  expect(q.includes("wdt:P2603")).toBe(true);
});

test("fetchKinopoiskId(tv) uses the TMDB-tv property P4983", async () => {
  installFetch(tmdbAndWikidata({ kpByProp: { P4983: "2222222" } }));
  expect(await fetchKinopoiskId("tv", 771012, "test-key")).toBe("2222222");
  expect(wikidataQuery(calls[0].url).includes("wdt:P4983")).toBe(true);
});

test("fetchKinopoiskId falls back to the IMDb property P345", async () => {
  installFetch(
    tmdbAndWikidata({
      kpByProp: { P4947: null, P345: "7654321" },
      imdb: { imdb_id: "tt0137523" },
    }),
  );
  expect(await fetchKinopoiskId("movie", 771013, "test-key")).toBe("7654321");
  expect(calls.length).toBe(3);
  expect(wikidataQuery(calls[0].url).includes("wdt:P4947")).toBe(true);
  expect(calls[1].url.includes("/movie/771013/external_ids")).toBe(true);
  const fallbackQuery = wikidataQuery(calls[2].url);
  expect(fallbackQuery.includes("wdt:P345")).toBe(true);
  expect(fallbackQuery.includes('"tt0137523"')).toBe(true);
});

test("fetchKinopoiskId rejects an invalid TMDB id without fetching", async () => {
  installFetch(tmdbAndWikidata({ kpByProp: { P4947: "5494049" } }));
  expect(await catchMessage(fetchKinopoiskId("movie", "abc", "test-key"))).toBe(
    "Invalid TMDB id abc",
  );
  expect(calls.length).toBe(0);
});

test("fetchKinopoiskId propagates Wikidata HTTP errors (upstream message)", async () => {
  installFetch(tmdbAndWikidata({ wikidataStatus: 500 }));
  expect(await catchMessage(fetchKinopoiskId("movie", 771014, "test-key"))).toBe(
    "Wikidata 500",
  );
});

test("fetchKinopoiskId rejects when neither route yields a Kinopoisk id", async () => {
  installFetch(tmdbAndWikidata({ kpByProp: { P4947: null, P345: null }, imdb: {} }));
  expect(await catchMessage(fetchKinopoiskId("movie", 771015, "test-key"))).toBe(
    "No Kinopoisk ID found for TMDB movie 771015",
  );
});

test("fetchKinopoiskId caches: second sequential call does not refetch", async () => {
  installFetch(tmdbAndWikidata({ kpByProp: { P4947: "1111111" } }));
  expect(await fetchKinopoiskId("movie", 771021, "test-key")).toBe("1111111");
  expect(calls.length).toBe(1);
  expect(await fetchKinopoiskId("movie", 771021, "test-key")).toBe("1111111");
  expect(calls.length).toBe(1);
});

test("fetchKinopoiskId dedupes concurrent in-flight requests (one fetch)", async () => {
  installFetch(tmdbAndWikidata({ kpByProp: { P4947: "2222222" } }));
  const a = fetchKinopoiskId("movie", 771022, "test-key");
  const b = fetchKinopoiskId("movie", 771022, "test-key");
  expect(await a).toBe("2222222");
  expect(await b).toBe("2222222");
  expect(calls.filter((c) => c.url.includes("query.wikidata.org")).length).toBe(1);
});

test("fetchKinopoiskId reject-then-retry: pending cleared after throw, second call succeeds", async () => {
  const ok = tmdbAndWikidata({ kpByProp: { P4947: "3333333" } });
  let attempts = 0;
  installFetch((url, init) => {
    attempts++;
    if (attempts === 1) throw new Error("network boom");
    return ok(url, init);
  });
  expect(await catchMessage(fetchKinopoiskId("movie", 771023, "test-key"))).toBe("network boom");
  expect(await fetchKinopoiskId("movie", 771023, "test-key")).toBe("3333333");
  expect(calls.length).toBe(2);
});

test("fetchKinopoiskId propagates a network throw from fetch", async () => {
  installFetch(() => {
    throw new Error("network boom");
  });
  expect(await catchMessage(fetchKinopoiskId("movie", 771024, "test-key"))).toBe("network boom");
});

test("fetchImdbId reject-then-retry: pending cleared after failure, second call succeeds", async () => {
  const ok = tmdbAndWikidata({ imdb: { imdb_id: "tt9999999" } });
  let attempts = 0;
  installFetch((url, init) => {
    attempts++;
    if (attempts === 1) throw new Error("network boom");
    return ok(url, init);
  });
  // tmdbFetch (./tmdb) converts a fetch throw into TmdbError "TMDB unreachable"
  expect(await catchMessage(fetchImdbId("movie", 771025, "test-key"))).toBe("TMDB unreachable");
  expect(await fetchImdbId("movie", 771025, "test-key")).toBe("tt9999999");
  expect(calls.filter((c) => c.url.includes("themoviedb.org")).length).toBe(2);
});

test('fetchKinopoiskId treats non-digit kp "abc" as missing and falls back via P345', async () => {
  installFetch(
    tmdbAndWikidata({
      kpByProp: { P4947: "abc", P345: "8765432" },
      imdb: { imdb_id: "tt0137523" },
    }),
  );
  const result = await fetchKinopoiskId("movie", 771026, "test-key");
  expect(result).toBe("8765432");
  expect(typeof result).toBe("string");
  expect(result).not.toBe("abc");
  expect(calls.length).toBe(3);
});

test('fetchKinopoiskId with kp "abc" and no fallback rejects (no non-string returns)', async () => {
  installFetch(
    tmdbAndWikidata({ kpByProp: { P4947: "abc", P345: null }, imdb: {} }),
  );
  expect(await catchMessage(fetchKinopoiskId("movie", 771027, "test-key"))).toBe(
    "No Kinopoisk ID found for TMDB movie 771027",
  );
});
