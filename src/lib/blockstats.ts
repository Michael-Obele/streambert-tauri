// Pure blocked-stats helpers (M6-3): normalization of the Rust
// "blocked-stats-update" payload, delta accumulation, and session-domain
// sorting. Kept free of Svelte runes and Tauri imports so bun:test can
// exercise every shape. Reactive state lives in blockstats.svelte.ts.

export interface BlockedDelta {
  total: number;
  domains: Record<string, number>;
}

function recordOf(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** Coerce an unknown count to a non-negative integer (invalid -> 0). */
export function coerceCount(value: unknown): number {
  let n: number;
  if (typeof value === "number") {
    n = value;
  } else if (typeof value === "string" && value.trim() !== "") {
    n = Number(value);
  } else {
    return 0;
  }
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.floor(n);
}

/**
 * Normalize a blocked-stats payload:
 * - current upstream/Rust delta {total, domains} -> as-is (sanitized)
 * - legacy {count} (pre-M6-3 bare counter) -> {total: count, domains: {}}
 * - {domains} with no total -> total is the domain sum
 * - anything invalid -> {total: 0, domains: {}}
 */
export function normalizeBlockedDelta(payload: unknown): BlockedDelta {
  const rec = recordOf(payload);
  if (!rec) return { total: 0, domains: {} };
  const domains: Record<string, number> = {};
  const rawDomains = recordOf(rec.domains);
  if (rawDomains) {
    for (const [host, count] of Object.entries(rawDomains)) {
      const n = coerceCount(count);
      if (host && n > 0) domains[host] = n;
    }
  }
  let total: number;
  if (rec.total !== undefined) {
    total = coerceCount(rec.total);
  } else if (rec.count !== undefined) {
    total = coerceCount(rec.count);
  } else {
    total = Object.values(domains).reduce((sum, n) => sum + n, 0);
  }
  return { total, domains };
}

/** Accumulate a delta into running {total, domains} counters (pure). */
export function applyBlockedDelta(acc: BlockedDelta, delta: BlockedDelta): BlockedDelta {
  const domains: Record<string, number> = { ...acc.domains };
  for (const [host, count] of Object.entries(delta.domains)) {
    domains[host] = coerceCount(domains[host]) + coerceCount(count);
  }
  return {
    total: coerceCount(acc.total) + coerceCount(delta.total),
    domains,
  };
}

export interface BlockedSessionState {
  sessionKey: string | null;
  sessionTotal: number;
  sessionDomains: Record<string, number>;
  alltimeTotal: number;
}

/**
 * Pure resetSession semantics: same key -> state unchanged; changed key
 * zeroes session counters and preserves the all-time total.
 */
export function applyBlockedSessionReset(
  state: BlockedSessionState,
  key: string | number | null | undefined,
): BlockedSessionState {
  const nextKey = key === null || key === undefined ? null : String(key);
  if (nextKey === state.sessionKey) {
    return { ...state, sessionDomains: { ...state.sessionDomains } };
  }
  return {
    sessionKey: nextKey,
    sessionTotal: 0,
    sessionDomains: {},
    alltimeTotal: state.alltimeTotal,
  };
}

/**
 * Session-source acceptance (fix round item 10): no active session ->
 * accept (no player context); delta without sourceId -> accept (main
 * player lane); delta with sourceId -> accept iff it equals the active
 * source or its "<source>-pip" pop-out variant, else DROP.
 */
export function blockedDeltaAcceptedForSession(
  activeSourceId: string | null,
  deltaSourceId: string | undefined,
): boolean {
  if (!activeSourceId) return true;
  if (!deltaSourceId) return true;
  return (
    deltaSourceId === activeSourceId ||
    deltaSourceId === activeSourceId + "-pip"
  );
}

/** Extract a delta payload's sourceId, if it carries a usable one. */
export function blockedDeltaSourceIdOf(payload: unknown): string | undefined {
  const rec = recordOf(payload);
  if (!rec) return undefined;
  const sid = rec.sourceId;
  return typeof sid === "string" && sid ? sid : undefined;
}

/**
 * Replay-time normalization (micro-fix item 1): normalize each buffered
 * RAW payload and apply the same session-source acceptance matrix as
 * live deltas, against the session active at replay time.
 */
export function normalizeAcceptedBlockedDeltas(
  payloads: readonly unknown[],
  activeSourceId: string | null,
): BlockedDelta[] {
  const out: BlockedDelta[] = [];
  for (const payload of payloads) {
    if (
      !blockedDeltaAcceptedForSession(
        activeSourceId,
        blockedDeltaSourceIdOf(payload),
      )
    ) {
      continue;
    }
    out.push(normalizeBlockedDelta(payload));
  }
  return out;
}

/**
 * Absolute snapshot payload (post-merge "block-stats-snapshot" event,
 * item 5): {total, domains} are absolute values to SET, not deltas to
 * add. Invalid payloads (no usable total/count/domains) -> null (ignore).
 */
export function normalizeBlockStatsSnapshot(payload: unknown): BlockedDelta | null {
  const rec = recordOf(payload);
  if (!rec) return null;
  if (
    rec.total === undefined &&
    rec.count === undefined &&
    rec.domains === undefined
  ) {
    return null;
  }
  return normalizeBlockedDelta(payload);
}

/**
 * Init-race buffer (item 4): deltas arriving while the all-time snapshot
 * is in flight are buffered RAW (sourceId preserved, arrival order),
 * then normalized + session-matched at replay time (item 1).
 */
export interface BlockedDeltaBuffer {
  buffering: boolean;
  pending: unknown[];
}

export function createBlockedDeltaBuffer(): BlockedDeltaBuffer {
  return { buffering: true, pending: [] };
}

export function pushBufferedDelta(buffer: BlockedDeltaBuffer, payload: unknown): void {
  if (!buffer.buffering) return;
  buffer.pending.push(payload);
}

/** Drain buffered RAW payloads in arrival order and switch to live mode. */
export function drainBlockedDeltaBuffer(buffer: BlockedDeltaBuffer): unknown[] {
  const pending = buffer.pending;
  buffer.pending = [];
  buffer.buffering = false;
  return pending;
}

export type BlockedModalKeyAction =
  | "close"
  | "wrap-first"
  | "wrap-last"
  | "trap"
  | "pass";

/**
 * Pure modal keyboard decision (items 2/11): Escape closes; Tab wraps
 * at the dialog edges (or traps when nothing is focusable, or enters at
 * an end when focus is outside the focusable list); everything else
 * passes through untouched (no stopPropagation).
 */
export function blockedModalKeyAction(input: {
  key: string;
  shiftKey: boolean;
  activeIndex: number;
  focusableCount: number;
}): BlockedModalKeyAction {
  if (input.key === "Escape") return "close";
  if (input.key !== "Tab") return "pass";
  if (input.focusableCount <= 0) return "trap";
  if (input.activeIndex < 0) return input.shiftKey ? "wrap-last" : "wrap-first";
  if (!input.shiftKey && input.activeIndex >= input.focusableCount - 1) {
    return "wrap-first";
  }
  if (input.shiftKey && input.activeIndex <= 0) return "wrap-last";
  return "pass";
}

/** Session domains sorted by count descending, host ascending on ties. */
export function sortSessionDomains(
  domains: Record<string, number>,
): Array<[string, number]> {
  return Object.entries(domains)
    .map(([host, count]): [string, number] => [host, coerceCount(count)])
    .filter(([, count]) => count > 0)
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
}
