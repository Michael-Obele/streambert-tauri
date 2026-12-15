// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  getContinueWatching,
  getHistory,
  getLibrarySort,
  getSaved,
  getSavedMap,
  getSavedOrder,
  isSaved,
  recordHistory,
  removeHistory,
  toggleSaved,
  type StorageLike,
} from "./library";

function fakeStorage(initial: Record<string, string> = {}): StorageLike & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem(key: string) { return data.get(key) ?? null; },
    setItem(key: string, value: string) { data.set(key, value); },
    removeItem(key: string) { data.delete(key); },
  };
}

// Fixtures shaped from upstream formats: App.jsx toggleSave entry
// {id,title,poster_path,media_type,vote_average,year} keyed "{mt}_{id}";
// addHistory {id,title,poster_path,media_type,watchedAt,season,episode,episodeName}.

test("toggleSaved: save appends entry + order key, unsave removes both", () => {
  const s = fakeStorage();
  const added = toggleSaved(s, "movie", 42, { title: "Answer", posterPath: "/p.jpg", voteAverage: 8.4, year: "2005" });
  expect(added.saved).toBe(true);
  expect(isSaved(s, "movie", 42)).toBe(true);
  expect(getSavedMap(s)["movie_42"]).toEqual({
    id: 42, title: "Answer", poster_path: "/p.jpg", media_type: "movie", vote_average: 8.4, year: "2005",
  });
  expect(getSavedOrder(s)).toEqual(["movie_42"]);
  toggleSaved(s, "tv", 7, { title: "Show", posterPath: null, voteAverage: null, year: "2020" });
  expect(getSavedOrder(s)).toEqual(["movie_42", "tv_7"]);
  const removed = toggleSaved(s, "movie", 42);
  expect(removed.saved).toBe(false);
  expect(isSaved(s, "movie", 42)).toBe(false);
  expect(getSavedOrder(s)).toEqual(["tv_7"]);
  expect(getSaved(s).map((e) => e.title)).toEqual(["Show"]);
});

test("toggleSaved: order preservation across remove-then-add cycles", () => {
  const s = fakeStorage();
  toggleSaved(s, "movie", 1, { title: "One" });
  toggleSaved(s, "movie", 2, { title: "Two" });
  toggleSaved(s, "movie", 3, { title: "Three" });
  toggleSaved(s, "movie", 2);
  toggleSaved(s, "movie", 2, { title: "Two" });
  expect(getSavedOrder(s)).toEqual(["movie_1", "movie_3", "movie_2"]);
  expect(getSaved(s).map((e) => e.id)).toEqual([1, 3, 2]);
});

test("recordHistory: prepends, dedupes per episode/movie, caps at 100", () => {
  const s = fakeStorage();
  const e1 = recordHistory(s, { id: 7, title: "Show", media_type: "tv", season: 1, episode: 2, episodeName: "Ep" }, 1000);
  expect(e1).toEqual({
    id: 7, title: "Show", poster_path: null, media_type: "tv", watchedAt: 1000, season: 1, episode: 2, episodeName: "Ep",
  });
  recordHistory(s, { id: 7, title: "Show", media_type: "tv", season: 1, episode: 3 }, 2000);
  recordHistory(s, { id: 7, title: "Show", media_type: "tv", season: 1, episode: 2 }, 3000);
  expect(getHistory(s).map((h) => h.episode)).toEqual([2, 3]);
  expect(getHistory(s)[0].watchedAt).toBe(3000);
  recordHistory(s, { id: 42, title: "Film", media_type: "movie" }, 4000);
  recordHistory(s, { id: 42, title: "Film", media_type: "movie" }, 5000);
  expect(getHistory(s).filter((h) => h.media_type === "movie")).toHaveLength(1);
  const big = fakeStorage();
  for (let i = 0; i < 105; i++) {
    recordHistory(big, { id: i, title: "M" + i, media_type: "movie" }, i);
  }
  expect(getHistory(big)).toHaveLength(100);
  expect(getHistory(big)[0].id).toBe(104);
});

test("recordHistory: historyEnabled 0/false blocks writes (upstream gate)", () => {
  const off0 = fakeStorage({ streambert_historyEnabled: "0" });
  expect(recordHistory(off0, { id: 1, title: "X", media_type: "movie" }, 1)).toBeNull();
  expect(getHistory(off0)).toEqual([]);
  const offFalse = fakeStorage({ streambert_historyEnabled: "false" });
    expect(recordHistory(offFalse, { id: 1, title: "X", media_type: "movie" }, 1)).toBeNull();
  const on = fakeStorage({ streambert_historyEnabled: "1" });
  expect(recordHistory(on, { id: 1, title: "X", media_type: "movie" }, 1)?.id).toBe(1);
});

test("removeHistory: drops matching tv episode / movie entry only", () => {
  const s = fakeStorage({
    streambert_history: JSON.stringify([
      { id: 7, title: "S", poster_path: null, media_type: "tv", watchedAt: 3, season: 1, episode: 2, episodeName: null },
      { id: 7, title: "S", poster_path: null, media_type: "tv", watchedAt: 2, season: 1, episode: 3, episodeName: null },
      { id: 42, title: "F", poster_path: null, media_type: "movie", watchedAt: 1, season: null, episode: null, episodeName: null },
    ]),
  });
  const next = removeHistory(s, { id: 7, media_type: "tv", season: 1, episode: 2 });
  expect(next.map((h) => h.episode ?? h.id)).toEqual([3, 42]);
  expect(getHistory(s)).toHaveLength(2);
});

test("getContinueWatching: pct window (2,98), watched exclusion, history order, seconds join", () => {
  const s = fakeStorage({
    streambert_history: JSON.stringify([
      { id: 7, title: "Show", poster_path: "/s.jpg", media_type: "tv", watchedAt: 900, season: 2, episode: 5, episodeName: "Five" },
      { id: 42, title: "Film", poster_path: "/f.jpg", media_type: "movie", watchedAt: 500, season: null, episode: null, episodeName: null },
      { id: 8, title: "Edge2", poster_path: null, media_type: "movie", watchedAt: 300, season: null, episode: null, episodeName: null },
      { id: 9, title: "Edge98", poster_path: null, media_type: "movie", watchedAt: 200, season: null, episode: null, episodeName: null },
      { id: 10, title: "Done", poster_path: null, media_type: "movie", watchedAt: 100, season: null, episode: null, episodeName: null },
    ]),
    streambert_progress: JSON.stringify({ movie_42: 45, tv_7_s2e5: 80, movie_8: 2, movie_9: 98, movie_10: 50 }),
    streambert_dlTime_movie_42: "2700",
    streambert_dlTime_tv_7_s2e5: "1200",
    streambert_watched: JSON.stringify({ movie_10: true }),
  });
  const items = getContinueWatching(s);
  // History array order above is [tv(900), movie(500)] after reversal vs
  // seeded [movie, tv]; continue order must follow watchedAt desc (900 first).
  expect(items.map((i) => i.id)).toEqual([7, 42]);
  expect(items[1]).toMatchObject({ mediaType: "movie", pct: 45, seconds: 2700, posterPath: "/f.jpg" });
  expect(items[0]).toMatchObject({ mediaType: "tv", season: 2, episode: 5, pct: 80, seconds: 1200 });
});

test("getContinueWatching: tv entries without season/episode are skipped", () => {
  const s = fakeStorage({
    streambert_history: JSON.stringify([
      { id: 7, title: "S", poster_path: null, media_type: "tv", watchedAt: 1, season: null, episode: null, episodeName: null },
    ]),
    streambert_progress: JSON.stringify({ tv_7: 50, "tv_7_snullenull": 50 }),
  });
  expect(getContinueWatching(s)).toEqual([]);
});

test("getLibrarySort + getSaved sort modes: manual/title/rating/year, garbage -> manual", () => {
  const s = fakeStorage({
    streambert_saved: JSON.stringify({
      movie_1: { id: 1, title: "Beta", poster_path: null, media_type: "movie", vote_average: 5, year: "2001" },
      movie_2: { id: 2, title: "Alpha", poster_path: null, media_type: "movie", vote_average: 9, year: "2020" },
      movie_3: { id: 3, title: "Gamma", poster_path: null, media_type: "movie", vote_average: 7, year: "2010" },
    }),
    streambert_savedOrder: JSON.stringify(["movie_3", "movie_1", "movie_2"]),
  });
  expect(getLibrarySort(s)).toBe("manual");
  expect(getSaved(s).map((e) => e.id)).toEqual([3, 1, 2]);
  expect(getSaved(s, "title").map((e) => e.id)).toEqual([2, 1, 3]);
  expect(getSaved(s, "rating").map((e) => e.id)).toEqual([2, 3, 1]);
  expect(getSaved(s, "year").map((e) => e.id)).toEqual([2, 3, 1]);
  const garbage = fakeStorage({ streambert_librarySort: JSON.stringify("bogus") });
  expect(getLibrarySort(garbage)).toBe("manual");
  const titled = fakeStorage({ streambert_librarySort: JSON.stringify("title") });
  expect(getLibrarySort(titled)).toBe("title");
});

test("getContinueWatching: watchedAt desc wins over shuffled history array order", () => {
  const s = fakeStorage({
    streambert_history: JSON.stringify([
      { id: 42, title: "Film", poster_path: null, media_type: "movie", watchedAt: 500, season: null, episode: null, episodeName: null },
      { id: 7, title: "Show", poster_path: null, media_type: "tv", watchedAt: 900, season: 2, episode: 5, episodeName: null },
      { id: 8, title: "Mid", poster_path: null, media_type: "movie", watchedAt: 700, season: null, episode: null, episodeName: null },
    ]),
    streambert_progress: JSON.stringify({ movie_42: 45, tv_7_s2e5: 80, movie_8: 30 }),
  });
  expect(getContinueWatching(s).map((i) => i.id)).toEqual([7, 8, 42]);
});

test("corrupt saved entry fields normalize instead of crashing consumers", () => {
  const s = fakeStorage({
    streambert_saved: JSON.stringify({
      movie_5: { id: 5, title: 123, poster_path: 42, media_type: "movie", vote_average: "high", year: 2020 },
      movie_6: { id: 6, media_type: "movie" },
    }),
  });
  const entries = getSaved(s);
  expect(entries).toHaveLength(2);
  expect(entries[0]).toMatchObject({ id: 5, title: "", poster_path: null, vote_average: 0, year: "" });
  expect(entries[1]).toMatchObject({ id: 6, title: "", vote_average: 0, year: "" });
  // Rendering-side operations that used to crash on corrupt types now work.
  expect(entries.map((e) => (e.vote_average || 0).toFixed(1))).toEqual(["0.0", "0.0"]);
  expect([...entries].sort((a, b) => (a.title || "").localeCompare(b.title || ""))).toHaveLength(2);
});

test("toggleSaved: stale duplicate savedOrder keys dedupe on append", () => {
  const s = fakeStorage({
    streambert_saved: JSON.stringify({}),
    streambert_savedOrder: JSON.stringify(["movie_1", "movie_1", "tv_2"]),
  });
  toggleSaved(s, "movie", 1, { title: "One" });
  expect(getSavedOrder(s)).toEqual(["tv_2", "movie_1"]);
});

test("corrupt/missing storage is tolerated everywhere", () => {
  const s = fakeStorage({
    streambert_saved: "{broken",
    streambert_savedOrder: "nope",
    streambert_history: "[1,2",
    streambert_librarySort: "{",
  });
  expect(getSavedMap(s)).toEqual({});
  expect(getSavedOrder(s)).toBeNull();
  expect(getSaved(s)).toEqual([]);
  expect(getHistory(s)).toEqual([]);
  expect(getContinueWatching(s)).toEqual([]);
  expect(getLibrarySort(s)).toBe("manual");
  const empty = fakeStorage();
  expect(getSaved(empty)).toEqual([]);
  expect(getHistory(empty)).toEqual([]);
});
