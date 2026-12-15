// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  certToMinAge,
  fetchRatedItems,
  getAgeLimitSetting,
  getRatingCountry,
  isRestricted,
  itemRestrictedFor,
  normalizeHomeRowOrder,
  resolveHomeVisibility,
  selectMovieCert,
  selectTvCert,
} from "./ratings";

test("certToMinAge: upstream country maps + whitespace-stripped fallback", () => {
  expect(certToMinAge("PG-13", "US")).toBe(13);
  expect(certToMinAge("TV-MA", "US")).toBe(18);
  expect(certToMinAge("FSK 12", "DE")).toBe(12);
  expect(certToMinAge("12", "DE")).toBe(12);
  expect(certToMinAge("MA 15+", "AU")).toBe(15);
  expect(certToMinAge("MA15+", "AU")).toBe(15);
  expect(certToMinAge("PG-12", "JP")).toBe(12);
  expect(certToMinAge("", "US")).toBeNull();
  expect(certToMinAge(null, "US")).toBeNull();
  expect(certToMinAge("bogus-cert", "US")).toBeNull();
  // Unknown country falls back to US map (upstream CERT_TO_AGE["US"]).
  expect(certToMinAge("R", "XX")).toBe(17);
});

test("isRestricted: null limit or unknown age never restricts; strictly greater", () => {
  expect(isRestricted(18, null)).toBe(false);
  expect(isRestricted(null, 12)).toBe(false);
  expect(isRestricted(18, 12)).toBe(true);
  expect(isRestricted(12, 12)).toBe(false);
  expect(isRestricted(7, 12)).toBe(false);
});

test("getAgeLimitSetting/getRatingCountry: upstream storage semantics", () => {
  expect(getAgeLimitSetting(null)).toBeNull();
  expect(getAgeLimitSetting("")).toBeNull();
  expect(getAgeLimitSetting(13)).toBe(13);
  expect(getAgeLimitSetting("true")).toBeNull();
  expect(getRatingCountry(null)).toBe("US");
  expect(getRatingCountry("DE")).toBe("DE");
});

test("selectMovieCert: type-3 preference + country then US fallback", () => {
  const results = [
    { iso_3166_1: "DE", release_dates: [{ certification: "FSK 0", type: 3 }, { certification: "FSK 12", type: 4 }] },
    { iso_3166_1: "US", release_dates: [{ certification: "PG", type: 3 }] },
  ];
  expect(selectMovieCert(results, "DE")).toEqual({ cert: "FSK 0", minAge: 0 });
  expect(selectMovieCert(results, "FR")).toEqual({ cert: "PG", minAge: 7 });
  expect(selectMovieCert([], "US")).toEqual({ cert: null, minAge: null });
  // Type 3 wins over earlier non-type-3 entries (upstream sort).
  const unordered = [
    { iso_3166_1: "US", release_dates: [{ certification: "R", type: 4 }, { certification: "PG-13", type: 3 }] },
  ];
  expect(selectMovieCert(unordered, "US").cert).toBe("PG-13");
});

test("selectTvCert: country then US fallback, blank ratings skipped", () => {
  const results = [
    { iso_3166_1: "DE", rating: "FSK 16" },
    { iso_3166_1: "US", rating: "TV-PG" },
  ];
  expect(selectTvCert(results, "DE")).toEqual({ cert: "FSK 16", minAge: 16 });
  expect(selectTvCert(results, "GB")).toEqual({ cert: "TV-PG", minAge: 7 });
  expect(selectTvCert([{ iso_3166_1: "US", rating: "  " }], "US")).toEqual({ cert: null, minAge: null });
});

test("itemRestrictedFor: ageLimit null never restricts, unknown cert unrestricted", () => {
  const map = { movie_1: { cert: "R", minAge: 17 } };
  expect(itemRestrictedFor(map, "movie", 1, 12)).toBe(true);
  expect(itemRestrictedFor(map, "movie", 1, null)).toBe(false);
  expect(itemRestrictedFor(map, "movie", 1, 17)).toBe(false);
  expect(itemRestrictedFor({}, "movie", 1, 0)).toBe(false);
});

test("fetchRatedItems: cache hit skips fetch, miss fetches and writes cache", async () => {
  const store = new Map<string, string>([
    ["streambert_ratingsCache", JSON.stringify({ "movie_1_US": { cert: "PG", minAge: 7, ts: 1000 } })],
  ]);
  const storage = {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => { store.set(k, v); },
  };
  let fetches = 0;
  const result = await fetchRatedItems(
    [
      { mediaType: "movie", id: 1 },
      { mediaType: "tv", id: 9 },
    ],
    "token",
    "US",
    {
      storage,
      nowMs: 2000,
      fetchMovie: async () => { fetches++; return { cert: "R", minAge: 17 }; },
      fetchTv: async () => { fetches++; return { cert: "TV-MA", minAge: 18 }; },
    },
  );
  expect(result.movie_1).toEqual({ cert: "PG", minAge: 7 });
  expect(result.tv_9).toEqual({ cert: "TV-MA", minAge: 18 });
  expect(fetches).toBe(1);
  const written: unknown = JSON.parse(store.get("streambert_ratingsCache") ?? "{}");
  expect(written).toMatchObject({ "tv_9_US": { cert: "TV-MA", minAge: 18, ts: 2000 } });
});

test("normalizeHomeRowOrder: saved order wins, unknown dropped, missing appended in default position", () => {
  const known = ["continue", "recommended", "trendingMovies", "trendingTV", "topRated"];
  expect(normalizeHomeRowOrder(null, known, known)).toEqual(known);
  expect(normalizeHomeRowOrder(["topRated", "bogus", "continue"], known, known)).toEqual([
    "topRated", "continue", "recommended", "trendingMovies", "trendingTV",
  ]);
  expect(normalizeHomeRowOrder("junk", known, known)).toEqual(known);
});

test("resolveHomeVisibility: missing keys default visible, stored false respected", () => {
  const known = ["continue", "trendingMovies"];
  expect(resolveHomeVisibility(null, known)).toEqual({ continue: true, trendingMovies: true });
  expect(resolveHomeVisibility({ trendingMovies: false, bogus: false }, known)).toEqual({
    continue: true, trendingMovies: false,
  });
});
