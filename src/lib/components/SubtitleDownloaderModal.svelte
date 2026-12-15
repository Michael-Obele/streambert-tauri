<script lang="ts">
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import WyzieKeyModal from "$lib/components/WyzieKeyModal.svelte";
  import { t } from "$lib/i18n";
  import {
    deleteSubtitleFile,
    downloadSubtitlesForFile,
    searchSubtitles,
    secureGet,
    type DownloadedSubtitle,
    type SubtitleSearchResultItem,
  } from "$lib/api";

  // Port of upstream SubtitleDownloaderModal.jsx (file-context retroactive
  // downloads) adapted to this codebase: same search/selection/download
  // flow, plus a stream context for detail pages (upstream has no streaming
  // modal; subs save beside a derived path in the downloads folder).
  export type SubtitleModalContext =
    | { kind: "stream"; title: string; tmdbId: number | string; mediaType: "movie" | "tv"; season?: number | null; episode?: number | null }
    | {
        kind: "file";
        entryId?: string | null;
        filePath: string;
        title: string;
        tmdbId?: number | string | null;
        mediaType?: string | null;
        season?: number | null;
        episode?: number | null;
        existingSubtitles?: Array<{ lang: string; path: string; file_id?: unknown; source?: string | null; release?: string | null }>;
      };

  let {
    open,
    context,
    onClose,
    onDownloaded,
    onSubtitleDeleted,
  }: {
    open: boolean;
    context: SubtitleModalContext;
    onClose: () => void;
    onDownloaded?: (paths: DownloadedSubtitle[]) => void;
    onSubtitleDeleted?: (path: string) => void;
  } = $props();

  const SUBTITLE_LANGUAGES = [
    { code: "en", label: "English" },
    { code: "de", label: "German" },
    { code: "fr", label: "French" },
    { code: "es", label: "Spanish" },
    { code: "it", label: "Italian" },
    { code: "pt", label: "Portuguese" },
    { code: "nl", label: "Dutch" },
    { code: "pl", label: "Polish" },
    { code: "ru", label: "Russian" },
    { code: "ja", label: "Japanese" },
    { code: "ko", label: "Korean" },
    { code: "zh-CN", label: "Chinese" },
    { code: "ar", label: "Arabic" },
    { code: "tr", label: "Turkish" },
    { code: "sv", label: "Swedish" },
    { code: "da", label: "Danish" },
    { code: "cs", label: "Czech" },
    { code: "hu", label: "Hungarian" },
  ];

  function readStoredString(key: string): string {
    try {
      const raw = localStorage.getItem("streambert_" + key);
      const parsed: unknown = raw ? JSON.parse(raw) : null;
      return typeof parsed === "string" ? parsed : "";
    } catch {
      return "";
    }
  }

  function stripTags(text: string): string {
    return text.replace(/<[^>]+>/g, "");
  }

  let subdlKey = $state<string | null>(null);
  let wyzieKey = $state<string | null>(null);
  let keysLoaded = $state(false);
  let langFilter = $state(readStoredString("subtitleLang") || "en");
  let results = $state<SubtitleSearchResultItem[] | null>(null);
  let searching = $state(false);
  let searchError = $state<string | null>(null);
  let selected = $state<SubtitleSearchResultItem[]>([]);
  let downloading = $state(false);
  let busyFileIds = $state<string[]>([]);
  let dlError = $state<string | null>(null);
  let done = $state(false);
  let doneTimer: ReturnType<typeof setTimeout> | undefined;
  let deletingPath = $state<string | null>(null);
  let pendingDeletePath = $state<string | null>(null);
  // Snapshot at open: later parent refreshes reload via loadDownloads +
  // onDownloaded merges below rather than re-deriving from props.
  const initialExisting = untrack(() =>
    context.kind === "file" ? (context.existingSubtitles ?? []) : [],
  );
  let existingList = $state(
    initialExisting.map((s) => ({
      lang: s.lang,
      path: s.path,
      file_id: s.file_id ?? null,
      source: s.source ?? null,
      release: s.release ?? null,
    })),
  );
  let showWyzie = $state(false);
  let searchGeneration = 0;
  let disposed = false;

  // Snapshot at open: all actions below use this copy, never live props
  // after await points (parent may re-render with a newer context).
  const snapshot = untrack(() => context);
  const title = snapshot.title;
  const targetFilePath = (() => {
    if (snapshot.kind === "file") return snapshot.filePath;
    const folder = readStoredString("downloadPath").trim().replace(/\/$/, "");
    if (!folder) return "";
    const base = snapshot.title.replace(/[\\/:*?"<>|]/g, "").trim() || "subtitle";
    const suffix =
      snapshot.mediaType === "tv" && snapshot.season != null && snapshot.episode != null
        ? ".S" + snapshot.season + "E" + snapshot.episode
        : "";
    return folder + "/" + base + suffix + ".mkv";
  })();

  const existingFileIds = $derived(
    new Set(existingList.map((s) => (s.file_id ? String(s.file_id) : "")).filter(Boolean)),
  );
  const existingLangs = $derived(new Set(existingList.map((s) => (s.lang || "").toLowerCase())));

  function alreadyHave(r: SubtitleSearchResultItem): boolean {
    const lang = (r.language || "").replace(/[^a-z0-9_-]/gi, "").toLowerCase();
    return r.file_id ? existingFileIds.has(String(r.file_id)) : existingLangs.has(lang);
  }

  function isSelected(r: SubtitleSearchResultItem): boolean {
    return selected.some((s) => s.file_id === r.file_id);
  }

  function toggleSelected(r: SubtitleSearchResultItem) {
    if (alreadyHave(r) || downloading) return;
    selected = isSelected(r) ? selected.filter((s) => s.file_id !== r.file_id) : [...selected, r];
  }

  async function doSearch(lang: string) {
    const generation = ++searchGeneration;
    const tmdbId = snapshot.tmdbId;
    if (!tmdbId) return;
    searching = true;
    searchError = null;
    results = null;
    try {
      const res = await searchSubtitles({
        tmdbId,
        mediaType: snapshot.kind === "stream" ? snapshot.mediaType : (snapshot.mediaType ?? null),
        season: snapshot.season ?? null,
        episode: snapshot.episode ?? null,
        languages: lang || "",
        subdlApiKey: subdlKey || undefined,
        wyzieApiKey: wyzieKey || undefined,
      });
      if (disposed || generation !== searchGeneration) return;
      if (!res.ok) {
        searchError = res.error || t("subtitleModal.searchFailed");
        results = [];
      } else {
        results = res.results ?? [];
      }
    } catch (err) {
      if (disposed || generation !== searchGeneration) return;
      searchError = err instanceof Error ? err.message : t("subtitleModal.searchFailed");
      results = [];
    } finally {
      if (!disposed && generation === searchGeneration) searching = false;
    }
  }

  async function handleDownload() {
    if (!selected.length || !targetFilePath || downloading) return;
    downloading = true;
    const batchIds = new Set(selected.map((s) => s.file_id));
    busyFileIds = selected.map((s) => String(s.file_id));
    dlError = null;
    try {
      const res = await downloadSubtitlesForFile({
        filePath: targetFilePath,
        selectedSubs: selected.map((r) => ({
          fileId: r.file_id,
          directUrl: r.direct_url ?? null,
          language: r.language,
          release: r.release,
          fileName: r.file_name,
          viaSubdl: !!r.via_subdl,
          viaWyzie: !!r.via_wyzie,
        })),
      });
      if (disposed) return;
      if (res.ok && res.subtitlePaths && res.subtitlePaths.length > 0) {
        const paths = res.subtitlePaths;
        existingList = [
          ...existingList,
          ...paths
            .filter((p) => !existingList.some((e) => e.path === p.path))
            .map((p) => ({ lang: p.lang, path: p.path, file_id: p.file_id ?? null, source: p.source ?? null, release: p.release ?? null })),
        ];
        onDownloaded?.(paths);
        done = true;
        doneTimer = setTimeout(() => {
          if (disposed) return;
          done = false;
          selected = selected.filter((s) => !batchIds.has(s.file_id));
        }, 1500);
      } else {
        dlError = res.error || t("subtitleModal.noneSaved");
      }
    } catch (err) {
      if (!disposed) dlError = err instanceof Error ? err.message : t("subtitleModal.noneSaved");
    } finally {
      if (!disposed) {
        downloading = false;
        busyFileIds = [];
      }
    }
  }

  async function confirmDeleteSub(path: string) {
    deletingPath = path;
    try {
      const downloadId = snapshot.kind === "file" ? (snapshot.entryId ?? null) : null;
      const res = await deleteSubtitleFile({ downloadId, subtitlePath: path });
      if (disposed) return;
      if (!res.ok) {
        dlError = res.error || "Could not delete subtitle.";
        return;
      }
      pendingDeletePath = null;
      existingList = existingList.filter((s) => s.path !== path);
      onSubtitleDeleted?.(path);
    } catch (err) {
      if (!disposed) dlError = err instanceof Error ? err.message : "Could not delete subtitle.";
    } finally {
      if (!disposed) deletingPath = null;
    }
  }

  function tryClose() {
    if (downloading) return;
    onClose();
  }

  function onOverlayClick(event: MouseEvent) {
    if (event.target === event.currentTarget) tryClose();
  }

  function onKeydown(event: KeyboardEvent) {
    if (showWyzie) return;
    if (event.key === "Escape") tryClose();
  }

  // Finding 4: Tab trap within this dialog only (gated off while the
  // Wyzie child modal is topmost). Pattern from DownloadsPage delete dialog.
  function onDialogKeydown(event: KeyboardEvent) {
    if (showWyzie || event.key !== "Tab") return;
    const dialog = event.currentTarget as HTMLElement;
    const focusable = Array.from(
      dialog.querySelectorAll<HTMLElement>('button, a[href], input, select, [tabindex]:not([tabindex="-1"])'),
    ).filter((el) => !el.hasAttribute("disabled"));
    if (focusable.length === 0) {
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

  let closeButton = $state<HTMLButtonElement | null>(null);
  let dialogEl = $state<HTMLDivElement | null>(null);
  function captureDialog(node: HTMLDivElement) {
    dialogEl = node;
    return () => {
      if (dialogEl === node) dialogEl = null;
    };
  }

  function onWyzieDone(key: string) {
    showWyzie = false;
    wyzieKey = key;
    void doSearch(langFilter);
    // The invoker ("Add Wyzie key") unmounts with the no-key banner when
    // the saved key lands; keep focus inside this dialog instead of body.
    void tick().then(() => {
      if (closeButton) closeButton.focus();
      else dialogEl?.focus();
    });
  }
  function captureClose(node: HTMLButtonElement) {
    closeButton = node;
    return () => {
      if (closeButton === node) closeButton = null;
    };
  }
  let returnFocusTo: Element | null = null;

  onMount(() => {
    returnFocusTo = document.activeElement;
    window.addEventListener("keydown", onKeydown);
    void tick().then(() => closeButton?.focus());
    void (async () => {
      try {
        const [subdl, wyzie] = await Promise.all([
          secureGet("subdlKey").catch(() => null),
          secureGet("wyzieKey").catch(() => null),
        ]);
        if (disposed) return;
        subdlKey = subdl || "";
        wyzieKey = wyzie || "";
        keysLoaded = true;
        if (subdlKey || wyzieKey) void doSearch(langFilter);
      } catch {
        if (!disposed) keysLoaded = true;
      }
    })();
    return () => window.removeEventListener("keydown", onKeydown);
  });

  onDestroy(() => {
    disposed = true;
    searchGeneration++;
    if (doneTimer) clearTimeout(doneTimer);
    if (
      returnFocusTo instanceof HTMLElement &&
      returnFocusTo !== document.body &&
      returnFocusTo.isConnected
    ) {
      returnFocusTo.focus();
    }
  });
</script>

{#if open}
  <div
    class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4"
    onclick={onOverlayClick}
    role="presentation"
  >
    <div
      role="dialog"
      {@attach captureDialog}
      aria-modal="true"
      tabindex="-1"
      aria-label={t("subtitleModal.title", { name: title })}
      onkeydown={onDialogKeydown}
      class="flex max-h-[85vh] w-full max-w-xl flex-col overflow-hidden rounded-xl border border-border bg-card shadow-lg"
    >
      <div class="flex items-center justify-between gap-4 px-5 py-3">
        <p class="min-w-0 truncate text-sm font-semibold">{t("subtitleModal.title", { name: title })}</p>
        <button
          type="button"
          {@attach captureClose}
          onclick={tryClose}
          disabled={downloading}
          data-gamepad-close aria-label={t("common.close")}
          class="shrink-0 inline-flex min-h-8 min-w-8 items-center justify-center rounded-md p-1.5 text-sm text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
        >
          <span aria-hidden="true">×</span>
        </button>
      </div>

      {#if existingList.length > 0}
        <div class="border-y border-border px-5 py-3">
          <p class="text-[11px] font-bold tracking-wider text-muted-foreground uppercase">
            {t("subtitleModal.downloaded")}
          </p>
          <ul class="mt-2 flex flex-col gap-1.5">
            {#each existingList as sub (sub.path)}
              <li class="flex items-center gap-2 rounded-lg border border-border px-2.5 py-1.5 text-xs">
                <span class="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-bold text-emerald-300 uppercase">
                  {(sub.lang || "?").toUpperCase()}
                </span>
                {#if sub.source}
                  <span class="rounded px-1.5 py-0.5 text-[9px] font-bold uppercase {sub.source === "subdl" ? "bg-blue-500/15 text-blue-300" : "bg-purple-500/15 text-purple-300"}">
                    {sub.source === "subdl" ? "SubDL" : "Wyzie"}
                  </span>
                {/if}
                <span class="min-w-0 flex-1 truncate" title={sub.release || sub.path}>
                  {sub.release || sub.path.split(/[\/]/).pop()}
                </span>
                <span class="shrink-0 text-muted-foreground" title={sub.path}>
                  .{sub.path.split(".").pop()}
                </span>
                {#if pendingDeletePath === sub.path}
                  <span class="flex shrink-0 items-center gap-1">
                    <span class="text-destructive">
                      {sub.release
                        ? t("subtitleModal.confirmDeleteWithRelease", { lang: (sub.lang || "?").toUpperCase(), release: sub.release })
                        : t("subtitleModal.confirmDelete", { lang: (sub.lang || "?").toUpperCase() })}
                    </span>
                    <button
                      type="button"
                      disabled={deletingPath === sub.path}
                      onclick={() => void confirmDeleteSub(sub.path)}
                      class="rounded bg-destructive px-1.5 py-0.5 font-semibold text-white outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                    >
                      {t("subtitleModal.deleteFile")}
                    </button>
                    <button
                      type="button"
                      onclick={() => (pendingDeletePath = null)}
                      class="rounded px-1.5 py-0.5 text-muted-foreground outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
                    >
                      {t("common.close")}
                    </button>
                  </span>
                {:else}
                  <button
                    type="button"
                    disabled={deletingPath === sub.path}
                    onclick={() => (pendingDeletePath = sub.path)}
                    aria-label={t("subtitleModal.deleteFile")}
                    title={t("subtitleModal.deleteFile")}
                    class="shrink-0 rounded px-1.5 py-0.5 text-muted-foreground outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
                  >
                    <span aria-hidden="true">{deletingPath === sub.path ? "…" : "✕"}</span>
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        </div>
      {/if}

      <div class="flex items-center gap-2 border-b border-border px-4 py-2.5">
        <label for="subtitle-lang-select" class="text-xs text-muted-foreground">
          {t("subtitleModal.downloadMore")}
        </label>
        <select
          id="subtitle-lang-select"
          value={langFilter}
          onchange={(e) => {
            const v = (e.currentTarget as HTMLSelectElement).value;
            langFilter = v;
            try {
              localStorage.setItem("streambert_subtitleLang", JSON.stringify(v));
            } catch {}
            void doSearch(v);
          }}
          class="rounded-md border border-border bg-transparent px-2 py-1 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="">{t("subtitleModal.allLanguages")}</option>
          {#each SUBTITLE_LANGUAGES as l (l.code)}
            <option value={l.code}>{l.label}</option>
          {/each}
        </select>
        <button
          type="button"
          disabled={searching || downloading}
          onclick={() => void doSearch(langFilter)}
          class="rounded-md px-2 py-1 text-xs text-muted-foreground outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
        >
          {searching ? "…" : t("subtitleModal.refresh")}
        </button>
        {#if selected.length > 0}
          <span class="ml-auto text-xs text-muted-foreground">
            {t("subtitleModal.selected", { n: selected.length })}
          </span>
        {/if}
      </div>

      <div class="min-h-40 flex-1 overflow-y-auto">
        {#if keysLoaded && !subdlKey && !wyzieKey}
          <div class="m-4 flex flex-col gap-2 rounded-lg border border-border p-3 text-sm">
            <p>{stripTags(t("subtitleModal.noApiKey"))}</p>
            <Button variant="secondary" class="self-start" onclick={() => (showWyzie = true)}>
              Add Wyzie key
            </Button>
          </div>
        {/if}
        {#if searching}
          <p role="status" class="p-6 text-center text-sm text-muted-foreground">
            {t("subtitleModal.searching")}
          </p>
        {:else if searchError}
          <div class="p-5" role="alert">
            <p class="text-sm text-destructive">⚠ {searchError}</p>
            <Button variant="secondary" class="mt-3" onclick={() => void doSearch(langFilter)}>
              {t("subtitleModal.refresh")}
            </Button>
          </div>
        {:else if results && results.length === 0}
          <p class="p-5 text-center text-sm text-muted-foreground">
            {t("subtitleModal.noneFound")}
          </p>
        {:else if results}
          <ul class="flex flex-col">
            {#each results as r (r.file_id)}
              {@const have = alreadyHave(r)}
              {@const checked = isSelected(r)}
              {@const busy = busyFileIds.includes(String(r.file_id))}
              <li class="border-b border-border">
                <label
                  class="flex items-start gap-2.5 px-4 py-2 {have ? "opacity-45" : "cursor-pointer hover:bg-muted/60"} {checked && !have ? "bg-primary/10" : ""}"
                >
                  <input
                    type="checkbox"
                    checked={checked}
                    disabled={have || busy || downloading}
                    onchange={() => toggleSelected(r)}
                    class="mt-0.5 shrink-0"
                  />
                  <span class="min-w-0 flex-1">
                    <span class="flex flex-wrap items-center gap-1.5">
                      <span class="rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-bold text-emerald-300 uppercase">
                        {r.language}
                      </span>
                      <span class="rounded px-1.5 py-0.5 text-[9px] font-bold uppercase {r.via_subdl ? "bg-blue-500/15 text-blue-300" : "bg-purple-500/15 text-purple-300"}">
                        {r.via_subdl ? "SubDL" : "Wyzie"}
                      </span>
                      {#if have}
                        <span class="text-[10px] text-muted-foreground italic">{t("subtitleModal.alreadyDownloaded")}</span>
                      {/if}
                      {#if r.hearing_impaired}
                        <span title={t("subtitleModal.hearingImpaired")} class="text-muted-foreground">♿</span>
                      {/if}
                      {#if r.ai_translated}
                        <span title={t("subtitleModal.aiTranslated")} class="text-muted-foreground">🤖</span>
                      {/if}
                      {#if busy}
                        <span class="text-[10px] text-muted-foreground">{t("subtitleModal.downloading")}</span>
                      {/if}
                    </span>
                    <span class="block truncate text-xs" title={r.release || r.file_name}>
                      {r.release || r.file_name || t("subtitleModal.langSubtitle", { lang: (r.language || "").toUpperCase() })}
                    </span>
                    <span class="block text-[11px] text-muted-foreground">
                      {t("subtitleModal.uploaderDownloads", { uploader: r.uploader || "", downloads: (r.download_count || 0).toLocaleString() })}
                    </span>
                  </span>
                </label>
              </li>
            {/each}
          </ul>
        {/if}
      </div>

      <div class="flex items-center gap-3 border-t border-border px-5 py-3">
        {#if done}
          <span class="text-sm font-semibold text-green-400" role="status">{t("subtitleModal.savedOk")}</span>
        {:else}
          <Button
            disabled={downloading || selected.length === 0 || !targetFilePath}
            onclick={handleDownload}
          >
            {downloading
              ? t("subtitleModal.downloading")
              : selected.length > 0
                ? t("subtitleModal.downloadCount", { n: selected.length })
                : t("subtitleModal.selectAbove")}
          </Button>
          {#if !targetFilePath}
            <span class="text-xs text-destructive">
              {snapshot.kind === "file" ? t("subtitleModal.noFilePath") : "Set a downloads folder first"}
            </span>
          {/if}
          {#if dlError}
            <span class="text-xs text-destructive" role="alert">⚠ {dlError}</span>
          {/if}
        {/if}
        <span class="flex-1"></span>
        <Button variant="ghost" onclick={tryClose} disabled={downloading}>
          {t("subtitleModal.close")}
        </Button>
      </div>
    </div>
  </div>

  {#if showWyzie}
    <WyzieKeyModal
      onDone={onWyzieDone}
      onSkip={() => (showWyzie = false)}
    />
  {/if}
{/if}
