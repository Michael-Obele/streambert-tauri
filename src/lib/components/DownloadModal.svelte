<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { Input } from "$lib/components/ui/input/index.js";
  import { checkDownloader, runDownload, type SubtitleEntry } from "$lib/api";
  import { t } from "$lib/i18n";

  // Adapted from upstream DownloadModal.jsx (clone): filename defaults to
  // the mediaName built by the calling page (MoviePage.jsx:227
  // "Title (Year)", TVPage.jsx:1749-1752 adds " S01 E02"); the downloader
  // folder is auto-checked on open like upstream's downloaderFolder effect
  // (:451-463). Upstream's subtitle search/browser and external-player
  // sections are out of scope here: captured subtitles for this open are
  // passed straight to run_download.
  let {
    open,
    streamUrl,
    title,
    media,
    mediaId,
    subtitles = [],
    onClose,
    onStarted,
  }: {
    open: boolean;
    streamUrl: string;
    title: string;
    media: {
      tmdbId?: number | string | null;
      mediaType?: string | null;
      season?: number | string | null;
      episode?: number | string | null;
      posterPath?: string | null;
    };
    mediaId?: number | string | null;
    subtitles?: Array<{ url: string; lang: string }>;
    onClose: () => void;
    onStarted: (id: string) => void;
  } = $props();

  const uid = $props.id();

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

  // downloadModal.setup.* strings contain <code> markup for upstream's
  // Trans rendering; this UI shows plain sentences.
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

  let filenameOverride = $state<string | null>(null);
  const filename = $derived(filenameOverride ?? title);
  function setFilename(value: string): void {
    filenameOverride = value;
  }
  let downloadPath = $state(readStoredString("downloadPath"));
  let downloaderFolder = $state(readStoredString("downloaderFolder"));
  let downloaderToken = $state<string | null>(null);
  let checkReason = $state<string | null>(null);
  let checking = $state(false);
  let starting = $state(false);
  let startError = $state<string | null>(null);
  let filenameInput = $state<HTMLInputElement | null>(null);
  let returnFocusTo: Element | null = null;
  let disposed = false;
  // Folder the current token was minted for; editing it voids the token.
  let checkedFolder = $state<string | null>(null);
  let checkGeneration = 0;

  async function runCheck(folder: string): Promise<void> {
    const generation = ++checkGeneration;
    const trimmed = folder.trim();
    if (!trimmed) {
      downloaderToken = null;
      checkedFolder = null;
      checkReason = "no_folder";
      return;
    }
    checking = true;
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
      if (!disposed && generation === checkGeneration) checking = false;
    }
  }

  function handleCheck() {
    if (starting) return;
    writeStoredString("downloaderFolder", downloaderFolder.trim());
    void runCheck(downloaderFolder);
  }

  function handleFolderInput(event: Event) {
    const value = (event.currentTarget as HTMLInputElement).value;
    checkGeneration++;
    // The in-flight check (if any) is now stale and will never clear
    // checking (only the current generation does), so clear it here.
    checking = false;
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

  async function handleStart() {
    if (
      starting ||
      !downloaderToken ||
      checkedFolder !== downloaderFolder.trim() ||
      !downloadPath.trim() ||
      !filename.trim() ||
      !streamUrl
    ) {
      return;
    }
    startError = null;
    starting = true;
    writeStoredString("downloadPath", downloadPath.trim());
    const token = downloaderToken;
    try {
      const mappedSubtitles: SubtitleEntry[] = subtitles.map((sub) => ({
        url: sub.url,
        lang: sub.lang,
        name: null,
        file_id: null,
      }));
      const result = await runDownload({
        token,
        m3u8Url: streamUrl,
        name: filename.trim(),
        downloadPath: downloadPath.trim(),
        mediaId: mediaId ?? media.tmdbId ?? null,
        mediaType: media.mediaType ?? null,
        season: media.season ?? null,
        episode: media.episode ?? null,
        posterPath: media.posterPath ?? null,
        tmdbId: media.tmdbId ?? mediaId ?? null,
        subtitles: mappedSubtitles,
      });
      if (disposed) return;
      if (result.ok) {
        onStarted(result.id ?? "");
        onClose();
        return;
      }
      startError = result.error || t("downloadModal.failedToStart");
    } catch (err) {
      if (!disposed) {
        startError =
          err instanceof Error ? err.message : t("downloadModal.failedToStart");
      }
    } finally {
      if (!disposed) starting = false;
    }
  }

  // While a start is in flight every close path is a no-op; the success
  // branch of handleStart closes via onClose directly (exactly once).
  function requestClose(): void {
    if (starting) return;
    onClose();
  }

  function onOverlayClick(event: MouseEvent) {
    if (event.target === event.currentTarget) requestClose();
  }

  function onDialogKeydown(event: KeyboardEvent) {
    if (event.key !== "Tab") return;
    const dialog = event.currentTarget as HTMLElement;
    const focusable = Array.from(
      dialog.querySelectorAll<HTMLElement>(
        'button, a[href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
      ),
    ).filter(
      (el) =>
        !el.hasAttribute("disabled") && el.getAttribute("aria-hidden") !== "true",
    );
    if (focusable.length === 0) {
      // Everything disabled (e.g. during starting): keep focus on the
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

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      requestClose();
    }
  }

  onMount(() => {
    returnFocusTo = document.activeElement;
    window.addEventListener("keydown", onKeydown);
    // Upstream auto-checks a saved downloader folder when the modal opens.
    if (downloaderFolder.trim()) void runCheck(downloaderFolder);
    void tick().then(() => filenameInput?.focus());
    return () => {
      disposed = true;
      window.removeEventListener("keydown", onKeydown);
    };
  });

  onDestroy(() => {
    disposed = true;
    if (
      returnFocusTo instanceof HTMLElement &&
      returnFocusTo !== document.body &&
      returnFocusTo.isConnected
    ) {
      returnFocusTo.focus();
    }
  });

  const startDisabled = $derived(
    !downloaderToken ||
      checkedFolder !== downloaderFolder.trim() ||
      starting ||
      !downloadPath.trim() ||
      !filename.trim() ||
      !streamUrl,
  );
</script>

{#if open}
  <div
    class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4"
    onclick={onOverlayClick}
    role="presentation"
  >
    <div
      role="dialog"
      aria-modal="true"
      tabindex="-1"
      aria-labelledby="{uid}-title"
      onkeydown={onDialogKeydown}
      class="max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-xl border border-border bg-card shadow-lg"
    >
      <div class="flex items-center justify-between gap-3 border-b border-border px-5 py-3">
        <h2 id="{uid}-title" class="min-w-0 truncate text-base font-semibold">
          {t("downloadModal.title")}: {title}
        </h2>
        <button
          type="button"
          onclick={requestClose}
          disabled={starting}
          data-gamepad-close aria-label={t("common.close")}
          class="shrink-0 inline-flex min-h-8 min-w-8 items-center justify-center rounded-md p-1.5 text-sm text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
        >
          <span aria-hidden="true">×</span>
        </button>
      </div>

      <div class="flex flex-col gap-4 px-5 py-4">
        {#if !streamUrl}
          <p class="text-sm text-muted-foreground" role="status">
            {t("downloadModal.waitingForStream")}
          </p>
        {/if}

        <div>
          <label for="{uid}-filename" class="mb-1.5 block text-sm font-medium">
            Filename
          </label>
          <Input
            id="{uid}-filename"
            bind:ref={filenameInput}
            bind:value={() => filename, setFilename}
            autocomplete="off"
            disabled={starting}
          />
        </div>

        <div>
          <label for="{uid}-download-path" class="mb-1.5 block text-sm font-medium">
            Download folder
          </label>
          <Input
            id="{uid}-download-path"
            bind:value={downloadPath}
            onchange={handleDownloadPathChange}
            placeholder="/home/you/Movies"
            autocomplete="off"
            disabled={starting}
          />
        </div>

        <p class="text-xs text-muted-foreground">
          Format: <span class="font-medium text-foreground">mp4 (with Audio) · best</span>
        </p>

        {#if subtitles.length > 0}
          <p class="text-xs text-muted-foreground">
            {t("downloadModal.subtitles")}:
            {subtitles.map((s) => (s.lang || "?").toUpperCase()).join(" · ")}
          </p>
        {/if}

        <div class="rounded-lg border border-border p-3">
          <p class="text-sm font-medium">{t("downloadModal.setup.title")}</p>
          {#if downloaderToken}
            <p class="mt-1.5 text-sm" role="status">
              {t("downloadModal.ready.found")}
            </p>
            <p class="mt-1 break-all text-xs text-muted-foreground">
              {checkedFolder}
            </p>
            <div class="mt-2 flex items-center gap-2">
              <span class="text-xs text-muted-foreground">
                {t("downloadModal.ready.wrongFolder")}
              </span>
              <Button
                variant="ghost"
                size="xs"
                disabled={starting}
                onclick={() => {
                  if (starting) return;
                  downloaderToken = null;
                  checkedFolder = null;
                  checkReason = null;
                }}
              >
                {t("downloadModal.ready.change")}
              </Button>
            </div>
          {:else}
            <div class="mt-2">
              <label for="{uid}-downloader-folder" class="mb-1.5 block text-xs font-medium text-muted-foreground">
                Video downloader folder
              </label>
              <div class="flex items-center gap-2">
                <Input
                  id="{uid}-downloader-folder"
                  bind:value={downloaderFolder}
                  oninput={handleFolderInput}
                  placeholder="/path/to/downloader"
                  autocomplete="off"
                  disabled={starting}
                />
                <Button
                  variant="secondary"
                  size="sm"
                  onclick={handleCheck}
                  disabled={checking || starting || !downloaderFolder.trim()}
                >
                  {checking ? t("downloadModal.setup.checking") : "Check downloader"}
                </Button>
              </div>
            </div>
            {#if checking}
              <p class="mt-2 text-xs text-muted-foreground" role="status">
                {t("downloadModal.setup.checking")}
              </p>
            {:else if checkReason}
              <p class="mt-2 text-sm text-destructive">{reasonMessage(checkReason)}</p>
            {:else}
              <p class="mt-2 text-xs text-muted-foreground">
                Not checked yet. Check the downloader folder to enable downloading.
              </p>
            {/if}
          {/if}
        </div>

        {#if startError}
          <p class="text-sm text-destructive" role="alert">{startError}</p>
        {/if}

        <div class="flex items-center justify-end gap-2">
          <Button variant="ghost" onclick={requestClose} disabled={starting}>
            {t("downloadModal.cancel")}
          </Button>
          <Button onclick={handleStart} disabled={startDisabled}>
            {starting
              ? t("downloadModal.ready.startingEllipsis")
              : t("downloadModal.ready.startDownload")}
          </Button>
        </div>
      </div>
    </div>
  </div>
{/if}
