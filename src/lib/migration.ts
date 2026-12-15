// Pure mapping helpers for the legacy Electron data migration prompt
// (Task 22). Shapes mirror src-tauri/src/commands/storage.rs exactly:
// LegacyDataCheck / LegacyImportResult serialize camelCase and carry
// booleans + counts ONLY (never file contents or secret values). The
// check reports blockStats.json presence (is_file only, no contents
// read) so a blockStats-only legacy profile still triggers the prompt;
// import copies that file when present.

export interface LegacyDataCheck {
  downloadsFound: boolean;
  secureStoreFound: boolean;
  blockstatsFound: boolean;
  downloadsCount: number;
}

export interface LegacyImportResult {
  importedDownloads: number;
  skippedDownloads: number;
  secretsImported: number;
  needsManualToken: boolean;
}

export function hasLegacyData(check: LegacyDataCheck | null | undefined): boolean {
  if (!check) return false;
  return (
    check.downloadsFound === true ||
    check.downloadsCount > 0 ||
    check.secureStoreFound === true ||
    check.blockstatsFound === true
  );
}

function countOf(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : 0;
}

/** Coerce an import result to display counts (missing/invalid -> 0/false). */
export function summarizeImportResult(
  result: LegacyImportResult | null | undefined,
): LegacyImportResult {
  const rec = (result ?? {}) as Partial<LegacyImportResult>;
  return {
    importedDownloads: countOf(rec.importedDownloads),
    skippedDownloads: countOf(rec.skippedDownloads),
    secretsImported: countOf(rec.secretsImported),
    needsManualToken: rec.needsManualToken === true,
  };
}
