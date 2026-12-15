// Backup export/import helpers ported from upstream src/utils/backup.js:
// BACKUP_KEYS is the single source of truth for included keys; collect
// omits null/unparseable values, restore writes known non-null keys only.

export interface BackupStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

const PREFIX = "streambert_";

export const BACKUP_KEYS = [
  "saved",
  "savedOrder",
  "history",
  "progress",
  "watched",
  "homeRowOrder",
  "homeRowVisible",
  "homeViewMode",
  "startPage",
  "playerSource",
  "hianimeDubMode",
  "introSkipMode",
  "ageLimit",
  "ratingCountry",
  "watchedThreshold",
  "autoplayNextEnabled",
  "autoplayNextDuration",
  "autoplayNextLayout",
  "subtitleDownload",
  "subtitleLang",
  "downloadPath",
  "downloaderFolder",
  "invidiousBase",
  "autoCheckUpdates",
  "searchHistory",
  "accentColor",
  "fontSize",
  "compactMode",
  "reduceAnimations",
  "librarySort",
  "historyEnabled",
  "tmdbLang",
  "notifyDownloadComplete",
  "notifyNewEpisode",
  "episodeReleaseCache",
] as const;

export const BACKUP_KEY_SET: ReadonlySet<string> = new Set(BACKUP_KEYS);

export interface BackupEnvelope {
  version: 1;
  exportedAt: string;
  data: Record<string, unknown>;
}

function defaultStorage(): BackupStorageLike {
  const storage = (globalThis as { localStorage?: BackupStorageLike }).localStorage;
  if (!storage) {
    throw new Error("localStorage is not available; pass a StorageLike explicitly");
  }
  return storage;
}

export function collectBackupData(
  storage: BackupStorageLike = defaultStorage(),
): Record<string, unknown> {
  const data: Record<string, unknown> = {};
  for (const key of BACKUP_KEYS) {
    try {
      const raw = storage.getItem(PREFIX + key);
      if (raw !== null) data[key] = JSON.parse(raw) as unknown;
    } catch {
      // skip unparseable entries (upstream tolerance)
    }
  }
  return data;
}

// Pure import filter: keep only known keys with non-null values.
export function filterBackupData(data: unknown): Record<string, unknown> {
  if (data === null || typeof data !== "object" || Array.isArray(data)) return {};
  const out: Record<string, unknown> = {};
  for (const key of BACKUP_KEYS) {
    const value = (data as Record<string, unknown>)[key];
    if (value !== undefined && value !== null) out[key] = value;
  }
  return out;
}

export interface RestoreResult {
  applied: string[];
  errors: string[];
}

export function restoreBackupData(
  data: unknown,
  storage: BackupStorageLike = defaultStorage(),
): RestoreResult {
  if (data === null || typeof data !== "object" || Array.isArray(data)) {
    throw new Error("Invalid backup data");
  }
  const filtered = filterBackupData(data);
  const applied: string[] = [];
  const errors: string[] = [];
  for (const [key, value] of Object.entries(filtered)) {
    try {
      storage.setItem(PREFIX + key, JSON.stringify(value));
      applied.push(key);
    } catch {
      errors.push(key);
    }
  }
  return { applied, errors };
}

export function buildBackupEnvelope(
  data: Record<string, unknown>,
  exportedAt: string = new Date().toISOString(),
): BackupEnvelope {
  return { version: 1, exportedAt, data };
}
