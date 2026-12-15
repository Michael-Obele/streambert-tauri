// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  UPDATE_SOURCES,
  UnavailableError,
  autoCheckEnabled,
  checkForUpdates,
  checkForUpdatesWithFallback,
  normaliseVersion,
  semverGt,
} from "./updates";

test("autoCheckEnabled: null/undefined default ON (upstream default true)", () => {
  expect(autoCheckEnabled(null)).toBe(true);
  expect(autoCheckEnabled(undefined)).toBe(true);
  expect(autoCheckEnabled(1)).toBe(true);
  expect(autoCheckEnabled(true)).toBe(true);
});

test("autoCheckEnabled: explicit opt-outs and stored string forms", () => {
  expect(autoCheckEnabled(false)).toBe(false);
  expect(autoCheckEnabled(0)).toBe(false);
  expect(autoCheckEnabled("0")).toBe(false);
  expect(autoCheckEnabled("")).toBe(false);
  // Upstream gate is JS truthiness: non-empty strings (even "false") are truthy.
  expect(autoCheckEnabled("false")).toBe(true);
  expect(autoCheckEnabled("true")).toBe(true);
});

test("normaliseVersion/semverGt: upstream padding and strict-greater compare", () => {
  expect(normaliseVersion("v1.2")).toEqual([1, 2, 0]);
  expect(normaliseVersion("2")).toEqual([2, 0, 0]);
  expect(normaliseVersion("1.2.3")).toEqual([1, 2, 3]);
  expect(semverGt([1, 3, 0], [1, 2, 9])).toBe(true);
  expect(semverGt([1, 2, 3], [1, 2, 3])).toBe(false);
  expect(semverGt([1, 2, 3], [1, 2, 4])).toBe(false);
});

test("own-channel slugs: source URLs use Michael-Obele/streambert-tauri only", () => {
  for (const cfg of Object.values(UPDATE_SOURCES)) {
    expect(cfg.apiUrl).toContain("Michael-Obele/streambert-tauri");
    expect(cfg.apiUrl).not.toContain("truelockmc");
    expect(cfg.fallbackUrl).toContain("Michael-Obele/streambert-tauri");
    expect(cfg.fallbackUrl).not.toContain("truelockmc");
  }
});

test("unavailable on 404 from both sources: status unavailable, no throw", async () => {
  const originalFetch = globalThis.fetch;
  const urls: string[] = [];
  globalThis.fetch = (async (url: string) => {
    urls.push(String(url));
    return { ok: false, status: 404, json: async () => ({}) } as Response;
  }) as typeof fetch;
  try {
    const info = await checkForUpdatesWithFallback("github");
    expect(info.status).toBe("unavailable");
    expect(info.hasUpdate).toBe(false);
    expect(info.unavailableReason).toContain("No releases published");
    expect(urls.some((u) => u.includes("api.github.com/repos/Michael-Obele/streambert-tauri"))).toBe(true);
    expect(urls.some((u) => u.includes("codeberg.org/api/v1/repos/Michael-Obele/streambert-tauri"))).toBe(true);
    expect(urls.join(" ")).not.toContain("truelockmc");
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("unavailable on empty release list (no stable releases)", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () =>
    ({ ok: true, status: 200, json: async () => [] }) as Response) as typeof fetch;
  try {
    const info = await checkForUpdatesWithFallback("codeberg");
    expect(info.status).toBe("unavailable");
    expect(info.hasUpdate).toBe(false);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

const RELEASE_020 = [
  {
    tag_name: "v0.2.0",
    html_url:
      "https://github.com/Michael-Obele/streambert-tauri/releases/tag/v0.2.0",
    body: "Own-channel notes",
    prerelease: false,
    draft: false,
    assets: [
      {
        name: "streambert-tauri_0.2.0_amd64.deb",
        browser_download_url:
          "https://github.com/Michael-Obele/streambert-tauri/releases/download/v0.2.0/app.deb",
      },
      {
        name: "streambert-tauri-0.2.0.x86_64.rpm",
        browser_download_url:
          "https://github.com/Michael-Obele/streambert-tauri/releases/download/v0.2.0/app.rpm",
      },
    ],
  },
];

test("success parse: version + html_url from release, rpm asset selected", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () =>
    ({ ok: true, status: 200, json: async () => RELEASE_020 }) as Response) as typeof fetch;
  try {
    const info = await checkForUpdates("github");
    expect(info.status).toBe("ok");
    expect(info.latest).toBe("0.2.0");
    expect(info.url).toBe(
      "https://github.com/Michael-Obele/streambert-tauri/releases/tag/v0.2.0",
    );
    expect(info.hasUpdate).toBe(true);
    expect(info.assets.rpm).toContain("app.rpm");
    expect(info.assets.deb).toContain("app.deb");
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("codeberg assets: download_url fallback when browser_download_url missing", async () => {
  const originalFetch = globalThis.fetch;
  const codebergRelease = [
    {
      tag_name: "v0.3.0",
      html_url:
        "https://codeberg.org/Michael-Obele/streambert-tauri/releases/tag/v0.3.0",
      body: "Codeberg-shaped payload",
      prerelease: false,
      draft: false,
      assets: [
        {
          name: "streambert-tauri_0.3.0_amd64.deb",
          // No browser_download_url: Forgejo/Gitea asset shape. The URL is
          // uuid-only; the filename travels in the asset name above.
          download_url:
            "https://codeberg.org/attachments/deadbeef",
        },
        {
          name: "streambert-tauri_0.3.0_universal.dmg",
          download_url:
            "https://codeberg.org/attachments/cafef00d",
        },
      ],
    },
  ];
  globalThis.fetch = (async () =>
    ({ ok: true, status: 200, json: async () => codebergRelease }) as Response) as typeof fetch;
  try {
    const info = await checkForUpdates("codeberg");
    expect(info.status).toBe("ok");
    expect(info.source).toBe("codeberg");
    expect(info.latest).toBe("0.3.0");
    expect(info.assets.deb).toBe(
      "https://codeberg.org/attachments/deadbeef",
    );
    expect(info.assets.dmg).toBe(
      "https://codeberg.org/attachments/cafef00d",
    );
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("HTTP mapping: only 404 is UnavailableError; 500 throws a plain error", async () => {
  const originalFetch = globalThis.fetch;
  try {
    globalThis.fetch = (async () =>
      ({ ok: false, status: 404, json: async () => ({}) }) as Response) as typeof fetch;
    await expect(checkForUpdates("github")).rejects.toBeInstanceOf(UnavailableError);

    globalThis.fetch = (async () =>
      ({ ok: false, status: 500, json: async () => ({}) }) as Response) as typeof fetch;
    const err = await checkForUpdates("github").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(Error);
    expect(err).not.toBeInstanceOf(UnavailableError);
    expect((err as Error).message).toContain("500");
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("fallback source succeeds after primary 404", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: string) => {
    if (String(url).includes("api.github.com"))
      return { ok: false, status: 404, json: async () => ({}) } as Response;
    return { ok: true, status: 200, json: async () => RELEASE_020 } as Response;
  }) as typeof fetch;
  try {
    const info = await checkForUpdatesWithFallback("github");
    expect(info.status).toBe("ok");
    expect(info.source).toBe("codeberg");
    expect(info.usedFallback).toBe(true);
    expect(info.fallbackFrom).toBe("github");
    expect(info.latest).toBe("0.2.0");
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("fallback source succeeds after primary network rejection", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async (url: string) => {
    if (String(url).includes("api.github.com")) throw new TypeError("fetch failed");
    return { ok: true, status: 200, json: async () => RELEASE_020 } as Response;
  }) as typeof fetch;
  try {
    const info = await checkForUpdatesWithFallback("github");
    expect(info.status).toBe("ok");
    expect(info.source).toBe("codeberg");
    expect(info.usedFallback).toBe(true);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("network rejection from both sources propagates (rejects)", async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = (async () => {
    throw new TypeError("fetch failed");
  }) as typeof fetch;
  try {
    await expect(checkForUpdatesWithFallback("github")).rejects.toThrow("fetch failed");
  } finally {
    globalThis.fetch = originalFetch;
  }
});
