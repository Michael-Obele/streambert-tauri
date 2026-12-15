// Discord Rich Presence payload builders ported from upstream
// src/utils/discordPresence.js: settings normalization plus the exact
// watching/idle activity shapes forwarded to the main process.

export interface DiscordRpcSettings {
  enabled: boolean;
  showCover: boolean;
  showTimestamp: boolean;
  showButton: boolean;
}

export interface DiscordWatchingInfo {
  title?: string | null;
  subtitle?: string | null;
  posterUrl?: string | null;
  startedAt?: number | null;
}

const APP_ICON_URL =
  "https://raw.githubusercontent.com/truelockmc/streambert/main/public/icon.png";
const GITHUB_URL = "https://github.com/truelockmc/streambert";

// Upstream readDiscordRpcSettings semantics over raw stored values:
// enabled is truthiness, the three show* flags default on unless false.
export function normalizeDiscordSettings(raw: {
  enabled?: unknown;
  showCover?: unknown;
  showTimestamp?: unknown;
  showButton?: unknown;
}): DiscordRpcSettings {
  return {
    enabled: !!raw.enabled,
    showCover: raw.showCover !== false,
    showTimestamp: raw.showTimestamp !== false,
    showButton: raw.showButton !== false,
  };
}

function baseAssets(posterUrl: string | null | undefined, settings: DiscordRpcSettings): Record<string, string> {
  if (settings.showCover && posterUrl) {
    return { large_image: posterUrl, small_image: APP_ICON_URL, small_text: "Streambert" };
  }
  return { large_image: APP_ICON_URL };
}

function activityButtons(settings: DiscordRpcSettings): Array<Record<string, string>> | undefined {
  return settings.showButton ? [{ label: "Watch media for free", url: GITHUB_URL }] : undefined;
}

export function buildWatchingActivity(
  info: DiscordWatchingInfo,
  settings: DiscordRpcSettings,
): Record<string, unknown> | null {
  if (!settings.enabled) return null;
  const activity: Record<string, unknown> = {
    type: 3,
    details: (info.title || "").slice(0, 128) || "Streambert",
    state: (info.subtitle || "Streambert").slice(0, 128),
    assets: {
      ...baseAssets(info.posterUrl, settings),
      large_text: (info.title || "").slice(0, 128) || "Streambert",
    },
  };
  if (settings.showTimestamp && info.startedAt) {
    activity.timestamps = { start: info.startedAt };
  }
  const btns = activityButtons(settings);
  if (btns) activity.buttons = btns;
  return activity;
}

export function buildIdleActivity(settings: DiscordRpcSettings): Record<string, unknown> | null {
  if (!settings.enabled) return null;
  const activity: Record<string, unknown> = {
    type: 3,
    details: "Idling",
    assets: { large_image: APP_ICON_URL, large_text: "Streambert" },
  };
  const btns = activityButtons(settings);
  if (btns) activity.buttons = btns;
  return activity;
}

export function buildClearActivity(): null {
  return null;
}

// Last watching context (module state): settings toggles re-send the
// current activity through sendCurrentDiscordActivity (finding 8).
let lastWatchingInfo: DiscordWatchingInfo | null = null;

export function cacheWatchingActivity(
  info: DiscordWatchingInfo,
  settings: DiscordRpcSettings,
): Record<string, unknown> | null {
  lastWatchingInfo = info;
  return buildWatchingActivity(info, settings);
}

export function cacheIdleActivity(
  settings: DiscordRpcSettings,
): Record<string, unknown> | null {
  lastWatchingInfo = null;
  return buildIdleActivity(settings);
}

export function getCachedWatchingInfo(): DiscordWatchingInfo | null {
  return lastWatchingInfo;
}

// Rebuild from the cached context with fresh settings (watching if a
// detail context is cached, else idle) and hand it to the sender.
export function sendCurrentDiscordActivity(
  settings: DiscordRpcSettings,
  send: (activity: Record<string, unknown>) => void,
): Record<string, unknown> | null {
  const activity = lastWatchingInfo
    ? buildWatchingActivity(lastWatchingInfo, settings)
    : buildIdleActivity(settings);
  if (activity) send(activity);
  return activity;
}

