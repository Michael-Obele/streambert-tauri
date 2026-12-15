// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  applyBlockedDelta,
  applyBlockedSessionReset,
  blockedDeltaAcceptedForSession,
  blockedModalKeyAction,
  coerceCount,
  createBlockedDeltaBuffer,
  drainBlockedDeltaBuffer,
  normalizeAcceptedBlockedDeltas,
  normalizeBlockedDelta,
  normalizeBlockStatsSnapshot,
  pushBufferedDelta,
  sortSessionDomains,
} from "./blockstats";

// ── normalizeBlockedDelta ────────────────────────────────────────────────────

test("normalizeBlockedDelta: current delta shape passes through sanitized", () => {
  expect(
    normalizeBlockedDelta({ total: 3, domains: { "a.com": 2, "b.com": 1 } }),
  ).toEqual({ total: 3, domains: { "a.com": 2, "b.com": 1 } });
});

test("normalizeBlockedDelta: legacy {count} becomes total with empty domains", () => {
  expect(normalizeBlockedDelta({ count: 7 })).toEqual({
    total: 7,
    domains: {},
  });
  expect(normalizeBlockedDelta({ count: 2, sourceId: "pip" })).toEqual({
    total: 2,
    domains: {},
  });
});

test("normalizeBlockedDelta: domains-only payload sums the domain counts", () => {
  expect(normalizeBlockedDelta({ domains: { "a.com": 2, "b.com": 3 } })).toEqual({
    total: 5,
    domains: { "a.com": 2, "b.com": 3 },
  });
});

test("normalizeBlockedDelta: invalid payloads coerce to zero", () => {
  const zero = { total: 0, domains: {} };
  expect(normalizeBlockedDelta(null)).toEqual(zero);
  expect(normalizeBlockedDelta(undefined)).toEqual(zero);
  expect(normalizeBlockedDelta("nope")).toEqual(zero);
  expect(normalizeBlockedDelta(42)).toEqual(zero);
  expect(normalizeBlockedDelta([])).toEqual(zero);
  expect(normalizeBlockedDelta({})).toEqual(zero);
  expect(normalizeBlockedDelta({ total: -3, domains: { "a.com": -1 } })).toEqual(zero);
  expect(normalizeBlockedDelta({ total: "x", domains: "y" })).toEqual(zero);
});

test("normalizeBlockedDelta: missing/invalid domains drop, total kept", () => {
  expect(normalizeBlockedDelta({ total: 4 })).toEqual({ total: 4, domains: {} });
  expect(
    normalizeBlockedDelta({ total: 4, domains: { "a.com": "bad", "b.com": 2, "": 9 } }),
  ).toEqual({ total: 4, domains: { "b.com": 2 } });
});

test("normalizeBlockedDelta: zero/invalid/fractional counts are coerced", () => {
  expect(normalizeBlockedDelta({ total: 0, domains: { "a.com": 0 } })).toEqual({
    total: 0,
    domains: {},
  });
  expect(normalizeBlockedDelta({ count: 0 })).toEqual({ total: 0, domains: {} });
  expect(normalizeBlockedDelta({ total: 2.9, domains: { "a.com": 1.7 } })).toEqual({
    total: 2,
    domains: { "a.com": 1 },
  });
  expect(coerceCount(-5)).toBe(0);
  expect(coerceCount(Number.NaN)).toBe(0);
  expect(coerceCount(Number.POSITIVE_INFINITY)).toBe(0);
  expect(coerceCount("3")).toBe(3);
  expect(coerceCount(true)).toBe(0);
});

// ── applyBlockedDelta (accumulation math) ────────────────────────────────────

test("applyBlockedDelta: accumulates totals and merges domain counts", () => {
  const acc = { total: 3, domains: { "a.com": 2, "b.com": 1 } };
  const next = applyBlockedDelta(acc, {
    total: 4,
    domains: { "a.com": 1, "c.com": 3 },
  });
  expect(next).toEqual({
    total: 7,
    domains: { "a.com": 3, "b.com": 1, "c.com": 3 },
  });
  // Pure: input untouched.
  expect(acc).toEqual({ total: 3, domains: { "a.com": 2, "b.com": 1 } });
});

test("applyBlockedDelta: zero delta is an identity accumulate", () => {
  const acc = { total: 5, domains: { "a.com": 5 } };
  expect(applyBlockedDelta(acc, { total: 0, domains: {} })).toEqual(acc);
});

// ── sortSessionDomains ───────────────────────────────────────────────────────

test("sortSessionDomains: descending by count, host ascending on ties", () => {
  expect(sortSessionDomains({ "b.com": 1, "a.com": 3, "c.com": 3 })).toEqual([
    ["a.com", 3],
    ["c.com", 3],
    ["b.com", 1],
  ]);
  expect(sortSessionDomains({})).toEqual([]);
  expect(sortSessionDomains({ "zero.com": 0, "a.com": 2 })).toEqual([
    ["a.com", 2],
  ]);
});
// ── applyBlockedSessionReset (resetSession semantics, item 13) ──────────────

test("applyBlockedSessionReset: same key is a no-op (session kept)", () => {
  const state = {
    sessionKey: "42",
    sessionTotal: 5,
    sessionDomains: { "a.com": 5 },
    alltimeTotal: 100,
  };
  expect(applyBlockedSessionReset(state, "42")).toEqual(state);
  expect(applyBlockedSessionReset(state, 42)).toEqual(state);
});

test("applyBlockedSessionReset: changed key zeroes session, keeps alltime", () => {
  const state = {
    sessionKey: "42_s1_e1",
    sessionTotal: 5,
    sessionDomains: { "a.com": 5 },
    alltimeTotal: 100,
  };
  const next = applyBlockedSessionReset(state, "42_s1_e2");
  expect(next).toEqual({
    sessionKey: "42_s1_e2",
    sessionTotal: 0,
    sessionDomains: {},
    alltimeTotal: 100,
  });
  // Pure: input untouched.
  expect(state.sessionTotal).toBe(5);
});

// ── init buffer/replay ordering (item 4) ────────────────────────────────────

test("delta buffer: arrival order preserved, drain switches to live", () => {
  const buffer = createBlockedDeltaBuffer();
  pushBufferedDelta(buffer, { total: 2, domains: { "a.com": 2 } });
  pushBufferedDelta(buffer, { count: 3 });
  pushBufferedDelta(buffer, { total: 1, domains: { "p.com": 1 }, sourceId: "vidfast-pip" });
  pushBufferedDelta(buffer, null);
  // RAW passthrough (item 1): no normalization, sourceId preserved.
  expect(drainBlockedDeltaBuffer(buffer)).toEqual([
    { total: 2, domains: { "a.com": 2 } },
    { count: 3 },
    { total: 1, domains: { "p.com": 1 }, sourceId: "vidfast-pip" },
    null,
  ]);
  // Live mode: further pushes are dropped by the buffer (handled live by
  // the caller) and a second drain is empty.
  pushBufferedDelta(buffer, { total: 9, domains: {} });
  expect(drainBlockedDeltaBuffer(buffer)).toEqual([]);
});

// ── session-source acceptance matrix (item 10) ──────────────────────────────

test("blockedDeltaAcceptedForSession: full acceptance matrix", () => {
  // No active session: accept everything.
  expect(blockedDeltaAcceptedForSession(null, undefined)).toBe(true);
  expect(blockedDeltaAcceptedForSession(null, "vidfast")).toBe(true);
  expect(blockedDeltaAcceptedForSession(null, "vidfast-pip")).toBe(true);
  // Active session: main-lane (no sourceId) accepted.
  expect(blockedDeltaAcceptedForSession("vidfast", undefined)).toBe(true);
  // Exact source and its pip variant accepted.
  expect(blockedDeltaAcceptedForSession("vidfast", "vidfast")).toBe(true);
  expect(blockedDeltaAcceptedForSession("vidfast", "vidfast-pip")).toBe(true);
  // Foreign sources (incl. another lane's pip id) dropped.
  expect(blockedDeltaAcceptedForSession("vidfast", "vidsrc")).toBe(false);
  expect(blockedDeltaAcceptedForSession("vidfast", "vidsrc-pip")).toBe(false);
  expect(blockedDeltaAcceptedForSession("vidfast-pip", "vidfast")).toBe(false);
});

test("session-match after reset to new media drops old-source deltas", () => {
  const active = "newsource";
  expect(blockedDeltaAcceptedForSession(active, "oldsource")).toBe(false);
  expect(blockedDeltaAcceptedForSession(active, "oldsource-pip")).toBe(false);
  expect(blockedDeltaAcceptedForSession(active, "newsource-pip")).toBe(true);
});

// ── blockedModalKeyAction (items 2/11 pure decision logic) ──────────────────

test("blockedModalKeyAction: Escape closes, other keys pass", () => {
  const base = { shiftKey: false, activeIndex: 0, focusableCount: 3 };
  expect(blockedModalKeyAction({ ...base, key: "Escape" })).toBe("close");
  expect(blockedModalKeyAction({ ...base, key: "a" })).toBe("pass");
  expect(blockedModalKeyAction({ ...base, key: "Enter" })).toBe("pass");
});

test("blockedModalKeyAction: Tab wraps at edges, passes in the middle", () => {
  const at = (activeIndex: number, shiftKey = false, focusableCount = 3) =>
    blockedModalKeyAction({ key: "Tab", shiftKey, activeIndex, focusableCount });
  expect(at(0)).toBe("pass");
  expect(at(1)).toBe("pass");
  expect(at(2)).toBe("wrap-first");
  expect(at(0, true)).toBe("wrap-last");
  expect(at(1, true)).toBe("pass");
  expect(at(2, true)).toBe("pass");
  expect(at(-1)).toBe("wrap-first");
  expect(at(-1, true)).toBe("wrap-last");
  expect(at(0, false, 0)).toBe("trap");
});
// ── raw buffer + replay acceptance (micro-fix item 1) ───────────────────────

test("replay: mismatched pip delta dropped, matched applied (normalized)", () => {
  const buffer = createBlockedDeltaBuffer();
  pushBufferedDelta(buffer, { total: 2, domains: { "a.com": 2 }, sourceId: "other-pip" });
  pushBufferedDelta(buffer, { total: 1, domains: { "b.com": 1 }, sourceId: "vidfast-pip" });
  pushBufferedDelta(buffer, { total: 3, domains: { "c.com": 3 } });
  pushBufferedDelta(buffer, { total: 1, domains: { "d.com": 1 }, sourceId: "vidfast" });
  const raw = drainBlockedDeltaBuffer(buffer);
  // Raw payloads preserved verbatim (sourceId intact) until replay.
  expect(raw).toHaveLength(4);
  expect(normalizeAcceptedBlockedDeltas(raw, "vidfast")).toEqual([
    { total: 1, domains: { "b.com": 1 } },
    { total: 3, domains: { "c.com": 3 } },
    { total: 1, domains: { "d.com": 1 } },
  ]);
  // No active session at replay: everything applies (normalized).
  expect(normalizeAcceptedBlockedDeltas(raw, null)).toHaveLength(4);
});

// ── normalizeBlockStatsSnapshot (item 5: absolute set, invalid -> ignore) ───

test("normalizeBlockStatsSnapshot: absolute payload passes through", () => {
  expect(
    normalizeBlockStatsSnapshot({ total: 12, domains: { "a.com": 12 } }),
  ).toEqual({ total: 12, domains: { "a.com": 12 } });
  expect(normalizeBlockStatsSnapshot({ total: 0, domains: {} })).toEqual({
    total: 0,
    domains: {},
  });
});

test("normalizeBlockStatsSnapshot: invalid payloads -> null (ignore)", () => {
  expect(normalizeBlockStatsSnapshot(null)).toBeNull();
  expect(normalizeBlockStatsSnapshot(undefined)).toBeNull();
  expect(normalizeBlockStatsSnapshot("x")).toBeNull();
  expect(normalizeBlockStatsSnapshot([])).toBeNull();
  expect(normalizeBlockStatsSnapshot({})).toBeNull();
  expect(normalizeBlockStatsSnapshot({ sourceId: "vidfast" })).toBeNull();
});
