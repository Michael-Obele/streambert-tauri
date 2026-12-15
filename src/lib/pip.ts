// Pure payload normalizers for player / pop-out (PiP) events (Task 22).
// Rust emits legacy bare payloads for the main player (m3u8 string,
// fullscreen bool) and object payloads carrying the session sourceId for
// pip; the pip lifecycle events carry objects after the Task 20 fix but
// older shapes (bare bool / null) are normalized tolerantly here so the
// listeners in api.ts stay one-liners and every shape is unit-testable
// without Tauri imports.

export interface M3u8FoundPayload {
  url: string;
  sourceId?: string;
}

export interface PlayerFullscreenPayload {
  active: boolean;
  sourceId?: string;
}

export interface PipWindowClosedPayload {
  sourceId?: string;
}

function sourceIdOf(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

function recordOf(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** Player: bare string URL. Pip: {url, sourceId}. Anything else: {url:""}. */
export function normalizeM3u8Found(payload: unknown): M3u8FoundPayload {
  if (typeof payload === "string") return { url: payload };
  const rec = recordOf(payload);
  if (!rec) return { url: "" };
  return {
    url: typeof rec.url === "string" ? rec.url : "",
    sourceId: sourceIdOf(rec.sourceId),
  };
}

/** Player: bare boolean. Pip: {active, sourceId}. Anything else: inactive. */
export function normalizePlayerFullscreen(payload: unknown): PlayerFullscreenPayload {
  if (typeof payload === "boolean") return { active: payload };
  const rec = recordOf(payload);
  if (!rec) return { active: false };
  return { active: rec.active === true, sourceId: sourceIdOf(rec.sourceId) };
}

/**
 * Current Rust shape: {sourceId}. Legacy shapes tolerated: bare bool
 * (closed signal, no identity) and null/undefined (no identity) both
 * normalize to {} — callers treat a missing sourceId as "the pip window".
 * A bare non-empty string is taken as the sourceId.
 */
export function normalizePipWindowClosed(payload: unknown): PipWindowClosedPayload {
  const fromString = sourceIdOf(payload);
  if (fromString !== undefined) return { sourceId: fromString };
  const rec = recordOf(payload);
  if (!rec) return {};
  const sourceId = sourceIdOf(rec.sourceId);
  return sourceId !== undefined ? { sourceId } : {};
}

