<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { Input } from "$lib/components/ui/input/index.js";
  import {
    onConfirmClose,
    respondClose,
    secureGet,
    secureSet,
    getScheduledBackupSettings,
    setScheduledBackupSettings,
    writeBackupFile,
    onScheduledBackupRequested,
    discordRpcSetEnabled,
    discordRpcUpdateActivity,
    ensureNotificationPermission,
    showAppNotification,
    onDownloadProgress,
    getDownloads,
    setGamepadEnabled,
    searchSubtitles,
    downloadSubtitlesForFile,
    type DownloadEntry,
    type DownloadProgressPayload,
    type LegacyImportResult,
  } from "$lib/api";
  import SettingsPage from "$lib/pages/SettingsPage.svelte";
  import UpdateModal from "$lib/components/UpdateModal.svelte";
  import { getSavedMap } from "$lib/library";
  import { collectBackupData, buildBackupEnvelope } from "$lib/backup";
  import { normalizeDiscordSettings, cacheIdleActivity } from "$lib/discord";
  import { autoCheckEnabled, checkForUpdatesWithFallback, type UpdateInfo } from "$lib/updates";
  import {
    appearanceState,
    applyAppearance,
    fontZoom,
    loadAppearanceState,
    tmdbLangState,
  } from "$lib/settingsState.svelte";
  import CloseConfirmModal from "$lib/components/CloseConfirmModal.svelte";
  import MigrationPrompt from "$lib/components/MigrationPrompt.svelte";
  import DownloadsPage from "$lib/pages/DownloadsPage.svelte";
  import LibraryPage from "$lib/pages/LibraryPage.svelte";
  import { getContinueWatching, type ContinueItem } from "$lib/library";
  import {
    fetchRatedItems,
    getAgeLimitSetting,
    getRatingCountry,
    itemRestrictedFor,
    normalizeHomeRowOrder,
    resolveHomeVisibility,
    type SelectedCert,
  } from "$lib/ratings";
  import MoviePage from "$lib/pages/MoviePage.svelte";
  import { playerState } from "$lib/playerState.svelte";
  import { initGamepadNav, readStoredGamepadEnabled } from "$lib/gamepad.svelte";
  import TVPage from "$lib/pages/TVPage.svelte";
  import { clearTmdbCache, imgUrl, tmdbFetch, TmdbError } from "$lib/tmdb";
  import {
    localeState,
    setLocale,
    SUPPORTED_LOCALES,
    t,
    type LocaleCode,
  } from "$lib/i18n";

  type TmdbItem = {
    id: number;
    title?: string;
    name?: string;
    poster_path?: string | null;
  };
  type TmdbListResponse = { results?: TmdbItem[] };
  type HomeStatus = "loading" | "ready" | "auth-error" | "unreachable" | "error";
  type NavId = "home" | "library" | "downloads" | "settings";

  let view = $state<"boot" | "setup" | "home">("boot");
  let token = $state<string | null>(null);
  let tokenInput = $state("");
  let fieldError = $state<string | null>(null);
  let saving = $state(false);

  function sgetRaw(key: string): unknown {
    try {
      const raw = localStorage.getItem("streambert_" + key);
      return raw ? (JSON.parse(raw) as unknown) : null;
    } catch {
      return null;
    }
  }
  function initialNav(): NavId {
    const sp = sgetRaw("startPage");
    if (sp === "downloads") return "downloads";
    if (sp === "history") return "library";
    return "home";
  }
  let activeNav = $state<NavId>(initialNav());
  let updateInfo = $state<UpdateInfo | null>(null);
  let showUpdateModal = $state(false);

  function readDiscordSettings() {
    return normalizeDiscordSettings({
      enabled: sgetRaw("discordRpcEnabled"),
      showCover: sgetRaw("discordRpcShowCover"),
      showTimestamp: sgetRaw("discordRpcShowTimestamp"),
      showButton: sgetRaw("discordRpcShowButton"),
    });
  }

  function sendIdleDiscord() {
    const activity = cacheIdleActivity(readDiscordSettings());
    if (activity) void discordRpcUpdateActivity(activity).catch(() => {});
  }
  let homeStatus = $state<HomeStatus>("loading");
  let movies = $state<TmdbItem[]>([]);
  let tv = $state<TmdbItem[]>([]);
  let ratingsMap = $state<Record<string, SelectedCert>>({});
  let ageLimitVal = $state<number | null>(getAgeLimitSetting(sgetRaw("ageLimit")));
  let topMovies = $state<TmdbItem[]>([]);
  let topTv = $state<TmdbItem[]>([]);
  const recommendedItems = $derived(
    topMovies.filter((item) => !itemRestrictedFor(ratingsMap, "movie", item.id, ageLimitVal)),
  );
  let continueItems = $state<ContinueItem[]>([]);

  let homeOrder = $state<string[]>(["continue", "recommended", "trendingMovies", "trendingTV", "topRated"]);
  let homeVisible = $state<Record<string, boolean>>({});
  let homeViewModeState = $state("carousel");

  function rowOrderIndex(id: string): number {
    const i = homeOrder.indexOf(id);
    return i >= 0 ? i : 99;
  }

  function refreshContinue() {
    try {
      continueItems = getContinueWatching();
    } catch {
      continueItems = [];
    }
    try {
      const known = ["continue", "recommended", "trendingMovies", "trendingTV", "topRated"];
      homeOrder = normalizeHomeRowOrder(sgetRaw("homeRowOrder"), known, known);
      homeVisible = resolveHomeVisibility(sgetRaw("homeRowVisible"), known);
      homeViewModeState = sgetRaw("homeViewMode") === "list" ? "list" : "carousel";
      ageLimitVal = getAgeLimitSetting(sgetRaw("ageLimit"));
      const countryNow = getRatingCountry(sgetRaw("ratingCountry"));
      if (lastCountryUsed !== null && countryNow !== lastCountryUsed && token) {
        void loadHomeRatings(token, loadGeneration);
      }
    } catch {}
  }
  // Incremented per load/replace/unmount; only the latest generation writes state.
  let loadGeneration = 0;
  let homeHeading = $state<HTMLHeadingElement | null>(null);
  function captureHeading(node: HTMLHeadingElement) {
    homeHeading = node;
    return () => {
      if (homeHeading === node) homeHeading = null;
    };
  }

  let detail = $state<{ type: "movie" | "tv"; id: number } | null>(null);

  let detailReturnView: "home" | "library" = "home";

  function openDetail(type: "movie" | "tv", id: number, from: "home" | "library" = "home") {
    detail = { type, id };
    detailReturnView = from;
  }

  function closeDetail() {
    detail = null;
    refreshContinue();
    sendIdleDiscord();
    if (detailReturnView === "library") {
      void tick().then(() => document.getElementById("library-heading")?.focus());
    } else {
      void tick().then(() => homeHeading?.focus());
    }
  }

  function handleNav(itemId: NavId) {
    activeNav = itemId;
    detail = null;
    sendIdleDiscord();
    if (itemId === "home") {
      void tick().then(() => refreshContinue());
      focusHomeHeading();
    } else if (itemId === "settings") {
      showUpdateModal = false;
      updateInfo = null;
      void tick().then(() => document.getElementById("settings-heading")?.focus());
    }
  }

  function navigateToDownloads() {
    sendIdleDiscord();
    activeNav = "downloads";
    detail = null;
    void tick().then(() => document.getElementById("downloads-heading")?.focus());
  }

  // Legacy migration (Task 22): the prompt mounts once at the shell root
  // and reports back here. Refresh via the existing downloads-changed
  // event (DownloadsPage reloads on it / on mount); if Setup was waiting
  // on a token the import may have just provided, re-read it the same way
  // the boot path does.
  function handleMigrationImported(result: LegacyImportResult) {
    window.dispatchEvent(new CustomEvent("streambert-downloads-changed"));
    if (view !== "setup" || result.needsManualToken) return;
    void (async () => {
      try {
        const saved = await secureGet("tmdbToken");
        if (saved && saved.trim()) enterHome(saved.trim());
      } catch {}
    })();
  }

  // "Re-enter your token" after a migration that could not import it:
  // the Setup form when still in setup, otherwise the Settings token
  // field (SettingsPage mounts fresh and re-reads token status).
  function openSettingsForMigrationToken() {
    if (view !== "home") {
      focusSetupInput();
      return;
    }
    handleNav("settings");
    void tick().then(() => {
      void tick().then(() => {
        const target =
          document.getElementById("settings-token") ??
          document.getElementById("settings-heading");
        target?.focus();
      });
    });
  }

  let closeConfirmCount = $state<number | null>(null);

  function handleCloseCancel() {
    closeConfirmCount = null;
    void respondClose(false).catch(() => {});
  }

  function handleCloseConfirm() {
    closeConfirmCount = null;
    void respondClose(true).catch(() => {});
  }

  function focusHomeHeading() {
    void tick().then(() => homeHeading?.focus());
  }

  const navItems: Array<{ id: NavId; labelKey: string }> = [
    { id: "home", labelKey: "sidebar.home" },
    { id: "library", labelKey: "sidebar.library" },
    { id: "downloads", labelKey: "sidebar.downloads" },
    { id: "settings", labelKey: "sidebar.settings" },
  ];

  let ratingsFlight: Promise<void> | null = null;
  let lastCountryUsed = $state<string | null>(null);

  function loadHomeRatings(apiKey: string, generation: number): Promise<void> {
    const run = async () => {
      const refs = [
        ...continueItems.map((i) => ({ mediaType: i.mediaType, id: i.id })),
        ...movies.map((i) => ({ mediaType: "movie" as const, id: i.id })),
        ...tv.map((i) => ({ mediaType: "tv" as const, id: i.id })),
        ...topMovies.map((i) => ({ mediaType: "movie" as const, id: i.id })),
        ...topTv.map((i) => ({ mediaType: "tv" as const, id: i.id })),
      ];
      if (refs.length === 0) return;
      const country = getRatingCountry(sgetRaw("ratingCountry"));
      const map = await fetchRatedItems(refs, apiKey, country);
      if (generation !== loadGeneration) return;
      ratingsMap = { ...ratingsMap, ...map };
      lastCountryUsed = country;
    };
    ratingsFlight = (ratingsFlight ?? Promise.resolve()).then(run, run);
    return ratingsFlight;
  }

  async function loadTopRated(apiKey: string, generation: number) {
    const [movieRes, tvRes] = await Promise.allSettled([
      tmdbFetch<TmdbListResponse>("/movie/top_rated?page=1", apiKey),
      tmdbFetch<TmdbListResponse>("/tv/top_rated?page=1", apiKey),
    ]);
    if (generation !== loadGeneration) return;
    if (movieRes.status === "fulfilled") topMovies = movieRes.value.results ?? [];
    if (tvRes.status === "fulfilled") topTv = tvRes.value.results ?? [];
    void loadHomeRatings(apiKey, generation);
  }

  async function fetchTrending(apiKey: string) {
    const generation = ++loadGeneration;
    refreshContinue();
    void loadTopRated(apiKey, generation);
    homeStatus = "loading";
    try {
      const [movieData, tvData] = await Promise.all([
        tmdbFetch<TmdbListResponse>("/trending/movie/week", apiKey),
        tmdbFetch<TmdbListResponse>("/trending/tv/week", apiKey),
      ]);
      if (generation !== loadGeneration) return;
      movies = movieData.results ?? [];
      tv = tvData.results ?? [];
      homeStatus = "ready";
      void loadHomeRatings(apiKey, generation);
    } catch (error) {
      if (generation !== loadGeneration) return;
      if (error instanceof TmdbError && error.code === "auth") {
        homeStatus = "auth-error";
      } else if (error instanceof TmdbError && error.code === "unreachable") {
        homeStatus = "unreachable";
      } else {
        homeStatus = "error";
      }
    }
  }

  function enterHome(apiKey: string) {
    token = apiKey;
    view = "home";
    void fetchTrending(apiKey);
  }

  async function handleSave(event: SubmitEvent) {
    event.preventDefault();
    const trimmed = tokenInput.trim();
    if (!trimmed) {
      fieldError = "Enter your TMDB Read Access Token.";
      return;
    }
    fieldError = null;
    saving = true;
    try {
      await secureSet("tmdbToken", trimmed);
      clearTmdbCache();
      tokenInput = "";
      enterHome(trimmed);
      void tick().then(() => homeHeading?.focus());
    } catch {
      fieldError = "Could not save the token. Check the keychain is available, then try again.";
    } finally {
      saving = false;
    }
  }

  function focusSetupInput() {
    void tick().then(() => document.getElementById("tmdb-token")?.focus());
  }

  function replaceToken() {
    loadGeneration++;
    detail = null;
    clearTmdbCache();
    token = null;
    tokenInput = "";
    fieldError = null;
    view = "setup";
    focusSetupInput();
  }

  let tmdbLangFirstRun = true;
  $effect(() => {
    void tmdbLangState.version;
    if (tmdbLangFirstRun) {
      tmdbLangFirstRun = false;
      return;
    }
    const currentToken = untrack(() => token);
    if (currentToken) void fetchTrending(currentToken);
  });

  function onLocaleChange(event: Event) {
    const select = event.currentTarget as HTMLSelectElement;
    setLocale(select.value as LocaleCode);
  }

  // Gamepad navigation (Task 24): B falls back to this when no overlay
  // dismisses (upstream App.jsx onBack = navigateBack stack-pop; here the
  // one-level stack is detail + detailReturnView, else hand back to Home).
  // START opens search upstream (setShowSearch true); this shell has no
  // search surface yet, so focus a search input if one ever mounts.
  function gamepadBack() {
    if (detail) {
      closeDetail();
      return;
    }
    if (activeNav !== "home") handleNav("home");
  }

  function gamepadOpenSearch() {
    const el = document.querySelector<HTMLInputElement>(
      'input[type="search"], input[data-gamepad-search]',
    );
    el?.focus();
    el?.select?.();
  }

  onMount(() => {
    const cleanup = initGamepadNav({
      onBack: gamepadBack,
      onOpenSearch: gamepadOpenSearch,
    });
    // Startup reconcile (micro-fix 2): push the localStorage-derived
    // value into the Rust appdata store once per launch, so pre-fix users
    // with controller OFF do not get in-player controls until their next
    // toggle. Done shell-side (not in gamepad.svelte.ts) to keep that
    // module free of the api/Tauri invoke surface (api.ts already imports
    // gamepad.ts normalizers). Runs once here, after singleton init and
    // before Settings is reachable, so it cannot fight a user toggle.
    void setGamepadEnabled(readStoredGamepadEnabled()).catch((err) =>
      console.warn("Gamepad: startup reconcile to Rust store failed", err),
    );
    return cleanup;
  });

  // Close-confirm listener mounted once at shell level (M3): the backend
  // intercepts window close while downloads run and emits confirm-close.
  onMount(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void onConfirmClose((payload) => {
      if (!disposed) closeConfirmCount = payload.count;
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  });

  onMount(() => {
    void (async () => {
      try {
        const saved = await secureGet("tmdbToken");
        if (saved && saved.trim()) {
          enterHome(saved.trim());
          void tick().then(() => homeHeading?.focus());
        } else {
          view = "setup";
          focusSetupInput();
        }
      } catch {
        view = "setup";
        focusSetupInput();
      }
    })();
    return () => {
      loadGeneration++;
    };
  });

  async function runScheduledBackup() {
    try {
      const settings = await getScheduledBackupSettings();
      if (!settings.enabled || !settings.path) return;
      const envelope = buildBackupEnvelope(collectBackupData());
      await writeBackupFile(settings.path, JSON.stringify(envelope, null, 2), settings.keepCount);
      await setScheduledBackupSettings({
        ...settings,
        lastRun: new Date().toISOString(),
      });
    } catch (err) {
      console.error("Scheduled backup failed", err);
    }
  }

  async function checkNewEpisodes() {
    try {
      const pref = sgetRaw("notifyNewEpisode");
      if (pref === false || pref === 0) return;
      const tokenValue = await secureGet("tmdbToken").catch(() => null);
      if (!tokenValue?.trim()) return;
      const cacheRaw = sgetRaw("episodeReleaseCache");
      const cache: Record<string, { lastKey?: string; checkedAt?: number }> =
        cacheRaw !== null && typeof cacheRaw === "object" && !Array.isArray(cacheRaw)
          ? (cacheRaw as Record<string, { lastKey?: string; checkedAt?: number }>)
          : {};
      const now = Date.now();
      const sevenDaysAgo = now - 7 * 24 * 60 * 60 * 1000;
      const changed: string[] = [];
      for (const entry of Object.values(getSavedMap())) {
        if (entry.media_type !== "tv") continue;
        const id = String(entry.id);
        const prev = cache[id];
        if (prev && prev.checkedAt && now - prev.checkedAt < 12 * 60 * 60 * 1000) continue;
        try {
          const data = await tmdbFetch<{
            last_episode_to_air?: { air_date?: string; episode_number?: number; season_number?: number } | null;
          }>("/tv/" + entry.id, tokenValue.trim());
          const last = data.last_episode_to_air ?? null;
          const lastKey = last
            ? String(last.season_number ?? "") + ":" + String(last.episode_number ?? "") + ":" + (last.air_date ?? "")
            : "";
          let within7 = false;
          if (last?.air_date) {
            const parts = last.air_date.split("-").map(Number);
            if (parts.length === 3 && parts.every((n) => Number.isFinite(n))) {
              const d = new Date(parts[0], parts[1] - 1, parts[2]);
              within7 = d.getTime() >= sevenDaysAgo;
            }
          }
          const isNew = !!prev?.lastKey && prev.lastKey !== lastKey && within7;
          if (isNew && last) changed.push(entry.title || id);
          cache[id] = { lastKey, checkedAt: now };
        } catch {}
      }
      try {
        localStorage.setItem("streambert_episodeReleaseCache", JSON.stringify(cache));
      } catch {}
      if (changed.length > 0 && (await ensureNotificationPermission())) {
        showAppNotification("New episode available", changed.join(", "));
      }
    } catch {}
  }

  onMount(() => {
    let disposed = false;
    loadAppearanceState(sgetRaw);
    applyAppearance();
    void discordRpcSetEnabled(readDiscordSettings().enabled).catch(() => {});
    sendIdleDiscord();
    let unlisten: (() => void) | null = null;
    void onScheduledBackupRequested(() => {
      if (!disposed) void runScheduledBackup();
    })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    // Download-completion side effects (sole owner, always mounted):
    // notifyDownloadComplete notification + subtitleDownload auto-attach.
    const prevStatusById = new Map<string, string>();
    const completionSeen = new Set<string>();
    let autoSubAttempted = new Set<string>();
    try {
      const rawAttempted: unknown = sgetRaw("autoSubAttempted");
      if (Array.isArray(rawAttempted)) {
        autoSubAttempted = new Set(rawAttempted.filter((x): x is string => typeof x === "string"));
      }
    } catch {}
    function persistAttempted() {
      try {
        localStorage.setItem(
          "streambert_autoSubAttempted",
          JSON.stringify([...autoSubAttempted].slice(-500)),
        );
      } catch {}
    }
    async function shellAutoDownloadSubs(entry: DownloadEntry) {
      try {
        const pref = sgetRaw("subtitleDownload");
        if (pref === 0 || pref === "0") return;
        if (!entry.filePath || entry.subtitlePaths?.length) return;
        if (autoSubAttempted.has(entry.id)) return;
        let lang = "en";
        const langRaw = sgetRaw("subtitleLang");
        if (typeof langRaw === "string" && langRaw) lang = langRaw;
        const [subdl, wyzie] = await Promise.all([
          secureGet("subdlKey").catch(() => null),
          secureGet("wyzieKey").catch(() => null),
        ]);
        if (disposed) return;
        const res = await searchSubtitles({
          tmdbId: (entry.tmdbId as number | string | null) ?? null,
          mediaType: (entry.mediaType as string | null) ?? null,
          season: typeof entry.season === "number" ? entry.season : null,
          episode: typeof entry.episode === "number" ? entry.episode : null,
          languages: lang,
          subdlApiKey: subdl || undefined,
          wyzieApiKey: wyzie || undefined,
        });
        if (disposed) return;
        if (!res.ok) {
          console.warn("Subtitle search failed", res.error);
          return;
        }
        autoSubAttempted.add(entry.id);
        persistAttempted();
        if (!res.results?.length) return;
        const best = res.results[0];
        const dlRes = await downloadSubtitlesForFile({
          filePath: entry.filePath,
          selectedSubs: [
            {
              fileId: best.file_id,
              directUrl: best.direct_url ?? null,
              language: best.language,
              release: best.release,
              fileName: best.file_name,
              viaSubdl: !!best.via_subdl,
              viaWyzie: !!best.via_wyzie,
            },
          ],
        });
        if (!disposed && dlRes.ok) {
          window.dispatchEvent(new CustomEvent("streambert-downloads-changed"));
        }
      } catch (err) {
        console.warn("Subtitle auto-download failed", err);
      }
    }
    let downloadUnlisten: (() => void) | null = null;
    void onDownloadProgress(async (payload: DownloadProgressPayload) => {
      if (disposed || !payload?.id) return;
      const prevStatus = prevStatusById.get(payload.id);
      prevStatusById.set(payload.id, payload.status ?? "");
      if (payload.status !== "completed" || prevStatus === "completed" || completionSeen.has(payload.id)) {
        return;
      }
      completionSeen.add(payload.id);
      const notifyPref = sgetRaw("notifyDownloadComplete");
      if (!(notifyPref === false || notifyPref === 0)) {
        void ensureNotificationPermission().then((ok) => {
          if (ok && !disposed) showAppNotification("Download complete", payload.name || "");
        });
      }
      try {
        const list = await getDownloads();
        if (disposed) return;
        const base = list.find((e) => e.id === payload.id);
        if (!base) return;
        const merged: DownloadEntry = {
          ...base,
          status: "completed",
          filePath: payload.filePath ?? base.filePath,
          subtitlePaths: payload.subtitlePaths ?? base.subtitlePaths,
          name: payload.name ?? base.name,
        };
        void shellAutoDownloadSubs(merged);
      } catch {}
    })
      .then((fn) => {
        if (disposed) fn();
        else downloadUnlisten = fn;
      })
      .catch(() => {});
    void (async () => {
      if (autoCheckEnabled(sgetRaw("autoCheckUpdates"))) {
        try {
          const source = typeof sgetRaw("updateSource") === "string" ? (sgetRaw("updateSource") as string) : "github";
          const info = await checkForUpdatesWithFallback(source);
          if (!disposed && info.hasUpdate) {
            updateInfo = info;
            showUpdateModal = true;
          }
        } catch {}
      }
      if (!disposed) void checkNewEpisodes();
    })();
    return () => {
      disposed = true;
      unlisten?.();
      downloadUnlisten?.();
    };
  });
</script>

{#if view === "boot"}
  <main class="flex min-h-screen items-center justify-center bg-background text-foreground">
    <p class="text-sm text-muted-foreground" aria-live="polite">Loading Streambert…</p>
  </main>
{:else if view === "setup"}
  <main class="flex min-h-screen items-center justify-center bg-background px-4 text-foreground">
    <section class="w-full max-w-md rounded-xl border border-border bg-card p-6 shadow-lg">
      <h1 class="text-2xl font-semibold tracking-tight">Streambert</h1>
      <p class="mt-3 text-sm leading-relaxed text-muted-foreground">
        Bring your own TMDB Read Access Token to get started. Create one free at
        themoviedb.org &gt; Settings &gt; API, and copy the long Read Access Token
        (the long JWT, not the shorter API Key) as plain text below.
      </p>
      <form class="mt-5" onsubmit={handleSave} novalidate>
        <label for="tmdb-token" class="mb-1.5 block text-sm font-medium">
          TMDB Read Access Token
        </label>
        <Input
          id="tmdb-token"
          type="password"
          autocomplete="off"
          placeholder={t("setup.tokenPlaceholder")}
          bind:value={tokenInput}
          oninput={() => (fieldError = null)}
          disabled={saving}
          aria-invalid={fieldError ? true : undefined}
          aria-describedby={fieldError ? "tmdb-token-hint tmdb-token-error" : "tmdb-token-hint"}
        />
        <p id="tmdb-token-hint" class="mt-1.5 text-xs text-muted-foreground">
          Stored securely in your OS keychain. Never shared.
        </p>
        {#if fieldError}
          <p id="tmdb-token-error" class="mt-2 text-sm text-destructive" role="alert">
            {fieldError}
          </p>
        {/if}
        <Button type="submit" class="mt-4 w-full" disabled={saving}>
          {#if saving}
            Saving…
          {:else}
            {t("setup.letsGo")}
          {/if}
        </Button>
      </form>
    </section>
  </main>
{:else}
  <div data-fullscreen={playerState.fullscreen} style={"zoom:" + fontZoom(appearanceState.fontSize)} class="flex min-h-screen bg-background text-foreground">
    <aside style:display={playerState.fullscreen ? "none" : undefined} class="flex w-56 shrink-0 flex-col border-r border-border bg-surface p-4">
      <p class="px-2 text-lg font-semibold tracking-tight">Streambert</p>
      <nav class="mt-6 flex flex-col gap-1" aria-label="Primary">
        {#each navItems as item (item.id)}
          <button
            type="button"
            onclick={() => handleNav(item.id)}
            aria-current={activeNav === item.id ? "page" : undefined}
            class="rounded-lg px-3 py-2 text-left text-sm font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring {activeNav ===
            item.id
              ? 'bg-primary text-primary-foreground'
              : 'text-muted-foreground hover:bg-muted hover:text-foreground'}"
          >
            {t(item.labelKey)}
          </button>
        {/each}
      </nav>
      <div class="mt-auto pt-6">
        <label for="locale-select" class="mb-1.5 block px-2 text-xs font-medium text-muted-foreground">
          {t("settings.uiLanguage.title")}
        </label>
        <select
          id="locale-select"
          value={localeState.current}
          onchange={onLocaleChange}
          class="w-full rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {#each SUPPORTED_LOCALES as locale (locale.value)}
            <option value={locale.value}>{locale.label}</option>
          {/each}
        </select>
      </div>
    </aside>

    <main class="min-w-0 flex-1 px-6 py-6">
      {#if detail}
        {#key detail.type + detail.id}
          {#if detail.type === "movie"}
            <MoviePage
              id={detail.id}
              onBack={closeDetail}
              onAuthError={replaceToken}
              onNavigateDownloads={navigateToDownloads}
            />
          {:else}
            <TVPage
              id={detail.id}
              onBack={closeDetail}
              onAuthError={replaceToken}
              onNavigateDownloads={navigateToDownloads}
            />
          {/if}
        {/key}
      {:else if activeNav === "downloads"}
        <DownloadsPage />
      {:else if activeNav === "library"}
        <LibraryPage onOpenMedia={(m) => openDetail(m.mediaType, Number(m.id), "library")} />
      {:else if activeNav === "settings"}
        <SettingsPage />
      {:else if activeNav !== "home"}
        <h1 class="text-2xl font-semibold">{t("sidebar." + activeNav)}</h1>
        <p class="mt-3 text-sm text-muted-foreground">Coming in a later milestone.</p>
      {:else}
        <h1 {@attach captureHeading} tabindex="-1" class="rounded text-2xl font-semibold outline-none focus-visible:ring-2 focus-visible:ring-ring">{t("sidebar.home")}</h1>

        {#if homeStatus === "auth-error"}
          <div class="mt-6 rounded-lg border border-destructive/50 bg-card p-4" role="alert">
            <p class="font-medium text-destructive">{t("setup.errors.invalidToken.title")}</p>
            <p class="mt-1 text-sm text-muted-foreground">{t("setup.errors.invalidToken.body")}</p>
            <Button class="mt-3" onclick={replaceToken}>Replace token</Button>
          </div>
        {:else if homeStatus === "unreachable"}
          <div class="mt-6 rounded-lg border border-border bg-card p-4" role="alert">
            <p class="font-medium">{t("home.offline.title")}</p>
            <p class="mt-1 text-sm text-muted-foreground">{t("home.offline.text")}</p>
            <Button class="mt-3" onclick={() => token && void fetchTrending(token)}>
              {t("home.offline.retry")}
            </Button>
          </div>
        {:else if homeStatus === "error"}
          <div class="mt-6 rounded-lg border border-border bg-card p-4" role="alert">
            <p class="font-medium">{t("setup.errors.unexpected.title")}</p>
            <p class="mt-1 text-sm text-muted-foreground">{t("setup.errors.unexpected.body")}</p>
            <Button class="mt-3" onclick={() => token && void fetchTrending(token)}>
              {t("home.offline.retry")}
            </Button>
          </div>
        {:else if homeStatus === "loading"}
          <div>
            <span class="sr-only" role="status">Loading trending</span>
            <h2 class="mt-8 text-lg font-medium">{t("home.rows.trendingMovies")}</h2>
            <div aria-hidden="true" class="mt-3 flex gap-4 overflow-x-hidden pb-2">
              {#each Array(6) as _, i (i)}
                <div class="w-36 shrink-0 sm:w-40">
                  <div class="aspect-[2/3] animate-pulse rounded-lg bg-muted"></div>
                  <div class="mt-2 h-4 animate-pulse rounded bg-muted"></div>
                </div>
              {/each}
            </div>
            <h2 class="mt-8 text-lg font-medium">{t("home.rows.trendingTV")}</h2>
            <div aria-hidden="true" class="mt-3 flex gap-4 overflow-x-hidden pb-2">
              {#each Array(6) as _, i (i)}
                <div class="w-36 shrink-0 sm:w-40">
                  <div class="aspect-[2/3] animate-pulse rounded-lg bg-muted"></div>
                  <div class="mt-2 h-4 animate-pulse rounded bg-muted"></div>
                </div>
              {/each}
            </div>
          </div>
        {:else if movies.length === 0 && tv.length === 0 && topMovies.length === 0 && topTv.length === 0 && continueItems.length === 0}
          <p class="mt-6 text-sm text-muted-foreground">
            No trending titles available right now. Check back later.
          </p>
        {:else}
          <div class="flex flex-col">
          {#if continueItems.length > 0 && homeVisible.continue !== false}
            <div style={"order:" + rowOrderIndex("continue")}>
            <h2 class="mt-8 text-lg font-medium">{t("library.continueWatching")}</h2>
            <div class={"mt-3 flex gap-4 pb-4 " + (homeViewModeState === "list" ? "flex-wrap overflow-visible" : "overflow-x-auto")}>
              {#each continueItems as item (item.mediaType + "_" + item.id + "_" + item.season + "_" + item.episode)}
                <button
                  type="button"
                  aria-label={item.title || "Untitled"}
                  onclick={() => openDetail(item.mediaType, Number(item.id))}
                  class="w-36 shrink-0 rounded-lg text-left outline-none focus-visible:ring-2 focus-visible:ring-ring sm:w-40"
                >
                  {#if item.posterPath}
                    <img
                      src={imgUrl(item.posterPath, "w500")}
                      alt=""
                      loading="lazy"
                      class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                    />
                  {:else}
                    <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
                  {/if}
                  <p class="mt-2 truncate text-sm">{item.title || "Untitled"}{#if itemRestrictedFor(ratingsMap, item.mediaType, item.id, ageLimitVal)}<span title="Restricted" aria-hidden="true"> 🔒</span>{/if}</p>
                  <p class="text-xs text-muted-foreground">
                    {#if item.mediaType === "tv"}
                      S{item.season}E{item.episode} ·
                    {/if}
                    {item.pct}%
                  </p>
                  <span class="mt-1.5 block h-1 overflow-hidden rounded bg-muted">
                    <span class="block h-full bg-primary" style:width={Math.min(item.pct, 100) + "%"}></span>
                  </span>
                </button>
              {/each}
            </div>
            </div>
          {/if}
          {#if homeVisible.trendingMovies !== false}
          <div style={"order:" + rowOrderIndex("trendingMovies")}>
          <h2 class="mt-8 text-lg font-medium">{t("home.rows.trendingMovies")}</h2>
          <div class={"mt-3 flex gap-4 pb-4 " + (homeViewModeState === "list" ? "flex-wrap overflow-visible" : "overflow-x-auto")}>
            {#each movies as item, i (item.id)}
              <button
                type="button"
                aria-label={item.title || item.name || "Untitled"}
                onclick={() => openDetail("movie", item.id)}
                class="w-36 shrink-0 rounded-lg text-left outline-none focus-visible:ring-2 focus-visible:ring-ring sm:w-40"
              >
                {#if item.poster_path}
                  <!-- WebKitGTK defers lazy imgs harder when unfocused; first-row posters eager (MCP proof 2026-12-13). -->
                  <img
                    src={imgUrl(item.poster_path, "w500")}
                    alt=""
                    loading={i < 6 ? "eager" : "lazy"}
                    fetchpriority={i < 6 ? "high" : undefined}
                    class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                  />
                {:else}
                  <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
                {/if}
                <span class="mt-2 block truncate text-sm">{item.title || item.name || "Untitled"}{#if itemRestrictedFor(ratingsMap, "movie", item.id, ageLimitVal)}<span title="Restricted" aria-hidden="true"> 🔒</span>{/if}</span>
              </button>
            {/each}
          </div>
          </div>
          {/if}
          {#if homeVisible.trendingTV !== false}
          <div style={"order:" + rowOrderIndex("trendingTV")}>
          <h2 class="mt-8 text-lg font-medium">{t("home.rows.trendingTV")}</h2>
          <div class={"mt-3 flex gap-4 pb-4 " + (homeViewModeState === "list" ? "flex-wrap overflow-visible" : "overflow-x-auto")}>
            {#each tv as item (item.id)}
              <button
                type="button"
                aria-label={item.title || item.name || "Untitled"}
                onclick={() => openDetail("tv", item.id)}
                class="w-36 shrink-0 rounded-lg text-left outline-none focus-visible:ring-2 focus-visible:ring-ring sm:w-40"
              >
                {#if item.poster_path}
                  <img
                    src={imgUrl(item.poster_path, "w500")}
                    alt=""
                    loading="lazy"
                    class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                  />
                {:else}
                  <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
                {/if}
                <span class="mt-2 block truncate text-sm">{item.title || item.name || "Untitled"}{#if itemRestrictedFor(ratingsMap, "tv", item.id, ageLimitVal)}<span title="Restricted" aria-hidden="true"> 🔒</span>{/if}</span>
              </button>
            {/each}
          </div>
          </div>
          {/if}
          {#if homeVisible.recommended !== false && recommendedItems.length > 0}
            <div style={"order:" + rowOrderIndex("recommended")}>
              <h2 class="mt-8 text-lg font-medium">{t("home.rows.recommended")}</h2>
              <div class={"mt-3 flex gap-4 pb-4 " + (homeViewModeState === "list" ? "flex-wrap overflow-visible" : "overflow-x-auto")}>
                {#each recommendedItems as item, i (item.id)}
                  <button
                    type="button"
                    aria-label={item.title || item.name || "Untitled"}
                    onclick={() => openDetail("movie", item.id)}
                    class="w-36 shrink-0 rounded-lg text-left outline-none focus-visible:ring-2 focus-visible:ring-ring sm:w-40"
                  >
                    {#if item.poster_path}
                      <img
                        src={imgUrl(item.poster_path, "w500")}
                        alt=""
                        loading={i < 6 ? "eager" : "lazy"}
                        fetchpriority={i < 6 ? "high" : undefined}
                        class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                      />
                    {:else}
                      <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
                    {/if}
                    <span class="mt-2 block truncate text-sm">{item.title || item.name || "Untitled"}</span>
                  </button>
                {/each}
              </div>
            </div>
          {/if}
          {#if homeVisible.topRated !== false && topTv.length > 0}
            <div style={"order:" + rowOrderIndex("topRated")}>
              <h2 class="mt-8 text-lg font-medium">{t("home.rows.topRated")}</h2>
              <div class={"mt-3 flex gap-4 pb-4 " + (homeViewModeState === "list" ? "flex-wrap overflow-visible" : "overflow-x-auto")}>
                {#each topTv as item (item.id)}
                  <button
                    type="button"
                    aria-label={item.title || item.name || "Untitled"}
                    onclick={() => openDetail("tv", item.id)}
                    class="w-36 shrink-0 rounded-lg text-left outline-none focus-visible:ring-2 focus-visible:ring-ring sm:w-40"
                  >
                    {#if item.poster_path}
                      <img
                        src={imgUrl(item.poster_path, "w500")}
                        alt=""
                        loading="lazy"
                        class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                      />
                    {:else}
                      <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
                    {/if}
                    <span class="mt-2 block truncate text-sm">{item.title || item.name || "Untitled"}{#if itemRestrictedFor(ratingsMap, "tv", item.id, ageLimitVal)}<span title="Restricted" aria-hidden="true"> 🔒</span>{/if}</span>
                  </button>
                {/each}
              </div>
            </div>
          {/if}
          </div>
        {/if}
      {/if}
    </main>

    {#if showUpdateModal && updateInfo && activeNav !== "settings"}
      <UpdateModal info={updateInfo} onClose={() => (showUpdateModal = false)} />
    {/if}
    {#if closeConfirmCount !== null}
      <CloseConfirmModal
        count={closeConfirmCount}
        onCancel={handleCloseCancel}
        onConfirm={handleCloseConfirm}
      />
    {/if}
  </div>
{/if}

<!-- Mounted once at the shell root (all views): checks for legacy Electron
     data after mount, silently when none/error. -->
<MigrationPrompt
  onImported={handleMigrationImported}
  onOpenSettings={openSettingsForMigrationToken}
/>
