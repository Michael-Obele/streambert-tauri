// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  buildBackupEnvelope,
  collectBackupData,
  filterBackupData,
  restoreBackupData,
  type BackupStorageLike,
} from "./backup";

function fakeStorage(initial: Record<string, string> = {}): BackupStorageLike & { data: Map<string, string> } {
  const data = new Map(Object.entries(initial));
  return {
    data,
    getItem(key: string) { return data.get(key) ?? null; },
    setItem(key: string, value: string) { data.set(key, value); },
  };
}

test("collectBackupData: known keys only, null/corrupt omitted (upstream tolerance)", () => {
  const s = fakeStorage({
    streambert_saved: JSON.stringify({ movie_1: { id: 1 } }),
    streambert_progress: "{broken",
    streambert_unknownKey: JSON.stringify("nope"),
  });
  expect(collectBackupData(s)).toEqual({ saved: { movie_1: { id: 1 } } });
});

test("filterBackupData: known non-null keys only, unknown/null dropped", () => {
  expect(filterBackupData({ saved: { a: 1 }, evil: "x", history: null })).toEqual({ saved: { a: 1 } });
  expect(filterBackupData(null)).toEqual({});
  expect(filterBackupData("nope")).toEqual({});
  expect(filterBackupData([1, 2])).toEqual({});
});

test("restoreBackupData: writes known keys, rejects non-objects", () => {
  const s = fakeStorage();
  const written = restoreBackupData({ saved: { movie_1: {} }, hacker: "x", history: null }, s);
  expect(written).toEqual({ applied: ["saved"], errors: [] });
  expect(s.data.get("streambert_saved")).toBe(JSON.stringify({ movie_1: {} }));
  expect(s.data.has("streambert_hacker")).toBe(false);
  expect(() => restoreBackupData(null, s)).toThrow("Invalid backup data");
});

test("restoreBackupData: setItem failures are collected per key", () => {
  const failing: BackupStorageLike = {
    getItem: () => null,
    setItem(key: string) {
      if (key === "streambert_history") throw new Error("denied");
    },
  };
  const res = restoreBackupData({ saved: { a: 1 }, history: [], progress: { x: 1 } }, failing);
  expect(res.applied).toEqual(["saved", "progress"]);
  expect(res.errors).toEqual(["history"]);
});

test("buildBackupEnvelope: upstream versioned shape", () => {
  expect(buildBackupEnvelope({ saved: {} }, "2026-01-01T00:00:00.000Z")).toEqual({
    version: 1,
    exportedAt: "2026-01-01T00:00:00.000Z",
    data: { saved: {} },
  });
});
