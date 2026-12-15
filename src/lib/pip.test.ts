// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  normalizeM3u8Found,
  normalizePipWindowClosed,
  normalizePlayerFullscreen,
} from "./pip";

// ── pip-window-closed ────────────────────────────────────────────────────────

test("normalizePipWindowClosed: current object shape keeps sourceId", () => {
  expect(normalizePipWindowClosed({ sourceId: "vidfast-pip" })).toEqual({
    sourceId: "vidfast-pip",
  });
});

test("normalizePipWindowClosed: legacy bare bool / null / undefined carry no identity", () => {
  expect(normalizePipWindowClosed(true)).toEqual({});
  expect(normalizePipWindowClosed(false)).toEqual({});
  expect(normalizePipWindowClosed(null)).toEqual({});
  expect(normalizePipWindowClosed(undefined)).toEqual({});
});

test("normalizePipWindowClosed: object without a usable sourceId drops it", () => {
  expect(normalizePipWindowClosed({})).toEqual({});
  expect(normalizePipWindowClosed({ sourceId: "" })).toEqual({});
  expect(normalizePipWindowClosed({ sourceId: 42 })).toEqual({});
});

test("normalizePipWindowClosed: bare string is taken as sourceId", () => {
  expect(normalizePipWindowClosed("vidfast-pip")).toEqual({ sourceId: "vidfast-pip" });
});

test("normalizePipWindowClosed: invalid shapes (array/number/non-string sourceId) -> no identity", () => {
  expect(normalizePipWindowClosed([])).toEqual({});
  expect(normalizePipWindowClosed(["vidfast-pip"])).toEqual({});
  expect(normalizePipWindowClosed(42)).toEqual({});
  expect(normalizePipWindowClosed({ sourceId: ["x"] })).toEqual({});
  expect(normalizePipWindowClosed({ sourceId: ["x"], extra: 1 })).toEqual({});
});

// ── m3u8-found (player string vs pip object) ─────────────────────────────────

test("normalizeM3u8Found: player bare string and pip object", () => {
  expect(normalizeM3u8Found("https://cdn.example.com/a.m3u8")).toEqual({
    url: "https://cdn.example.com/a.m3u8",
  });
  expect(
    normalizeM3u8Found({ url: "https://cdn.example.com/b.m3u8", sourceId: "vidfast-pip" }),
  ).toEqual({ url: "https://cdn.example.com/b.m3u8", sourceId: "vidfast-pip" });
});

test("normalizeM3u8Found: invalid payloads yield an empty url (callers drop it)", () => {
  expect(normalizeM3u8Found(null)).toEqual({ url: "" });
  expect(normalizeM3u8Found(undefined)).toEqual({ url: "" });
  expect(normalizeM3u8Found({})).toEqual({ url: "" });
  expect(normalizeM3u8Found({ url: 7, sourceId: "x" })).toEqual({ url: "", sourceId: "x" });
});

// ── player-fullscreen (player bool vs pip object) ────────────────────────────

test("normalizePlayerFullscreen: player bare bool and pip object", () => {
  expect(normalizePlayerFullscreen(true)).toEqual({ active: true });
  expect(normalizePlayerFullscreen(false)).toEqual({ active: false });
  expect(normalizePlayerFullscreen({ active: true, sourceId: "vidfast-pip" })).toEqual({
    active: true,
    sourceId: "vidfast-pip",
  });
});

test("normalizePlayerFullscreen: null/unknown -> inactive", () => {
  expect(normalizePlayerFullscreen(null)).toEqual({ active: false });
  expect(normalizePlayerFullscreen({})).toEqual({ active: false });
});

test("invalid shapes: m3u8 number/bool/array and fullscreen non-bool -> safe defaults", () => {
  expect(normalizeM3u8Found(42)).toEqual({ url: "" });
  expect(normalizeM3u8Found(true)).toEqual({ url: "" });
  expect(normalizeM3u8Found([])).toEqual({ url: "" });
  expect(normalizeM3u8Found(["https://cdn.example.com/a.m3u8"])).toEqual({ url: "" });
  expect(normalizeM3u8Found({ url: ["x"] })).toEqual({ url: "" });
  expect(normalizePlayerFullscreen(1)).toEqual({ active: false });
  expect(normalizePlayerFullscreen("yes")).toEqual({ active: false });
  expect(normalizePlayerFullscreen([])).toEqual({ active: false });
  expect(normalizePlayerFullscreen({ active: "yes" })).toEqual({ active: false });
  expect(normalizePlayerFullscreen({ active: 1, sourceId: "s" })).toEqual({
    active: false,
    sourceId: "s",
  });
});
