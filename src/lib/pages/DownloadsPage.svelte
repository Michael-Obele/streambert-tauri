<script lang="ts">
  import { onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { Input } from "$lib/components/ui/input/index.js";
  import {
    checkDownloader,
    deleteDownload,
    deleteSubtitleFile,
    pruneSubtitlePaths,
    fileExists,
    getDownloads,
    getVideoDuration,
    localMediaUrl,
    onDownloadProgress,
    openPathAtTime,
    showInFolder,
    type DownloadEntry,
    type DownloadProgressPayload,
  } from "$lib/api";
  import SubtitleDownloaderModal from "$lib/components/SubtitleDownloaderModal.svelte";
  import { t } from "$lib/i18n";
  import {
    getProgress,
    getWatchedThreshold,
    markWatched,
    progressKeyFor,
    setProgress,
    shouldMarkWatched,
  } from "$lib/progress";
  import { imgUrl } from "$lib/tmdb";

  // Downloads list adapted from upstream DownloadsPage.jsx: live
  // download-progress events merge by id (App.jsx:459-484 spreads each
  // update over the stored entry), terminal events refresh the list from
  // getDownloads(), and delete asks via an accessible confirm dialog
  // (upstream handleDelete, DownloadsPage.jsx:319-346, used the native
  // confirm with downloads.deleteConfirm[WithFile]; same copy, custom
  // dialog). Upstream's toolbar (sort/filter/scan), progress popover,
  // subtitle downloader and watched toggles are out of scope; row click
  // selects an entry and shows a detail panel.
  type PageStatus = "loading" | "ready" | "error";

  // Upstream storage.get/set shape: JSON value under "streambert_<key>".
  function readStoredString(key: string): string {
    try {
      const raw = localStorage.getItem("streambert_" + key);
      const parsed: unknown = raw ? JSON.parse(raw) : null;
      return typeof parsed === "string" ? parsed : "";
    } catch {
      return "";
    }
  }

  function writeStoredString(key: string, value: string): void {
    try {
      localStorage.setItem("streambert_" + key, JSON.stringify(value));
    } catch {}
  }

  function stripTags(text: string): string {
    return text.replace(/<\/?code>/g, "");
  }

  function reasonMessage(reason: string | null): string {
    switch (reason) {
      case "folder_permission":
        return t("downloadModal.setup.permissionDenied");
      case "folder_unreadable":
        return t("downloadModal.setup.folderUnreadable");
      case "no_internal":
        return stripTags(t("downloadModal.setup.missingInternal"));
      case "no_folder":
        return "Enter the folder containing the video downloader.";
      case "no_executable":
      default:
        return stripTags(t("downloadModal.setup.noExecutable"));
    }
  }

  function asNumber(value: unknown): number | null {
    if (typeof value === "number" && Number.isFinite(value)) return value;
    if (typeof value === "string" && value.trim() !== "") {
      const parsed = Number(value);
      return Number.isFinite(parsed) ? parsed : null;
    }
    return null;
  }

  // Time format matching the detail pages' fmtDuration (h:mm:ss / m:ss).
  function fmtDuration(totalSeconds: number): string {
    const h = Math.floor(totalSeconds / 3600);
    const m = Math.floor((totalSeconds % 3600) / 60);
    const sec = Math.floor(totalSeconds % 60);
    return h > 0
      ? `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}`
      : `${m}:${String(sec).padStart(2, "0")}`;
  }

  function timeAgo(ts: number | null): string {
    if (!ts) return "";
    const sec = Math.floor((Date.now() - ts) / 1000);
    if (sec < 60) return t("downloads.timeAgo.justNow");
    if (sec < 3600) return t("downloads.timeAgo.minutes", { n: Math.floor(sec / 60) });
    if (sec < 86400) return t("downloads.timeAgo.hours", { n: Math.floor(sec / 3600) });
    return t("downloads.timeAgo.days", { n: Math.floor(sec / 86400) });
  }

  function statusLabel(status: string): string {
    switch (status) {
      case "downloading":
        return t("downloads.status.downloading");
      case "completed":
        return t("downloads.status.completed");
      case "error":
        return t("downloads.status.error");
      case "interrupted":
        return t("downloads.status.interrupted");
      default:
        return status;
    }
  }

  function seasonEpisodeLabel(entry: DownloadEntry): string | null {
    const season = asNumber(entry.season);
    const episode = asNumber(entry.episode);
    if (season !== null && episode !== null) return `S${season} E${episode}`;
    if (season !== null) return `S${season}`;
    if (episode !== null) return `E${episode}`;
    return null;
  }

  function progressKeyForEntry(entry: DownloadEntry): string | null {
    const tmdbId = asNumber(entry.tmdbId) ?? asNumber(entry.mediaId);
    if (tmdbId === null) return null;
    if (entry.mediaType === "movie") {
      try {
        return progressKeyFor("movie", tmdbId);
      } catch {
        return null;
      }
    }
    if (entry.mediaType === "tv") {
      const season = asNumber(entry.season);
      const episode = asNumber(entry.episode);
      if (season === null || episode === null) return null;
      try {
        return progressKeyFor("tv", tmdbId, season, episode);
      } catch {
        return null;
      }
    }
    return null;
  }

  function errorMessage(err: unknown, fallback: string): string {
    return err instanceof Error && err.message ? err.message : fallback;
  }

  let pageStatus = $state<PageStatus>("loading");
  let entries = $state<DownloadEntry[]>([]);
  let subtitleModalEntryId = $state<string | null>(null);
  let subConfirmPath = $state<string | null>(null);
  let subDeleting = $state(false);
  let selectedId = $state<string | null>(null);
  let progressVersion = $state(0);
  // Only successful lookups are cached (seconds > 0 / resolved booleans);
  // rejected or invalid results stay uncached so reselecting retries.
  let durationsById = $state<Record<string, number>>({});
  let fileExistsById = $state<Record<string, boolean>>({});
  let actionError = $state<string | null>(null);

  // Downloader setup block (top of page).
  let downloaderFolder = $state(readStoredString("downloaderFolder"));
  let downloadPath = $state(readStoredString("downloadPath"));
  let downloaderToken = $state<string | null>(null);
  let checkReason = $state<string | null>(null);
  let checkingDownloader = $state(false);
  let checkedFolder: string | null = null;
  let checkGeneration = 0;
  let pendingDelete = $state<DownloadEntry | null>(null);
  let deleting = $state(false);
  let deleteReturnFocus: HTMLElement | null = null;
  let cancelDeleteBtn = $state<HTMLElement | null>(null);

  // In-app playback session.
  let playerEntryId = $state<string | null>(null);
  let playerSrc = $state<string | null>(null);
  let playerError = $state<string | null>(null);
  let videoEl = $state<HTMLVideoElement | null>(null);
  let playStartAtSeconds = 0;
  let playProgressKey: string | null = null;
  let lastProgressWriteAt = 0;
  let autoMarkedWatched = false;
  let playRequestCounter = 0;

  let disposed = false;
  const fetchingDurations: Record<string, boolean> = {};
  const fetchingExists: Record<string, boolean> = {};
  // Upstream reads the threshold once per page (?? 20); mirror that.
  const watchedThresholdSeconds = getWatchedThreshold();

  const selectedEntry = $derived(entries.find((e) => e.id === selectedId) ?? null);
  const activeCount = $derived(entries.filter((e) => e.status === "downloading").length);
  const finishedCount = $derived(entries.filter((e) => e.status !== "downloading").length);
  const playerPoster = $derived(
    selectedEntry ? imgUrl(selectedEntry.posterPath, "w500") : null,
  );
  const selectedDuration = $derived(
    selectedEntry ? (durationsById[selectedEntry.id] ?? null) : null,
  );
  const selectedFileMissing = $derived(
    selectedEntry ? fileExistsById[selectedEntry.id] === false : false,
  );
  // In-app play is stricter (completed + known-existing file); external
  // play keeps the previous gating (path present and not known-missing),
  // since the backend silently no-ops on a missing path.
  const canPlayInAppSelected = $derived(
    !!selectedEntry &&
      selectedEntry.status === "completed" &&
      !!selectedEntry.filePath &&
      fileExistsById[selectedEntry.id] === true,
  );
  const canPlayExternalSelected = $derived(
    !!selectedEntry?.filePath && !selectedFileMissing,
  );

  // Mirror upstream DownloadsPage prune (DownloadsPage.jsx:272-282):
  // completed entries with subtitle paths are pruned on mount, rows
  // refreshed locally when the backend drops missing files.
  async function pruneSubtitles(): Promise<void> {
    for (const entry of [...entries]) {
      if (disposed) return;
      if (entry.status !== "completed" || !entry.subtitlePaths?.length) continue;
      try {
        const res = await pruneSubtitlePaths(entry.id);
        if (disposed || !res?.ok) continue;
        if (res.subtitlePaths.length !== entry.subtitlePaths.length) {
          const idx = entries.findIndex((e) => e.id === entry.id);
          if (idx >= 0) {
            const next = [...entries];
            next[idx] = { ...next[idx], subtitlePaths: res.subtitlePaths };
            entries = next;
          }
        }
      } catch {}
    }
  }

  async function deleteEntrySubtitle(entry: DownloadEntry, subPath: string) {
    subDeleting = true;
    try {
      const res = await deleteSubtitleFile({ downloadId: entry.id, subtitlePath: subPath });
      if (!res.ok) {
        actionError = res.error || "Could not delete subtitle.";
        return;
      }
      subConfirmPath = null;
      await loadDownloads();
    } catch (err) {
      actionError = err instanceof Error ? err.message : "Could not delete subtitle.";
    } finally {
      subDeleting = false;
    }
  }

  async function loadDownloads(): Promise<void> {
    try {
      const list = await getDownloads();
      if (disposed) return;
      entries = list;
      pageStatus = "ready";
      if (selectedId && !list.some((e) => e.id === selectedId)) {
        selectedId = null;
      }
    } catch {
      if (!disposed) pageStatus = "error";
    }
  }

  function applyProgress(payload: DownloadProgressPayload): void {
    if (disposed || !payload?.id) return;
    const idx = entries.findIndex((e) => e.id === payload.id);
    if (idx >= 0) {
      const merged: Record<string, unknown> = { ...entries[idx] };
      for (const [key, value] of Object.entries(payload)) {
        if (value !== undefined) merged[key] = value;
      }
      const next = [...entries];
      next[idx] = merged as unknown as DownloadEntry;
      entries = next;
    }
    const status = payload.status;
    if (
      status === "completed" ||
      status === "error" ||
      status === "interrupted" ||
      idx < 0
    ) {
      void loadDownloads();
    }
  }

  async function fetchDuration(entry: DownloadEntry): Promise<void> {
    if (!entry.filePath) return;
    if (entry.id in durationsById || fetchingDurations[entry.id]) return;
    fetchingDurations[entry.id] = true;
    const filePath = entry.filePath;
    try {
      const secs = await getVideoDuration(filePath);
      if (disposed) return;
      // Only a usable duration is cached; failures/invalid values are
      // retried on the next selection instead of sticking as unknown.
      if (Number.isFinite(secs) && secs > 0) {
        durationsById = { ...durationsById, [entry.id]: secs };
      }
    } catch {
      // Transient failure: leave uncached so reselection retries.
    } finally {
      delete fetchingDurations[entry.id];
    }
  }

  async function fetchFileExists(entry: DownloadEntry): Promise<void> {
    if (!entry.filePath) return;
    if (entry.id in fileExistsById || fetchingExists[entry.id]) return;
    fetchingExists[entry.id] = true;
    const filePath = entry.filePath;
    try {
      const exists = await fileExists(filePath);
      if (!disposed) fileExistsById = { ...fileExistsById, [entry.id]: exists };
    } catch {
      // Transient failure: leave uncached so reselection retries (a
      // resolved false is a successful answer and stays cached).
    } finally {
      delete fetchingExists[entry.id];
    }
  }

  // Lazy duration + file existence for the selected completed entry.
  $effect(() => {
    const sel = selectedEntry;
    if (sel?.status === "completed" && sel.filePath) {
      if (!(sel.id in durationsById)) void fetchDuration(sel);
      if (!(sel.id in fileExistsById)) void fetchFileExists(sel);
    }
  });

  // Saved resume position for the selected entry (progress.ts getProgress);
  // progressVersion bumps after every write so the derived value re-reads.
  const selectedSavedSecs = $derived.by(() => {
    void progressVersion;
    const sel = selectedEntry;
    const key = sel ? progressKeyForEntry(sel) : null;
    return key ? getProgress(key).currentTime : 0;
  });

  async function runDownloaderCheck(): Promise<void> {
    const generation = ++checkGeneration;
    const trimmed = downloaderFolder.trim();
    if (!trimmed) {
      downloaderToken = null;
      checkedFolder = null;
      checkReason = "no_folder";
      return;
    }
    checkingDownloader = true;
    checkReason = null;
    try {
      const result = await checkDownloader(trimmed);
      if (disposed || generation !== checkGeneration) return;
      if (result.exists && result.token) {
        downloaderToken = result.token;
        checkedFolder = trimmed;
        checkReason = null;
      } else {
        downloaderToken = null;
        checkedFolder = null;
        checkReason = result.reason ?? "no_executable";
      }
    } catch {
      if (!disposed && generation === checkGeneration) {
        downloaderToken = null;
        checkedFolder = null;
        checkReason = "folder_unreadable";
      }
    } finally {
      if (!disposed && generation === checkGeneration) checkingDownloader = false;
    }
  }

  function handleCheckDownloader() {
    writeStoredString("downloaderFolder", downloaderFolder.trim());
    void runDownloaderCheck();
  }

  function handleDownloaderFolderInput(event: Event) {
    const value = (event.currentTarget as HTMLInputElement).value;
    checkGeneration++;
    // The in-flight check (if any) is now stale and will never clear
    // checkingDownloader (only the current generation does), so clear it here.
    checkingDownloader = false;
    writeStoredString("downloaderFolder", value);
    if (downloaderToken && value.trim() !== checkedFolder) {
      downloaderToken = null;
      checkedFolder = null;
      checkReason = null;
    }
  }

  function handleDownloadPathChange() {
    downloadPath = downloadPath.trim();
    writeStoredString("downloadPath", downloadPath);
  }

  function writePlayerProgress(): void {
    const video = videoEl;
    if (!video || !playProgressKey) return;
    if (!Number.isFinite(video.duration) || video.duration <= 0) return;
    const stored = setProgress(playProgressKey, {
      currentTime: video.currentTime,
      duration: video.duration,
    });
    if (!stored) return;
    progressVersion++;
    if (
      !autoMarkedWatched &&
      shouldMarkWatched(
        { currentTime: video.currentTime, duration: video.duration },
        watchedThresholdSeconds,
      )
    ) {
      autoMarkedWatched = true;
      markWatched(playProgressKey);
    }
  }

  function stopPlayback(writeProgress = true): void {
    playRequestCounter++;
    const video = videoEl;
    if (writeProgress && video && playerEntryId) {
      try {
        writePlayerProgress();
      } catch {}
    }
    if (video) {
      try {
        video.pause();
      } catch {}
    }
    playerSrc = null;
    playerEntryId = null;
    playProgressKey = null;
    playStartAtSeconds = 0;
  }

  async function playInApp(entry: DownloadEntry): Promise<void> {
    const filePath = entry.filePath;
    if (!filePath) return;
    actionError = null;
    playerError = null;
    stopPlayback(false);
    autoMarkedWatched = false;
    lastProgressWriteAt = Date.now();
    // Selection token: captured after stopPlayback bumped the counter;
    // any later stop/select/play supersedes this request.
    const requestId = ++playRequestCounter;
    const entryId = entry.id;
    const key = progressKeyForEntry(entry);
    playProgressKey = key;
    playStartAtSeconds = key ? getProgress(key).currentTime : 0;
    const isCurrent = () =>
      !disposed && requestId === playRequestCounter && selectedId === entryId;
    try {
      const url = await localMediaUrl(filePath);
      if (!isCurrent()) return;
      playerSrc = url;
      playerEntryId = entryId;
    } catch (err) {
      if (isCurrent()) {
        playerError = errorMessage(err, "Could not play this file here.");
      }
    }
  }

  async function playExternal(entry: DownloadEntry): Promise<void> {
    if (!entry.filePath) return;
    actionError = null;
    const key = progressKeyForEntry(entry);
    const secs = key ? getProgress(key).currentTime : 0;
    try {
      await openPathAtTime(entry.filePath, secs, entry.subtitlePaths);
    } catch (err) {
      if (!disposed) {
        actionError = errorMessage(err, "Could not open the external player.");
      }
    }
  }

  async function showEntryInFolder(entry: DownloadEntry): Promise<void> {
    const target = entry.filePath ?? (entry.downloadPath || null);
    if (!target) return;
    actionError = null;
    try {
      await showInFolder(target);
    } catch (err) {
      if (!disposed) {
        actionError = errorMessage(err, "Could not show the file in its folder.");
      }
    }
  }

  function openDeleteConfirm(entry: DownloadEntry, invoker: HTMLElement): void {
    deleteReturnFocus = invoker;
    actionError = null;
    pendingDelete = entry;
  }

  function restoreDeleteFocus(): void {
    const target = deleteReturnFocus;
    deleteReturnFocus = null;
    void tick().then(() => {
      if (target && target.isConnected) {
        target.focus();
      } else {
        document.getElementById("downloads-heading")?.focus();
      }
    });
  }

  function cancelDelete(): void {
    if (deleting) return;
    pendingDelete = null;
    restoreDeleteFocus();
  }

  async function confirmDelete(): Promise<void> {
    const entry = pendingDelete;
    if (!entry || deleting) return;
    deleting = true;
    actionError = null;
    try {
      const result = await deleteDownload(entry.id, entry.filePath ?? null);
      if (disposed) return;
      pendingDelete = null;
      if (!result.ok || result.error) {
        // Backend refused: retain the entry and surface the error.
        actionError = result.error || "Could not delete this download.";
        restoreDeleteFocus();
        return;
      }
      if (playerEntryId === entry.id) stopPlayback(false);
      entries = entries.filter((e) => e.id !== entry.id);
      if (selectedId === entry.id) selectedId = null;
      restoreDeleteFocus();
    } catch (err) {
      if (!disposed) {
        pendingDelete = null;
        actionError = errorMessage(err, "Could not delete this download.");
        restoreDeleteFocus();
      }
    } finally {
      if (!disposed) deleting = false;
    }
  }

  // Escape = Cancel while the confirm dialog is open (initial focus on
  // Cancel is applied here too, once per dialog open).
  $effect(() => {
    if (!pendingDelete) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        cancelDelete();
      }
    };
    window.addEventListener("keydown", onKey);
    void tick().then(() => {
      if (pendingDelete) cancelDeleteBtn?.focus();
    });
    return () => window.removeEventListener("keydown", onKey);
  });

  function onDeleteDialogKeydown(event: KeyboardEvent): void {
    if (event.key !== "Tab") return;
    const dialog = event.currentTarget as HTMLElement;
    const focusable = Array.from(
      dialog.querySelectorAll<HTMLElement>('button, a[href], [tabindex]:not([tabindex="-1"])'),
    ).filter((el) => !el.hasAttribute("disabled"));
    if (focusable.length === 0) {
      // Everything disabled (e.g. while deleting): keep focus on the
      // dialog container instead of letting Tab escape to <body>.
      event.preventDefault();
      dialog.focus();
      return;
    }
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    const onDialog = document.activeElement === dialog;
    if (event.shiftKey && (document.activeElement === first || onDialog)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (document.activeElement === last || onDialog)) {
      event.preventDefault();
      first.focus();
    }
  }

  function selectEntry(entry: DownloadEntry): void {
    if (selectedId !== entry.id) stopPlayback();
    actionError = null;
    playerError = null;
    selectedId = entry.id;
    // Retry uncached transient lookups (failures are never cached).
    if (entry.status === "completed" && entry.filePath) {
      void fetchDuration(entry);
      void fetchFileExists(entry);
    }
  }

  function onVideoLoadedMetadata(event: Event): void {
    const video = event.currentTarget as HTMLVideoElement;
    if (playStartAtSeconds > 0 && Number.isFinite(video.duration)) {
      try {
        video.currentTime = Math.min(playStartAtSeconds, video.duration);
      } catch {}
    }
    lastProgressWriteAt = Date.now();
  }

  function onVideoTimeUpdate(event: Event): void {
    const now = Date.now();
    if (now - lastProgressWriteAt < 5000) return;
    lastProgressWriteAt = now;
    void event;
    writePlayerProgress();
  }

  function onVideoPause(): void {
    lastProgressWriteAt = Date.now();
    writePlayerProgress();
  }

  function onDownloadsChanged() {
    if (!disposed) void loadDownloads();
  }

  onMount(() => {
    disposed = false;
    window.addEventListener("streambert-downloads-changed", onDownloadsChanged);
    void loadDownloads().then(() => void pruneSubtitles());
    // The downloader token is session-only in the backend, so re-check a
    // saved folder silently on arrival.
    if (downloaderFolder.trim()) void runDownloaderCheck();
    let unlisten: (() => void) | null = null;
    void onDownloadProgress(applyProgress)
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      window.removeEventListener("streambert-downloads-changed", onDownloadsChanged);
      disposed = true;
      unlisten?.();
      stopPlayback();
      const video = videoEl;
      if (video) {
        try {
          video.pause();
          video.removeAttribute("src");
          video.load();
        } catch {}
      }
    };
  });
</script>

<div>
  <h1 id="downloads-heading" tabindex="-1" class="rounded text-2xl font-semibold outline-none focus-visible:ring-2 focus-visible:ring-ring">
    {t("downloads.title")}
  </h1>
  <p class="mt-1 text-sm text-muted-foreground">
    {#if activeCount > 0}
      {t("downloads.subtitleActive", { active: activeCount, completed: finishedCount })}
    {:else}
      {t("downloads.subtitleNone", { completed: finishedCount })}
    {/if}
  </p>

  <section aria-labelledby="downloads-downloader-title" class="mt-6 rounded-xl border border-border bg-card p-4">
    <h2 id="downloads-downloader-title" class="text-sm font-semibold">
      {t("downloadModal.setup.title")}
    </h2>
    <div class="mt-3">
      <label for="downloads-downloader-folder" class="mb-1.5 block text-xs font-medium text-muted-foreground">
        Video downloader folder
      </label>
      <div class="flex items-center gap-2">
        <Input
          id="downloads-downloader-folder"
          bind:value={downloaderFolder}
          oninput={handleDownloaderFolderInput}
          placeholder="/path/to/downloader"
          autocomplete="off"
        />
        <Button
          variant="secondary"
          size="sm"
          onclick={handleCheckDownloader}
          disabled={checkingDownloader || !downloaderFolder.trim()}
        >
          {checkingDownloader ? t("downloadModal.setup.checking") : "Check downloader"}
        </Button>
      </div>
      {#if checkingDownloader}
        <p class="mt-2 text-xs text-muted-foreground" role="status">
          {t("downloadModal.setup.checking")}
        </p>
      {:else if downloaderToken}
        <p class="mt-2 text-sm" role="status">{t("downloadModal.ready.found")}</p>
      {:else if checkReason}
        <p class="mt-2 text-sm text-destructive">{reasonMessage(checkReason)}</p>
      {/if}
    </div>
    <div class="mt-3">
      <label for="downloads-download-path" class="mb-1.5 block text-xs font-medium text-muted-foreground">
        Download folder
      </label>
      <Input
        id="downloads-download-path"
        bind:value={downloadPath}
        onchange={handleDownloadPathChange}
        placeholder="/home/you/Movies"
        autocomplete="off"
      />
    </div>
  </section>

  {#if pageStatus === "loading"}
    <div class="mt-6">
      <span class="sr-only" role="status">Loading downloads</span>
      <div aria-hidden="true" class="flex flex-col gap-3">
        {#each Array(4) as _, i (i)}
          <div class="flex items-center gap-3 rounded-xl border border-border p-3">
            <div class="aspect-[2/3] w-10 shrink-0 animate-pulse rounded bg-muted"></div>
            <div class="min-w-0 flex-1">
              <div class="h-4 w-1/2 animate-pulse rounded bg-muted"></div>
              <div class="mt-2 h-3 w-2/3 animate-pulse rounded bg-muted"></div>
            </div>
          </div>
        {/each}
      </div>
    </div>
  {:else if pageStatus === "error"}
    <div class="mt-6 rounded-lg border border-border bg-card p-4" role="alert">
      <p class="text-sm text-destructive">Could not load downloads.</p>
      <Button class="mt-3" onclick={() => void loadDownloads()}>
        {t("downloadModal.retry")}
      </Button>
    </div>
  {:else if entries.length === 0}
    <div class="mt-6">
      <h2 class="text-lg font-medium">{t("downloads.empty.title")}</h2>
      <p class="mt-1 text-sm text-muted-foreground">{t("downloads.empty.description")}</p>
    </div>
  {:else}
    <div class="mt-6 grid items-start gap-4 lg:grid-cols-[minmax(0,1fr)_24rem]">
      <ul class="flex flex-col gap-3">
        {#each entries as entry (entry.id)}
          {@const pct = Number.isFinite(entry.progress) ? entry.progress : 0}
          {@const duration = durationsById[entry.id] ?? null}
          {@const seasonLabel = seasonEpisodeLabel(entry)}
          <li>
            <button
              type="button"
              onclick={() => selectEntry(entry)}
              aria-pressed={selectedId === entry.id}
              aria-label={entry.name}
              class="flex w-full items-start gap-3 rounded-xl border p-3 text-left outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring {selectedId ===
              entry.id
                ? 'border-primary bg-card'
                : 'border-border bg-card hover:bg-muted'}"
            >
              {#if entry.posterPath}
                {@const posterUrl = imgUrl(entry.posterPath, "w154")}
                {#if posterUrl}
                  <img
                    src={posterUrl}
                    alt=""
                    loading="lazy"
                    class="aspect-[2/3] w-10 shrink-0 rounded bg-muted object-cover"
                  />
                {:else}
                  <div class="aspect-[2/3] w-10 shrink-0 rounded bg-muted" aria-hidden="true"></div>
                {/if}
              {:else}
                <div class="aspect-[2/3] w-10 shrink-0 rounded bg-muted" aria-hidden="true"></div>
              {/if}
              <span class="min-w-0 flex-1">
                <span class="flex flex-wrap items-center gap-2">
                  <span class="truncate text-sm font-medium">{entry.name}</span>
                  {#if seasonLabel}
                    <span class="rounded-full border border-border px-2 py-0.5 text-[11px] text-muted-foreground">
                      {seasonLabel}
                    </span>
                  {/if}
                </span>
                {#if entry.status === "downloading"}
                  <span class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-muted-foreground">
                    <span>{t("downloads.status.downloading")}</span>
                    <span>{pct.toFixed(1)}%</span>
                    {#if entry.speed}<span>↓ {entry.speed}</span>{/if}
                    {#if entry.size}<span>{entry.size}</span>{/if}
                    {#if entry.totalFragments > 0}
                      <span>
                        {t("downloads.fragments", {
                          done: entry.completedFragments || 0,
                          total: entry.totalFragments,
                        })}
                      </span>
                    {/if}
                  </span>
                  <span class="mt-2 block h-1.5 overflow-hidden rounded-full bg-muted" aria-hidden="true">
                    <span class="block h-full bg-primary" style:width={`${Math.max(0, Math.min(pct, 100))}%`}></span>
                  </span>
                  {#if entry.lastMessage}
                    <span class="mt-1 block text-xs text-muted-foreground">{entry.lastMessage}</span>
                  {/if}
                {:else if entry.status === "error"}
                  <span class="mt-1 block text-xs text-destructive">
                    {entry.lastMessage || t("downloads.status.error")}
                  </span>
                {:else}
                  <span class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-muted-foreground">
                    <span>{statusLabel(entry.status)}</span>
                    {#if entry.size}<span>{entry.size}</span>{/if}
                    {#if duration}
                      <span>{fmtDuration(duration)}</span>
                    {/if}
                    {#if entry.completedAt}
                      <span>{timeAgo(entry.completedAt)}</span>
                    {/if}
                  </span>
                  {#if entry.lastMessage && entry.status !== "completed"}
                    <span class="mt-1 block text-xs text-muted-foreground">{entry.lastMessage}</span>
                  {/if}
                {/if}
              </span>
            </button>
          </li>
        {/each}
      </ul>

      <aside aria-labelledby="downloads-detail-title" class="rounded-xl border border-border bg-card p-4 lg:sticky lg:top-6">
        {#if selectedEntry}
          <h2 id="downloads-detail-title" class="truncate text-base font-semibold">
            {selectedEntry.name}
          </h2>
          {@const selectedSeasonLabel = seasonEpisodeLabel(selectedEntry)}
          {#if selectedSeasonLabel}
            <p class="mt-0.5 text-xs text-muted-foreground">{selectedSeasonLabel}</p>
          {/if}
          <p class="mt-1 text-xs text-muted-foreground">
            {statusLabel(selectedEntry.status)}
            {#if selectedEntry.status === "downloading"}
              · {Number.isFinite(selectedEntry.progress) ? selectedEntry.progress.toFixed(1) : 0}%
            {/if}
          </p>

          <dl class="mt-3 flex flex-col gap-2 text-sm">
            {#if selectedEntry.filePath}
              <div>
                <dt class="text-xs font-medium text-muted-foreground">File</dt>
                <dd class="break-all">{selectedEntry.filePath}</dd>
              </div>
            {:else if selectedEntry.downloadPath}
              <div>
                <dt class="text-xs font-medium text-muted-foreground">Folder</dt>
                <dd class="break-all">{selectedEntry.downloadPath}</dd>
              </div>
            {/if}
            {#if selectedEntry.size}
              <div>
                <dt class="text-xs font-medium text-muted-foreground">Size</dt>
                <dd>{selectedEntry.size}</dd>
              </div>
            {/if}
            {#if selectedEntry.status === "completed"}
              <div>
                <dt class="text-xs font-medium text-muted-foreground">Duration</dt>
                <dd>
                  {selectedDuration ? fmtDuration(selectedDuration) : "Unknown duration"}
                </dd>
              </div>
            {/if}
            {#if selectedFileMissing}
              <p class="text-xs text-destructive">{t("downloads.fileMissing")}</p>
            {/if}
          </dl>

          <div class="mt-3">
            <div class="flex items-center justify-between gap-2">
              <h3 class="text-xs font-medium text-muted-foreground">
                {t("downloadModal.subtitles")}
              </h3>
              <button
                type="button"
                disabled={selectedEntry.status !== "completed" || !selectedEntry.filePath}
                title={!selectedEntry.filePath ? t("subtitleModal.noFilePath") : undefined}
                aria-describedby={!selectedEntry.filePath ? "subs-manage-reason" : undefined}
                onclick={() => (subtitleModalEntryId = selectedEntry.id)}
                class="rounded-md border border-border px-2 py-1 text-xs outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
              >
                {selectedEntry.subtitlePaths.length > 0
                  ? t("downloads.subs.clickToManage", {
                      langs: [...new Set(selectedEntry.subtitlePaths.map((s) => (s.lang || "?").toUpperCase()))].join(", "),
                    })
                  : t("downloads.subs.noneClickToDownload")}
              </button>
            </div>
            {#if !selectedEntry.filePath}
              <span id="subs-manage-reason" class="sr-only">{t("subtitleModal.noFilePath")}</span>
            {/if}
            {#if selectedEntry.subtitlePaths.length > 0}
              <ul class="mt-1 flex flex-col gap-1 text-xs">
                {#each selectedEntry.subtitlePaths as sub, i (sub.path + "-" + i)}
                  <li class="flex items-start gap-2">
                    <span class="min-w-0 flex-1 break-all">
                      <span class="font-medium uppercase">{sub.lang || "?"}</span>
                      <span class="text-muted-foreground"> — {sub.path}</span>
                    </span>
                    {#if subConfirmPath === sub.path}
                      <span class="flex shrink-0 items-center gap-1">
                        <button
                          type="button"
                          disabled={subDeleting}
                          onclick={() => void deleteEntrySubtitle(selectedEntry, sub.path)}
                          class="rounded bg-destructive px-1.5 py-0.5 font-semibold text-white outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                        >
                          {t("subtitleModal.deleteFile")}
                        </button>
                        <button
                          type="button"
                          onclick={() => (subConfirmPath = null)}
                          class="rounded px-1.5 py-0.5 text-muted-foreground outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
                        >
                          {t("common.close")}
                        </button>
                      </span>
                    {:else}
                      <button
                        type="button"
                        disabled={subDeleting}
                        onclick={() => (subConfirmPath = sub.path)}
                        aria-label={t("subtitleModal.deleteFile")}
                        title={t("subtitleModal.deleteFile")}
                        class="shrink-0 rounded px-1.5 py-0.5 text-muted-foreground outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                      >
                        <span aria-hidden="true">✕</span>
                      </button>
                    {/if}
                  </li>
                {/each}
              </ul>
            {:else}
              <p class="mt-1 text-xs text-muted-foreground">{t("downloads.subs.none")}</p>
            {/if}
          </div>

          {#if subtitleModalEntryId}
            {@const modalEntry = entries.find((e) => e.id === subtitleModalEntryId) ?? null}
            {#if modalEntry}
              <SubtitleDownloaderModal
                open={subtitleModalEntryId !== null}
                context={{
                  kind: "file",
                  entryId: modalEntry.id,
                  filePath: modalEntry.filePath ?? "",
                  title: modalEntry.name,
                  tmdbId: (modalEntry.tmdbId as number | string | null) ?? null,
                  mediaType: (modalEntry.mediaType as string | null) ?? null,
                  season: typeof modalEntry.season === "number" ? modalEntry.season : null,
                  episode: typeof modalEntry.episode === "number" ? modalEntry.episode : null,
                  existingSubtitles: modalEntry.subtitlePaths,
                }}
                onClose={() => (subtitleModalEntryId = null)}
                onDownloaded={() => void loadDownloads()}
                onSubtitleDeleted={() => void loadDownloads()}
              />
            {/if}
          {/if}

          {#if actionError}
            <p class="mt-3 text-sm text-destructive" role="alert">{actionError}</p>
          {/if}
          {#if playerError}
            <p class="mt-3 text-sm text-destructive" role="alert">{playerError}</p>
          {/if}

          {#if playerEntryId === selectedEntry.id && playerSrc}
            <div class="mt-3">
              <!-- Sidecar subtitles are passed to external players; they are not served as <track> elements here. -->
              <!-- svelte-ignore a11y_media_has_caption -->
              <video
                bind:this={videoEl}
                controls
                src={playerSrc}
                poster={playerPoster ?? undefined}
                onloadedmetadata={onVideoLoadedMetadata}
                ontimeupdate={onVideoTimeUpdate}
                onpause={onVideoPause}
                class="aspect-video w-full rounded-lg bg-black"
              ></video>
              <Button variant="ghost" size="sm" class="mt-2" onclick={() => stopPlayback()}>
                Close player
              </Button>
            </div>
          {/if}

          <div class="mt-4 flex flex-wrap gap-2">
            <Button
              onclick={() => selectedEntry && void playInApp(selectedEntry)}
              disabled={!canPlayInAppSelected}
            >
              {selectedSavedSecs > 0
                ? t("downloads.resumeAt", { time: fmtDuration(selectedSavedSecs) })
                : t("downloads.watch")}
            </Button>
            <Button
              variant="secondary"
              onclick={() => selectedEntry && void playExternal(selectedEntry)}
              disabled={!canPlayExternalSelected}
              aria-label={`Play external: ${selectedEntry.name}`}
            >
              Play external
            </Button>
            <Button
              variant="outline"
              onclick={() => selectedEntry && void showEntryInFolder(selectedEntry)}
              disabled={!selectedEntry.filePath && !selectedEntry.downloadPath}
            >
              {t("downloads.showInFolder")}
            </Button>
            <Button
              variant="destructive"
              onclick={(event) =>
                selectedEntry &&
                openDeleteConfirm(selectedEntry, event.currentTarget as HTMLElement)}
            >
              {t("downloads.delete")}
            </Button>
          </div>
        {:else}
          <p class="text-sm text-muted-foreground">
            Select a download to see its details.
          </p>
        {/if}
      </aside>
    </div>
  {/if}

  {#if pendingDelete}
    <div class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4" role="presentation">
      <div
        role="alertdialog"
        aria-modal="true"
        tabindex="-1"
        aria-labelledby="downloads-delete-title"
        aria-describedby="downloads-delete-body"
        onkeydown={onDeleteDialogKeydown}
        class="w-full max-w-sm rounded-xl border border-border bg-card p-5 shadow-lg"
      >
        <h2 id="downloads-delete-title" class="text-base font-semibold">Delete download?</h2>
        <p id="downloads-delete-body" class="mt-2 text-sm text-muted-foreground">
          {pendingDelete.filePath
            ? t("downloads.deleteConfirmWithFile", { name: pendingDelete.name })
            : t("downloads.deleteConfirm", { name: pendingDelete.name })}
        </p>
        <div class="mt-4 flex items-center justify-end gap-2">
          <Button
            data-gamepad-close
            bind:ref={cancelDeleteBtn}
            variant="outline"
            onclick={cancelDelete}
            disabled={deleting}
          >
            Cancel
          </Button>
          <Button variant="destructive" onclick={confirmDelete} disabled={deleting}>
            {deleting ? "Deleting\u2026" : t("downloads.delete")}
          </Button>
        </div>
      </div>
    </div>
  {/if}
</div>
