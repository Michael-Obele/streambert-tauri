// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  clearProgress,
  getProgress,
  getProgressMap,
  getProgressPct,
  getProgressSeconds,
  getWatchedMap,
  getWatchedThreshold,
  isWatched,
  markWatched,
  markUnwatched,
  pctOf,
  progressKeyFor,
  setProgress,
  shouldMarkWatched,
  type StorageLike,
} from "./progress";

function fakeStorage(initial: Record<string, string> = {}): StorageLike & {
  data: Map<string, string>;
  setCalls: string[];
} {
  const data = new Map(Object.entries(initial));
  const setCalls: string[] = [];
  return {
    data,
    setCalls,
    getItem(key: string) {
      return data.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      setCalls.push(key);
      data.set(key, value);
    },
    removeItem(key: string) {
      data.delete(key);
    },
  };
}

// ── Key formats (upstream MoviePage.jsx:218, TVPage.jsx:1225-1227/804) ─────

test("progressKeyFor: movie and tv formats match upstream", () => {
  expect(progressKeyFor("movie", 42)).toBe("movie_42");
  expect(progressKeyFor("movie", "42")).toBe("movie_42");
  expect(progressKeyFor("tv", 7, 2, 5)).toBe("tv_7_s2e5");
  expect(progressKeyFor("tv", 7, 0, 1)).toBe("tv_7_s0e1");
});

test("progressKeyFor: tv without season/episode throws", () => {
  expect(() => progressKeyFor("tv", 7)).toThrow(TypeError);
  expect(() => progressKeyFor("tv", 7, 2)).toThrow(TypeError);
  // @ts-expect-error runtime guard for unknown media types
  expect(() => progressKeyFor("book", 1)).toThrow(TypeError);
});

// ── pctOf (upstream Math.min(Math.floor(ct/duration*100), 100)) ────────────

test("pctOf: floor percent, capped at 100", () => {
  expect(pctOf({ currentTime: 0, duration: 100 })).toBe(0);
  expect(pctOf({ currentTime: 50, duration: 100 })).toBe(50);
  expect(pctOf({ currentTime: 59.9, duration: 100 })).toBe(59);
  expect(pctOf({ currentTime: 100, duration: 100 })).toBe(100);
  expect(pctOf({ currentTime: 150, duration: 100 })).toBe(100);
  expect(pctOf({ currentTime: 1, duration: 3 })).toBe(33);
});

test("pctOf: missing/zero/invalid duration -> 0", () => {
  expect(pctOf({ currentTime: 10, duration: 0 })).toBe(0);
  expect(pctOf({ currentTime: 10, duration: -5 })).toBe(0);
  expect(pctOf({ currentTime: 10, duration: Infinity })).toBe(0);
  expect(pctOf({ currentTime: 10, duration: NaN })).toBe(0);
  expect(pctOf({ currentTime: NaN, duration: 100 })).toBe(0);
  // @ts-expect-error runtime guard for missing fields
  expect(pctOf({ currentTime: 10 })).toBe(0);
  // @ts-expect-error runtime guard for null progress
  expect(pctOf(null)).toBe(0);
});

// ── Round-trip vs upstream-shaped fixtures ──────────────────────────────────
// Upstream storage.set(key, value) writes JSON.stringify(value) under
// "streambert_" + key (storage.js:22). So a fixture written by upstream
// App.saveProgress + MoviePage dlTime looks exactly like this:

test("setProgress writes upstream shapes: progress map pct + dlTime seconds", () => {
  const s = fakeStorage();
  const stored = setProgress("movie_42", { currentTime: 3723.9, duration: 7200 }, s);
  expect(stored).toEqual({ pct: 51, currentTime: 3723 });
  expect(s.data.get("streambert_progress")).toBe(JSON.stringify({ movie_42: 51 }));
  expect(s.data.get("streambert_dlTime_movie_42")).toBe("3723");
  expect(getProgress("movie_42", s)).toEqual({ pct: 51, currentTime: 3723 });
  expect(getProgressPct("movie_42", s)).toBe(51);
  expect(getProgressSeconds("movie_42", s)).toBe(3723);
});

test("reads upstream-written fixtures verbatim", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ "movie_42": 51, "tv_7_s2e5": 99 }),
    streambert_dlTime_movie_42: "3723",
    streambert_dlTime_tv_7_s2e5: "null",
    streambert_watched: JSON.stringify({ "movie_42": true }),
  });
  expect(getProgressMap(s)).toEqual({ movie_42: 51, "tv_7_s2e5": 99 });
  expect(getProgress("tv_7_s2e5", s)).toEqual({ pct: 99, currentTime: 0 });
  expect(isWatched("movie_42", getWatchedMap(s))).toBe(true);
  expect(isWatched("tv_7_s2e5", getWatchedMap(s))).toBe(false);
});

test("setProgress preserves other keys in the progress map (fresh read)", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ "movie_1": 10 }),
  });
  setProgress("tv_7_s2e5", { currentTime: 50, duration: 100 }, s);
  expect(getProgressMap(s)).toEqual({ movie_1: 10, "tv_7_s2e5": 50 });
});

test("setProgress skips progress-map rewrite when pct unchanged, still writes dlTime (App.jsx:893)", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ movie_42: 50 }),
    streambert_dlTime_movie_42: "50",
  });
  const before = s.setCalls.length;
  setProgress("movie_42", { currentTime: 50.9, duration: 100 }, s);
  const written = s.setCalls.slice(before);
  expect(written).toEqual(["streambert_dlTime_movie_42"]);
  expect(getProgress("movie_42", s)).toEqual({ pct: 50, currentTime: 50 });
});

test("setProgress with duration 0 / invalid writes nothing and returns null", () => {
  const s = fakeStorage();
  expect(setProgress("movie_42", { currentTime: 10, duration: 0 }, s)).toBeNull();
  expect(setProgress("movie_42", { currentTime: 10, duration: -1 }, s)).toBeNull();
  expect(setProgress("movie_42", { currentTime: NaN, duration: 100 }, s)).toBeNull();
  expect(setProgress("movie_42", { currentTime: 10, duration: Infinity }, s)).toBeNull();
  expect(s.data.size).toBe(0);
});

test("setProgress ignores paused (never persisted)", () => {
  const s = fakeStorage();
  setProgress("movie_42", { currentTime: 10, duration: 100, paused: true }, s);
  expect(s.data.get("streambert_progress")).toBe(JSON.stringify({ movie_42: 10 }));
  expect(s.data.get("streambert_dlTime_movie_42")).toBe("10");
});

test("getProgress defaults to zeros for absent keys (upstream || 0 reads)", () => {
  const s = fakeStorage();
  expect(getProgress("movie_999", s)).toEqual({ pct: 0, currentTime: 0 });
  expect(getProgressPct("movie_999", s)).toBe(0);
  expect(getProgressSeconds("movie_999", s)).toBe(0);
});

// ── clearProgress: upstream not-started semantics ───────────────────────────

test("clearProgress sets pct 0 and dlTime null, keeps other keys, leaves watched alone", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ movie_42: 51, movie_1: 10 }),
    streambert_dlTime_movie_42: "3723",
    streambert_watched: JSON.stringify({ movie_42: true }),
  });
  expect(clearProgress("movie_42", s)).toEqual({ pct: 0, currentTime: 0 });
  expect(s.data.get("streambert_progress")).toBe(JSON.stringify({ movie_42: 0, movie_1: 10 }));
  // Upstream writes JSON null via storage.set(..., null); it does not removeItem.
  expect(s.data.get("streambert_dlTime_movie_42")).toBe("null");
  expect(getProgress("movie_42", s)).toEqual({ pct: 0, currentTime: 0 });
  expect(getWatchedMap(s)).toEqual({ movie_42: true });
});

// ── Watched: markWatched keeps progress (upstream App.jsx:900-906) ──────────

test("markWatched sets true in watched map and does NOT delete progress/dlTime", () => {
  const s = fakeStorage();
  setProgress("movie_42", { currentTime: 7199, duration: 7200 }, s);
  const watched = markWatched("movie_42", s);
  expect(watched).toEqual({ movie_42: true });
  expect(s.data.get("streambert_watched")).toBe(JSON.stringify({ movie_42: true }));
  expect(isWatched("movie_42", watched)).toBe(true);
  // Suppression is display-side upstream; storage keeps the progress entry.
  expect(getProgress("movie_42", s)).toEqual({ pct: 99, currentTime: 7199 });
  expect(s.data.get("streambert_progress")).toBe(JSON.stringify({ movie_42: 99 }));
});

test("markWatched preserves existing watched entries and is idempotent", () => {
  const s = fakeStorage({
    streambert_watched: JSON.stringify({ movie_1: true }),
  });
  markWatched("movie_42", s);
  markWatched("movie_42", s);
  expect(getWatchedMap(s)).toEqual({ movie_1: true, movie_42: true });
});

test("isWatched mirrors !!watched?.[key]", () => {
  expect(isWatched("movie_42", { movie_42: true })).toBe(true);
  expect(isWatched("movie_42", { movie_42: 1 })).toBe(true);
  expect(isWatched("movie_42", { movie_42: false })).toBe(false);
  expect(isWatched("movie_42", {})).toBe(false);
  expect(isWatched("movie_42", null)).toBe(false);
  expect(isWatched("movie_42", undefined)).toBe(false);
});

// ── shouldMarkWatched: remaining <= threshold (upstream MoviePage:701-710) ──

test("shouldMarkWatched: below/at threshold true, above false", () => {
  // duration 100, threshold 20 -> watched from currentTime 80 onward
  expect(shouldMarkWatched({ currentTime: 81, duration: 100 }, 20)).toBe(true);
  expect(shouldMarkWatched({ currentTime: 80, duration: 100 }, 20)).toBe(true);
  expect(shouldMarkWatched({ currentTime: 79, duration: 100 }, 20)).toBe(false);
  expect(shouldMarkWatched({ currentTime: 100, duration: 100 }, 20)).toBe(true);
  expect(shouldMarkWatched({ currentTime: 0, duration: 100 }, 20)).toBe(false);
});

test("shouldMarkWatched: custom threshold and default 20", () => {
  expect(shouldMarkWatched({ currentTime: 95, duration: 100 }, 5)).toBe(true);
  expect(shouldMarkWatched({ currentTime: 94, duration: 100 }, 5)).toBe(false);
  expect(shouldMarkWatched({ currentTime: 79, duration: 100 })).toBe(false);
  expect(shouldMarkWatched({ currentTime: 80, duration: 100 })).toBe(true);
});

test("shouldMarkWatched: missing/zero duration and overrun are false", () => {
  expect(shouldMarkWatched({ currentTime: 10, duration: 0 }, 20)).toBe(false);
  expect(shouldMarkWatched({ currentTime: 0, duration: 0 }, 20)).toBe(false);
  expect(shouldMarkWatched({ currentTime: 10, duration: -100 }, 20)).toBe(false);
  expect(shouldMarkWatched({ currentTime: 10, duration: Infinity }, 20)).toBe(false);
  expect(shouldMarkWatched({ currentTime: NaN, duration: 100 }, 20)).toBe(false);
  // remaining < 0 guarded upstream (remaining >= 0)
  expect(shouldMarkWatched({ currentTime: 101, duration: 100 }, 20)).toBe(false);
  // @ts-expect-error runtime guard for null progress
  expect(shouldMarkWatched(null, 20)).toBe(false);
});

// ── Watched threshold read (upstream ?? 20; Settings clamps only on save) ───

test("getWatchedThreshold: unset/null -> 20 upstream default", () => {
  expect(getWatchedThreshold(fakeStorage())).toBe(20);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: "null" }))).toBe(20);
});

test("getWatchedThreshold: stored finite number passes through unclamped", () => {
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: "45" }))).toBe(45);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: "1" }))).toBe(1);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: "300" }))).toBe(300);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: "999" }))).toBe(999);
});

test("getWatchedThreshold: numeric string coerced, invalid -> 20", () => {
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: JSON.stringify("30") }))).toBe(30);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: JSON.stringify("abc") }))).toBe(20);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: JSON.stringify(true) }))).toBe(20);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: JSON.stringify({}) }))).toBe(20);
  expect(getWatchedThreshold(fakeStorage({ streambert_watchedThreshold: JSON.stringify([30]) }))).toBe(20);
});

// ── Corrupted storage tolerance (upstream storage.get catch -> null -> {}) ──

test("corrupted JSON in progress/watched/dlTime/threshold treated as empty/default", () => {
  const s = fakeStorage({
    streambert_progress: "{not json",
    streambert_watched: "[1,2",
    streambert_dlTime_movie_42: "nope{",
    streambert_watchedThreshold: "}{",
  });
  expect(getProgressMap(s)).toEqual({});
  expect(getWatchedMap(s)).toEqual({});
  expect(getProgress("movie_42", s)).toEqual({ pct: 0, currentTime: 0 });
  expect(getWatchedThreshold(s)).toBe(20);
});

test("non-object JSON shapes treated as empty maps", () => {
  const s = fakeStorage({
    streambert_progress: "42",
    streambert_watched: JSON.stringify("yes"),
  });
  expect(getProgressMap(s)).toEqual({});
  expect(getWatchedMap(s)).toEqual({});
  const s2 = fakeStorage({
    streambert_progress: JSON.stringify([1, 2]),
    streambert_watched: "null",
  });
  expect(getProgressMap(s2)).toEqual({});
  expect(getWatchedMap(s2)).toEqual({});
});

test("non-number progress entries dropped (upstream pages typeof-check numbers)", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ movie_42: "51", movie_1: 10, movie_2: null }),
  });
  expect(getProgressMap(s)).toEqual({ movie_1: 10 });
});

test("throwing storage reads as empty and writes are swallowed (upstream tolerance)", () => {
  const throwing: StorageLike = {
    getItem() {
      throw new Error("denied");
    },
    setItem() {
      throw new Error("denied");
    },
    removeItem() {
      throw new Error("denied");
    },
  };
  expect(getProgressMap(throwing)).toEqual({});
  expect(getWatchedThreshold(throwing)).toBe(20);
  // setProgress still returns the would-be stored shape; writes swallowed.
  expect(setProgress("movie_42", { currentTime: 50, duration: 100 }, throwing)).toEqual({
    pct: 50,
    currentTime: 50,
  });
  expect(markWatched("movie_42", throwing)).toEqual({ movie_42: true });
});

// ── Reviewer fix round: negative clamp + verbatim rewrite preservation ─────

test("negative currentTime clamps to 0 for pct and dlTime (deliberate upstream divergence)", () => {
  expect(pctOf({ currentTime: -30.7, duration: 100 })).toBe(0);
  const s = fakeStorage();
  expect(setProgress("movie_negative", { currentTime: -30.7, duration: 100 }, s)).toEqual({
    pct: 0,
    currentTime: 0,
  });
  expect(getProgressSeconds("movie_negative", s)).toBe(0);
  expect(s.data.get("streambert_dlTime_movie_negative")).toBe("0");
});

test("clearProgress on already-0 entry stays 0 and writes dlTime null", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ movie_9: 0 }),
    streambert_dlTime_movie_9: "12",
  });
  expect(clearProgress("movie_9", s)).toEqual({ pct: 0, currentTime: 0 });
  expect(getProgressMap(s)).toEqual({ movie_9: 0 });
  expect(s.data.get("streambert_dlTime_movie_9")).toBe("null");
  expect(getProgressSeconds("movie_9", s)).toBe(0);
});

test("setProgress preserves non-number foreign entries verbatim on rewrite", () => {
  const s = fakeStorage({
    streambert_progress: JSON.stringify({ foreign: "keep-me", movie_1: 10 }),
  });
  expect(setProgress("movie_1", { currentTime: 50, duration: 100 }, s)).toEqual({
    pct: 50,
    currentTime: 50,
  });
  const raw: unknown = JSON.parse(s.data.get("streambert_progress") ?? "{}");
  expect(raw).toEqual({ foreign: "keep-me", movie_1: 50 });
  // Read coercion unchanged: foreign non-number filtered from numeric map.
  expect(getProgressMap(s)).toEqual({ movie_1: 50 });
});

test("markUnwatched: mark/unmark round-trip preserves other entries", () => {
  const s = fakeStorage({
    streambert_watched: JSON.stringify({ other_key: true }),
  });
  expect(markWatched("movie_1", s)).toEqual({ other_key: true, movie_1: true });
  expect(markUnwatched("movie_1", s)).toEqual({ other_key: true });
  expect(getWatchedMap(s)).toEqual({ other_key: true });
});

test("markUnwatched: absent key leaves map unchanged", () => {
  const s = fakeStorage({
    streambert_watched: JSON.stringify({ movie_1: true }),
  });
  expect(markUnwatched("movie_missing", s)).toEqual({ movie_1: true });
  expect(getWatchedMap(s)).toEqual({ movie_1: true });
});

test("markUnwatched: corrupt watched map tolerated (reads as empty)", () => {
  const s = fakeStorage({ streambert_watched: "{broken" });
  expect(markUnwatched("movie_1", s)).toEqual({});
  expect(getWatchedMap(s)).toEqual({});
  // markWatched still works from the tolerated-empty state.
  expect(markWatched("movie_1", s)).toEqual({ movie_1: true });
});