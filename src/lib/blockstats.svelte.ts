// Reactive blocked-stats state (M6-3): Svelte 5 runes port of upstream
// useBlockedStats.js. Session counters reset when the media key changes
// (movie id / TV id+season+episode); the all-time total loads once and
// then accumulates batched deltas from the Rust store. Pure helpers live
// in blockstats.ts so they stay unit-testable without the Svelte compiler.

import { getBlockStats, onBlockedStatsUpdate, onBlockStatsSnapshot } from "./api";
import {
  applyBlockedDelta,
  applyBlockedSessionReset,
  blockedDeltaAcceptedForSession,
  blockedDeltaSourceIdOf,
  createBlockedDeltaBuffer,
  drainBlockedDeltaBuffer,
  normalizeAcceptedBlockedDeltas,
  normalizeBlockedDelta,
  pushBufferedDelta,
  sortSessionDomains,
  type BlockedDelta,
} from "./blockstats";

export const blockedStats = $state<{
  sessionTotal: number;
  sessionDomains: Record<string, number>;
  alltimeTotal: number;
  showModal: boolean;
  sessionKey: string | null;
  blockedSessionSource: string | null;
}>({
  sessionTotal: 0,
  sessionDomains: {},
  alltimeTotal: 0,
  showModal: false,
  sessionKey: null,
  blockedSessionSource: null,
});

let initPromise: Promise<void> | null = null;

/**
 * Lazy one-time init (pages call this; repeat calls share the same
 * promise, so the all-time load and listener registration never run
 * twice). The all-time load assigns like upstream's setAlltimeTotal on
 * mount; later deltas accumulate on top.
 */
export function initBlockStats(): Promise<void> {
  if (initPromise) return initPromise;
  initPromise = (async () => {
    // Subscribe FIRST, buffering deltas, so nothing emitted while the
    // snapshot is in flight is lost (fix round item 4). Order: buffer ->
    // snapshot assign -> replay buffered through the live path -> live.
    const buffer = createBlockedDeltaBuffer();
    try {
      await onBlockedStatsUpdate((payload) => {
        if (buffer.buffering) pushBufferedDelta(buffer, payload);
        else applyBlockedDeltaToState(payload);
      });
    } catch {}
    // Post-merge absolute refresh (item 5): SET alltimeTotal only;
    // session counters untouched. Invalid payloads never reach here.
    try {
      await onBlockStatsSnapshot((snap) => {
        blockedStats.alltimeTotal = snap.total;
      });
    } catch {}
    try {
      const stats = await getBlockStats();
      blockedStats.alltimeTotal = normalizeBlockedDelta(stats).total;
    } catch {}
    // Synchronous drain+replay: no listener callback can interleave.
    // Replay normalizes RAW payloads + applies the session-source
    // acceptance matrix at replay time (item 1), same as live.
    for (const delta of normalizeAcceptedBlockedDeltas(
      drainBlockedDeltaBuffer(buffer),
      blockedStats.blockedSessionSource,
    )) {
      applyBlockedDeltaToState(delta);
    }
  })();
  return initPromise;
}

/** Stamp/clear the active player session sourceId (item 10). */
export function setBlockedSessionSource(sourceId: string | null): void {
  blockedStats.blockedSessionSource = sourceId;
}

/** Accumulate one (raw or normalized) delta into session + all-time. */
export function applyBlockedDeltaToState(delta: unknown): void {
  if (
    !blockedDeltaAcceptedForSession(
      blockedStats.blockedSessionSource,
      blockedDeltaSourceIdOf(delta),
    )
  ) {
    return;
  }
  const normalized: BlockedDelta = normalizeBlockedDelta(delta);
  blockedStats.alltimeTotal += normalized.total;
  const next = applyBlockedDelta(
    { total: blockedStats.sessionTotal, domains: blockedStats.sessionDomains },
    normalized,
  );
  blockedStats.sessionTotal = next.total;
  blockedStats.sessionDomains = next.domains;
}

/**
 * Reset session counters when the media key changes; same key is a
 * no-op (upstream useEffect([resetKey]) semantics).
 */
export function resetSession(key: string | number | null | undefined): void {
  const next = applyBlockedSessionReset(
    {
      sessionKey: blockedStats.sessionKey,
      sessionTotal: blockedStats.sessionTotal,
      sessionDomains: blockedStats.sessionDomains,
      alltimeTotal: blockedStats.alltimeTotal,
    },
    key,
  );
  blockedStats.sessionKey = next.sessionKey;
  blockedStats.sessionTotal = next.sessionTotal;
  blockedStats.sessionDomains = next.sessionDomains;
}

/** Session [domain, count] rows sorted descending (upstream getSessionDomains). */
export function getSessionDomainsSorted(): Array<[string, number]> {
  return sortSessionDomains(blockedStats.sessionDomains);
}

export function setBlockedModalOpen(open: boolean): void {
  blockedStats.showModal = open;
}
