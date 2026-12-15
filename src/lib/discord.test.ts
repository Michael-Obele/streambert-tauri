// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  buildClearActivity,
  buildIdleActivity,
  buildWatchingActivity,
  normalizeDiscordSettings,
} from "./discord";

test("normalizeDiscordSettings: upstream defaults (enabled truthy, show* on unless false)", () => {
  expect(normalizeDiscordSettings({})).toEqual({
    enabled: false, showCover: true, showTimestamp: true, showButton: true,
  });
  expect(normalizeDiscordSettings({ enabled: 1, showCover: false, showTimestamp: 0, showButton: null })).toEqual({
    enabled: true, showCover: false, showTimestamp: true, showButton: true,
  });
});

test("buildWatchingActivity: full payload with cover, timestamp, button", () => {
  const settings = { enabled: true, showCover: true, showTimestamp: true, showButton: true };
  const activity = buildWatchingActivity(
    { title: "Frieren", subtitle: "S1 E5", posterUrl: "https://img/p.jpg", startedAt: 12345 },
    settings,
  );
  expect(activity).toMatchObject({
    type: 3,
    details: "Frieren",
    state: "S1 E5",
    assets: { large_image: "https://img/p.jpg", large_text: "Frieren" },
    timestamps: { start: 12345 },
  });
  expect(activity?.buttons).toEqual([
    { label: "Watch media for free", url: "https://github.com/truelockmc/streambert" },
  ]);
});

test("buildWatchingActivity: cover/button off and disabled states", () => {
  const noCover = { enabled: true, showCover: false, showTimestamp: false, showButton: false };
  const activity = buildWatchingActivity({ title: "X", posterUrl: "https://img/p.jpg" }, noCover);
  expect(String((activity?.assets as Record<string, unknown>)?.large_image)).toContain("icon.png");
  expect(activity?.timestamps).toBeUndefined();
  expect(activity?.buttons).toBeUndefined();
  expect(buildWatchingActivity({ title: "X" }, { ...noCover, enabled: false })).toBeNull();
  const fallback = buildWatchingActivity({}, { enabled: true, showCover: true, showTimestamp: true, showButton: true });
  expect(fallback?.details).toBe("Streambert");
  expect(fallback?.state).toBe("Streambert");
});

test("buildWatchingActivity: title/subtitle truncated to 128 chars (upstream slice)", () => {
  const long = "x".repeat(200);
  const activity = buildWatchingActivity(
    { title: long, subtitle: long },
    { enabled: true, showCover: true, showTimestamp: true, showButton: true },
  );
  expect((activity?.details as string).length).toBe(128);
  expect((activity?.state as string).length).toBe(128);
});

test("buildIdleActivity + clear: upstream shapes", () => {
  const on = { enabled: true, showCover: true, showTimestamp: true, showButton: true };
  const idle = buildIdleActivity(on);
  expect(idle?.details).toBe("Idling");
  expect(idle?.buttons).toHaveLength(1);
  expect(buildIdleActivity({ ...on, enabled: false })).toBeNull();
  expect(buildIdleActivity({ ...on, showButton: false })?.buttons).toBeUndefined();
  expect(buildClearActivity()).toBeNull();
});
test("sendCurrentDiscordActivity: re-pushes cached watching with fresh prefs", async () => {
  const { cacheWatchingActivity, sendCurrentDiscordActivity, cacheIdleActivity } = await import("./discord");
  const on = { enabled: true, showCover: true, showTimestamp: true, showButton: true };
  cacheWatchingActivity({ title: "Frieren", subtitle: "S1 E5", posterUrl: "https://img/p.jpg", startedAt: 999 }, on);
  const sent: Array<Record<string, unknown>> = [];
  const off = { enabled: true, showCover: false, showTimestamp: false, showButton: false };
  const resent = sendCurrentDiscordActivity(off, (a) => sent.push(a));
  expect(sent).toHaveLength(1);
  expect(resent?.details).toBe("Frieren");
  expect(resent?.buttons).toBeUndefined();
  expect(String((resent?.assets as Record<string, unknown>)?.large_image)).toContain("icon.png");
  cacheIdleActivity(on);
  const idleSent: Array<Record<string, unknown>> = [];
  sendCurrentDiscordActivity(on, (a) => idleSent.push(a));
  expect(idleSent[0]?.details).toBe("Idling");
});
