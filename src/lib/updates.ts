// Update checker ported from upstream src/utils/updates.js: source
// registry (GitHub/Codeberg), version normalization + semver compare,
// stable-release selection, asset mapping by extension, and the
// cross-source fallback wrapper. Fetch/abort uses a manual controller
// (AbortSignal.timeout is missing in older WebKit).

import { getAppVersion } from "./api";

export const GITHUB_REPO = "Michael-Obele/streambert-tauri";
export const CODEBERG_REPO = "Michael-Obele/streambert-tauri";

export interface UpdateSourceConfig {
  id: string;
  label: string;
  apiUrl: string;
  headers: Record<string, string>;
  fallbackUrl: string;
}

export const UPDATE_SOURCES: Record<string, UpdateSourceConfig> = {
  github: {
    id: "github",
    label: "GitHub",
    apiUrl: "https://api.github.com/repos/" + GITHUB_REPO + "/releases?per_page=10",
    headers: { Accept: "application/vnd.github+json" },
    fallbackUrl: "https://github.com/" + GITHUB_REPO + "/releases/latest",
  },
  codeberg: {
    id: "codeberg",
    label: "Codeberg",
    apiUrl: "https://codeberg.org/api/v1/repos/" + CODEBERG_REPO + "/releases?limit=10",
    headers: { Accept: "application/json" },
    fallbackUrl: "https://codeberg.org/" + CODEBERG_REPO + "/releases",
  },
};

export const DEFAULT_UPDATE_SOURCE = "github";

// Upstream default: auto-check is ON unless explicitly stored off
// (null/undefined storage = enabled; SettingsPage.jsx autoCheck init
// mirrors the App.jsx mount gate). Stored false/0/"0" respect the opt-out.
export function autoCheckEnabled(raw: unknown): boolean {
  if (raw === null || raw === undefined) return true;
  if (raw === "") return false;
  if (raw === false || raw === 0 || raw === "0") return false;
  return !!raw;
}

export type UpdateAssets = Partial<
  Record<"appimage" | "deb" | "exe" | "pacman" | "dmg" | "rpm", string>
>;

export interface UpdateInfo {
  source: string;
  sourceLabel: string;
  latest: string;
  current: string;
  url: string;
  changelog: string;
  assets: UpdateAssets;
  hasUpdate: boolean;
  usedFallback?: boolean;
  fallbackFrom?: string;
  // "unavailable" = this channel publishes no releases yet (404/empty) —
  // distinct from up-to-date; UI shows an honest empty state.
  status: "ok" | "unavailable";
  unavailableReason?: string;
}

export class UnavailableError extends Error {
  readonly currentVersion: string;
  constructor(message: string, currentVersion: string) {
    super(message);
    this.name = "UnavailableError";
    this.currentVersion = currentVersion;
  }
}

export function normaliseVersion(v: string): number[] {
  const parts = String(v).replace(/^v/i, "").split(".");
  while (parts.length < 3) parts.push("0");
  return parts.slice(0, 3).map(Number);
}

export function semverGt(a: number[], b: number[]): boolean {
  for (let i = 0; i < 3; i++) {
    if (a[i] > b[i]) return true;
    if (a[i] < b[i]) return false;
  }
  return false;
}

interface ReleaseLike {
  tag_name?: string;
  html_url?: string;
  body?: string;
  prerelease?: boolean;
  draft?: boolean;
  assets?: Array<{
    name?: string;
    browser_download_url?: string;
    download_url?: string;
  }>;
}

export async function checkForUpdates(source: string = DEFAULT_UPDATE_SOURCE): Promise<UpdateInfo> {
  const cfg = UPDATE_SOURCES[source];
  if (!cfg) throw new Error("Unknown update source: " + source);
  let currentVersion = "0.0.0";
  try {
    currentVersion = await getAppVersion();
  } catch {
    currentVersion = "0.0.0";
  }
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 8000);
  let res: Response;
  try {
    res = await fetch(cfg.apiUrl, { headers: cfg.headers, signal: controller.signal });
  } finally {
    clearTimeout(timer);
  }
  if (!res.ok) {
    // Only 404 means "no releases published yet" (unavailable channels are
    // an expected empty state, not a reachability failure). Every other
    // non-ok status is a real error the caller maps to couldNotReach.
    if (res.status === 404) {
      throw new UnavailableError(
        "No releases published yet for this build channel.",
        currentVersion,
      );
    }
    throw new Error(cfg.label + " API error " + res.status);
  }
  const releases: unknown = await res.json();
  const data: ReleaseLike | null = Array.isArray(releases)
    ? ((releases as ReleaseLike[]).find((r) => !r.prerelease && !r.draft) ?? null)
    : null;
  if (!data) {
    throw new UnavailableError(
      "No releases published yet for this build channel.",
      currentVersion,
    );
  }
  const latestRaw = (data.tag_name || "").replace(/^v/i, "");
  const latestParts = normaliseVersion(latestRaw);
  const currentParts = normaliseVersion(currentVersion);
  const url = data.html_url || cfg.fallbackUrl;
  const assets: UpdateAssets = {};
  for (const asset of data.assets || []) {
    const name = (asset.name || "").toLowerCase();
    // GitHub assets carry browser_download_url; Codeberg/Forgejo assets
    // may carry download_url instead. Tolerate either field name.
    const downloadUrl = asset.browser_download_url ?? asset.download_url;
    if (!downloadUrl) continue;
    if (name.endsWith(".appimage")) assets.appimage = downloadUrl;
    else if (name.endsWith(".deb")) assets.deb = downloadUrl;
    else if (name.endsWith(".exe")) assets.exe = downloadUrl;
    else if (name.endsWith(".pacman")) assets.pacman = downloadUrl;
    else if (name.endsWith(".dmg")) assets.dmg = downloadUrl;
    else if (name.endsWith(".rpm")) assets.rpm = downloadUrl;
  }
  return {
    source: cfg.id,
    sourceLabel: cfg.label,
    latest: latestRaw || currentVersion,
    current: currentVersion,
    url,
    changelog: data.body || "",
    assets,
    hasUpdate: latestRaw !== "" && semverGt(latestParts, currentParts),
    status: "ok",
  };
}

export async function checkForUpdatesWithFallback(
  source: string = DEFAULT_UPDATE_SOURCE,
): Promise<UpdateInfo> {
  const cfg = UPDATE_SOURCES[source];
  try {
    const result = await checkForUpdates(source);
    return { ...result, usedFallback: false };
  } catch (primaryErr) {
    // Sequential-source semantics (upstream checkForUpdatesWithFallback):
    // ANY primary failure (404-unavailable, other HTTP error, or a fetch
    // rejection) falls through to the next source before giving up.
    const fallbacks = Object.keys(UPDATE_SOURCES).filter((s) => s !== source);
    const primaryUnavailable =
      primaryErr instanceof UnavailableError ? primaryErr : null;
    let allUnavailable = primaryUnavailable !== null;
    for (const fallback of fallbacks) {
      try {
        const result = await checkForUpdates(fallback);
        return { ...result, usedFallback: true, fallbackFrom: source };
      } catch (fallbackErr) {
        if (!(fallbackErr instanceof UnavailableError)) allUnavailable = false;
        // continue to next fallback
      }
    }
    if (allUnavailable && primaryUnavailable) {
      // Every channel unavailable (e.g. repo has no releases yet): return an
      // honest unavailable result instead of throwing (shell auto-check
      // treats this as silent no-op; manual check shows the empty state).
      return {
        source: cfg?.id ?? source,
        sourceLabel: cfg?.label ?? source,
        latest: primaryUnavailable.currentVersion,
        current: primaryUnavailable.currentVersion,
        url: cfg?.fallbackUrl ?? "",
        changelog: "",
        assets: {},
        hasUpdate: false,
        usedFallback: fallbacks.length > 0,
        fallbackFrom: source,
        status: "unavailable",
        unavailableReason: primaryUnavailable.message,
      };
    }
    // At least one non-unavailable failure (network/HTTP): propagate the
    // primary error (upstream rethrows primaryErr) so callers show the
    // couldNotReach state instead of a false "no releases" empty state.
    throw primaryErr;
  }
}
