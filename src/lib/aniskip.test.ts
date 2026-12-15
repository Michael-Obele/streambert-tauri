// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  decideAutoSkip,
  fetchAniSkipTimings,
  mapSkipRanges,
  normalizeIntroSkipMode,
  rangeAt,
  segmentKey,
  type SkipStorageLike,
} from "./aniskip";

function fakeStorage(initial: Record<string, string> = {}): SkipStorageLike & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem(key: string) { return data.get(key) ?? null; },
    setItem(key: string, value: string) { data.set(key, value); },
  };
}

test("normalizeIntroSkipMode: auto/manual pass, everything else off (upstream default)", () => {
  expect(normalizeIntroSkipMode("auto")).toBe("auto");
  expect(normalizeIntroSkipMode("manual")).toBe("manual");
  expect(normalizeIntroSkipMode("off")).toBe("off");
  expect(normalizeIntroSkipMode(null)).toBe("off");
  expect(normalizeIntroSkipMode(undefined)).toBe("off");
  expect(normalizeIntroSkipMode("bogus")).toBe("off");
});

test("mapSkipRanges: op -> intro, ed -> outro, unknown types ignored", () => {
  const mapped = mapSkipRanges([
    { skipType: "op", interval: { startTime: 0, endTime: 90 } },
    { skipType: "ed", interval: { startTime: 1300, endTime: 1390 } },
    { skipType: "recap", interval: { startTime: 10, endTime: 20 } },
  ]);
  expect(mapped).toEqual({
    intro: { startTime: 0, endTime: 90 },
    outro: { startTime: 1300, endTime: 1390 },
  });
});

test("mapSkipRanges: malformed entries skipped, empty mapping -> null", () => {
  expect(mapSkipRanges(null)).toBeNull();
  expect(mapSkipRanges([])).toBeNull();
  expect(mapSkipRanges([{ skipType: "op" }])).toBeNull();
  expect(
    mapSkipRanges([{ skipType: "mixed-ed", interval: { startTime: 5, endTime: 5 } }]),
  ).toBeNull();
});

test("rangeAt: inside uses upstream end-1 margin", () => {
  const timings = { intro: { startTime: 10, endTime: 100 }, outro: { startTime: 200, endTime: 260 } };
  expect(rangeAt(timings, 10)?.segment).toBe("intro");
  expect(rangeAt(timings, 98)?.segment).toBe("intro");
  expect(rangeAt(timings, 99)).toBeNull();
  expect(rangeAt(timings, 9)).toBeNull();
  expect(rangeAt(timings, 250)?.segment).toBe("outro");
  expect(rangeAt(null, 50)).toBeNull();
});

test("decideAutoSkip: seeks once per entry, re-arms on seek-back, manual/off never seek", () => {
  const timings = { intro: { startTime: 10, endTime: 100 } };
  const base = { timings, episodeKey: "tv_1_s1e2" };
  expect(decideAutoSkip({ ...base, mode: "auto", currentTime: 50, lastSkippedKey: null }))
    .toEqual({ action: "seek", segment: "intro", endTime: 100, key: segmentKey("tv_1_s1e2", "intro") });
  expect(
    decideAutoSkip({ ...base, mode: "auto", currentTime: 50, lastSkippedKey: segmentKey("tv_1_s1e2", "intro") }).action,
  ).toBe("none");
  expect(
    decideAutoSkip({ ...base, mode: "auto", currentTime: 5, lastSkippedKey: segmentKey("tv_1_s1e2", "intro") }).action,
  ).toBe("rearm");
  expect(decideAutoSkip({ ...base, mode: "manual", currentTime: 50, lastSkippedKey: null }).action).toBe("none");
  expect(decideAutoSkip({ ...base, mode: "off", currentTime: 50, lastSkippedKey: null }).action).toBe("none");
  // Different episode key seeks again.
  expect(
    decideAutoSkip({ mode: "auto", timings, currentTime: 50, lastSkippedKey: segmentKey("tv_1_s1e2", "intro"), episodeKey: "tv_1_s1e3" }).action,
  ).toBe("seek");
});

test("fetchAniSkipTimings: maps response and caches 7 days", async () => {
  const storage = fakeStorage();
  let requested = "";
  const fetchFn = async (url: string): Promise<Response> => {
    requested = url;
    return {
      ok: true,
      status: 200,
      json: async () => ({
        found: true,
        results: [{ skipType: "op", interval: { startTime: 0, endTime: 90 } }],
      }),
    } as Response;
  };
  const timings = await fetchAniSkipTimings(5114, 1, { fetchFn, storage });
  expect(timings).toEqual({ intro: { startTime: 0, endTime: 90 } });
  expect(requested).toContain("api.aniskip.com/v2/skip-times/5114/1");
  expect(requested).toContain("types[]=op");
  const cached = await fetchAniSkipTimings(5114, 1, {
    fetchFn: async () => { throw new Error("must not fetch"); },
    storage,
  });
  expect(cached).toEqual({ intro: { startTime: 0, endTime: 90 } });
});

test("fetchAniSkipTimings: failures are silent nulls (404 cached, network uncached)", async () => {
  const storage = fakeStorage();
  const notFound = async (): Promise<Response> =>
    ({ ok: false, status: 404, json: async () => ({}) }) as Response;
  expect(await fetchAniSkipTimings(999, 3, { fetchFn: notFound, storage })).toBeNull();
  expect(storage.data.has("streambert_aniskipCache")).toBe(true);
  const boom = async (): Promise<Response> => { throw new Error("offline"); };
  expect(await fetchAniSkipTimings(888, 3, { fetchFn: boom, storage })).toBeNull();
  expect(await fetchAniSkipTimings(null, 1, { fetchFn: boom, storage })).toBeNull();
  expect(await fetchAniSkipTimings(888, null, { fetchFn: boom, storage })).toBeNull();
});

test("mapSkipRanges: valid mixed-op/mixed-ed map to intro/outro", () => {
  expect(
    mapSkipRanges([
      { skipType: "mixed-op", interval: { startTime: 12, endTime: 95 } },
      { skipType: "mixed-ed", interval: { startTime: 1290, endTime: 1385 } },
    ]),
  ).toEqual({
    intro: { startTime: 12, endTime: 95 },
    outro: { startTime: 1290, endTime: 1385 },
  });
});

test("fetchAniSkipTimings: expired cache entry refetches", async () => {
  const storage = fakeStorage({
    streambert_aniskipCache: JSON.stringify({
      "5114_2": { data: { intro: { startTime: 0, endTime: 30 } }, expiresAt: Date.now() - 1000 },
    }),
  });
  let calls = 0;
  const fetchFn = async (): Promise<Response> => {
    calls++;
    return {
      ok: true,
      status: 200,
      json: async () => ({
        found: true,
        results: [{ skipType: "op", interval: { startTime: 0, endTime: 90 } }],
      }),
    } as Response;
  };
  const timings = await fetchAniSkipTimings(5114, 2, { fetchFn, storage });
  expect(calls).toBe(1);
  expect(timings).toEqual({ intro: { startTime: 0, endTime: 90 } });
});

test("fetchAniSkipTimings: network failure leaves no cache entry", async () => {
  const storage = fakeStorage();
  const boom = async (): Promise<Response> => { throw new Error("offline"); };
  expect(await fetchAniSkipTimings(777, 4, { fetchFn: boom, storage })).toBeNull();
  const raw = storage.data.get("streambert_aniskipCache");
  expect(raw === undefined || !raw.includes("777_4")).toBe(true);
});
