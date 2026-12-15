// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  hasLegacyData,
  summarizeImportResult,
  type LegacyDataCheck,
  type LegacyImportResult,
} from "./migration";

function check(partial: Partial<LegacyDataCheck>): LegacyDataCheck {
  return { downloadsFound: false, secureStoreFound: false, blockstatsFound: false, downloadsCount: 0, ...partial };
}

test("hasLegacyData: nothing found -> false (prompt never shows)", () => {
  expect(hasLegacyData(check({}))).toBe(false);
  expect(hasLegacyData(null)).toBe(false);
  expect(hasLegacyData(undefined)).toBe(false);
});

test("hasLegacyData: any one signal shows the prompt", () => {
  expect(hasLegacyData(check({ downloadsFound: true }))).toBe(true);
  expect(hasLegacyData(check({ downloadsCount: 3 }))).toBe(true);
  expect(hasLegacyData(check({ secureStoreFound: true }))).toBe(true);
});

test("hasLegacyData: blockstats-only check -> true", () => {
  expect(hasLegacyData(check({ blockstatsFound: true }))).toBe(true);
});

test("hasLegacyData: missing blockstatsFound (old/stubbed payload) -> false-safe", () => {
  // Payloads from before blockstatsFound existed omit the field; the
  // === true guard must coerce it to false instead of throwing/prompting.
  const legacy = {
    downloadsFound: false,
    secureStoreFound: false,
    downloadsCount: 0,
  } as LegacyDataCheck;
  expect(hasLegacyData(legacy)).toBe(false);
  expect(hasLegacyData({ ...legacy, downloadsFound: true })).toBe(true);
});

test("summarizeImportResult: partial-object cast coerces missing fields safely", () => {
  expect(summarizeImportResult({ importedDownloads: 2 } as LegacyImportResult)).toEqual({
    importedDownloads: 2,
    skippedDownloads: 0,
    secretsImported: 0,
    needsManualToken: false,
  });
  expect(summarizeImportResult({ needsManualToken: true } as LegacyImportResult)).toEqual({
    importedDownloads: 0,
    skippedDownloads: 0,
    secretsImported: 0,
    needsManualToken: true,
  });
});

test("summarizeImportResult: maps the Rust counts through unchanged", () => {
  expect(
    summarizeImportResult({
      importedDownloads: 4,
      skippedDownloads: 1,
      secretsImported: 2,
      needsManualToken: true,
    }),
  ).toEqual({
    importedDownloads: 4,
    skippedDownloads: 1,
    secretsImported: 2,
    needsManualToken: true,
  });
});

test("summarizeImportResult: null/missing/invalid counts coerce to 0/false", () => {
  const zero = {
    importedDownloads: 0,
    skippedDownloads: 0,
    secretsImported: 0,
    needsManualToken: false,
  };
  expect(summarizeImportResult(null)).toEqual(zero);
  expect(summarizeImportResult(undefined)).toEqual(zero);
  expect(
    summarizeImportResult({
      importedDownloads: -2,
      skippedDownloads: Number.NaN,
      // @ts-expect-error deliberate invalid shape for the coercion guard
      secretsImported: "many",
      needsManualToken: false,
    }),
  ).toEqual(zero);
});
