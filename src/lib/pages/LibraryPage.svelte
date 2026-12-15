<script lang="ts">
  import { imgUrl } from "$lib/tmdb";
  import { getWatchedMap } from "$lib/progress";
  import {
    getContinueWatching,
    getHistory,
    getLibrarySort,
    getSaved,
    removeHistory,
    toggleSaved,
    type ContinueItem,
    type HistoryEntry,
    type SavedEntry,
  } from "$lib/library";
  import { localeState, t } from "$lib/i18n";

  let {
    onOpenMedia,
  }: {
    onOpenMedia: (m: { mediaType: "movie" | "tv"; id: number | string }) => void;
  } = $props();

  let continueItems = $state<ContinueItem[]>(getContinueWatching());
  let savedItems = $state<SavedEntry[]>(getSaved());
  let sortMode = $state(getLibrarySort());
  let historyItems = $state<HistoryEntry[]>(getHistory());
  let watched = $state(getWatchedMap());

  function refresh() {
    continueItems = getContinueWatching();
    savedItems = getSaved();
    sortMode = getLibrarySort();
    historyItems = getHistory();
    watched = getWatchedMap();
  }

  function removeSaved(entry: SavedEntry) {
    toggleSaved(globalThis.localStorage, entry.media_type, entry.id);
    refresh();
  }

  function removeFromHistory(entry: HistoryEntry) {
    removeHistory(globalThis.localStorage, entry);
    refresh();
  }

  function savedWatched(entry: SavedEntry): boolean {
    if (entry.media_type === "movie") return !!watched["movie_" + entry.id];
    const prefix = "tv_" + entry.id + "_s";
    return Object.keys(watched).some((k) => k.startsWith(prefix));
  }

  function formatDate(ts: number): string {
    return new Date(ts).toLocaleDateString(localeState.current, {
      year: "numeric",
      month: "short",
      day: "numeric",
    });
  }
</script>

<div>
  <h1 id="library-heading" tabindex="-1" class="rounded text-2xl font-semibold outline-none focus-visible:ring-2 focus-visible:ring-ring">{t("library.title")}</h1>
  <p class="mt-1 text-sm text-muted-foreground">{t("library.subtitle")}</p>

  {#if continueItems.length > 0}
    <section class="mt-8">
      <h2 class="text-lg font-medium">{t("library.continueWatching")}</h2>
      <div class="mt-3 grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5">
        {#each continueItems as item (item.mediaType + "_" + item.id + "_" + item.season + "_" + item.episode)}
          <button
            type="button"
            onclick={() => onOpenMedia({ mediaType: item.mediaType, id: item.id })}
            class="text-left outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-lg"
          >
            <article>
              {#if item.posterPath}
                <img
                  src={imgUrl(item.posterPath, "w500")}
                  alt={item.title}
                  loading="lazy"
                  class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                />
              {:else}
                <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
              {/if}
              <p class="mt-2 truncate text-sm font-medium">{item.title}</p>
              <p class="text-xs text-muted-foreground">
                {#if item.mediaType === "tv"}
                  S{item.season}E{item.episode}{item.episodeName ? " · " + item.episodeName : ""} · {item.pct}%
                {:else}
                  {item.pct}%
                {/if}
              </p>
              <span class="mt-1.5 block h-1 overflow-hidden rounded bg-muted">
                <span class="block h-full bg-primary" style:width={Math.min(item.pct, 100) + "%"}></span>
              </span>
            </article>
          </button>
        {/each}
      </div>
    </section>
  {/if}

  {#if savedItems.length > 0}
    <section class="mt-8">
      <h2 class="text-lg font-medium">
        {t("library.watchlist", { count: savedItems.length })}
        {#if sortMode !== "manual"}
          <span class="ml-2.5 text-xs font-normal text-muted-foreground">
            {t("library.sort." + sortMode)}
          </span>
        {/if}
      </h2>
      <div class="mt-3 grid grid-cols-2 gap-4 sm:grid-cols-3 lg:grid-cols-4 xl:grid-cols-5">
        {#each savedItems as entry (entry.media_type + "_" + entry.id)}
          <article>
            <button
              type="button"
              onclick={() => onOpenMedia({ mediaType: entry.media_type, id: entry.id })}
              class="w-full text-left outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-lg"
            >
              {#if entry.poster_path}
                <img
                  src={imgUrl(entry.poster_path, "w500")}
                  alt={entry.title}
                  loading="lazy"
                  class="aspect-[2/3] w-full rounded-lg bg-muted object-cover"
                />
              {:else}
                <div class="aspect-[2/3] w-full rounded-lg bg-muted" aria-hidden="true"></div>
              {/if}
              <p class="mt-2 truncate text-sm font-medium">{entry.title}</p>
              <p class="text-xs text-muted-foreground">
                {entry.year}{entry.vote_average && entry.vote_average > 0 ? " · ★ " + entry.vote_average.toFixed(1) : ""}
              </p>
            </button>
            <div class="mt-1 flex items-center gap-2">
              {#if savedWatched(entry)}
                <span class="rounded-full bg-primary px-1.5 py-0.5 text-[10px] font-semibold text-primary-foreground">✓ {t("tv.player.watched")}</span>
              {/if}
              <button
                type="button"
                onclick={() => removeSaved(entry)}
                aria-label={t("library.removeSaved", { title: entry.title })}
                class="rounded px-1.5 py-0.5 text-xs text-muted-foreground outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
              >
                {t("library.remove")}
              </button>
            </div>
          </article>
        {/each}
      </div>
    </section>
  {/if}

  {#if historyItems.length > 0}
    <section class="mt-8">
      <h2 class="text-lg font-medium">{t("library.watchHistory")}</h2>
      <div class="mt-3 flex flex-col gap-1.5">
        {#each historyItems as entry (entry.media_type + "_" + entry.id + "_" + entry.season + "_" + entry.episode + "_" + entry.watchedAt)}
          {@const pk = entry.media_type === "movie" ? "movie_" + entry.id : "tv_" + entry.id + "_s" + entry.season + "e" + entry.episode}
          <div class="flex items-center gap-3 rounded-lg border border-border bg-card px-3 py-2">
            <button
              type="button"
              onclick={() => onOpenMedia({ mediaType: entry.media_type, id: entry.id })}
              class="flex min-w-0 flex-1 items-center gap-3 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring rounded"
            >
              {#if entry.poster_path}
                <img src={imgUrl(entry.poster_path, "w92")} alt="" loading="lazy" class="h-14 w-10 shrink-0 rounded bg-muted object-cover" />
              {:else}
                <span class="h-14 w-10 shrink-0 rounded bg-muted" aria-hidden="true"></span>
              {/if}
              <span class="min-w-0 flex-1">
                <span class="flex items-center gap-1.5 text-sm font-medium">
                  <span class="truncate">{entry.title}</span>
                  {#if watched[pk]}<span aria-hidden="true">✓</span>{/if}
                </span>
                <span class="block text-xs text-muted-foreground">
                  {#if entry.media_type === "tv" && entry.season != null && entry.episode != null}
                    S{entry.season}E{entry.episode}{entry.episodeName ? " · " + entry.episodeName + " · " : " · "}
                  {/if}
                  {formatDate(entry.watchedAt)}
                </span>
              </span>
              <span class="shrink-0 rounded-full bg-muted px-2 py-0.5 text-[10px] font-semibold text-muted-foreground">
                {entry.media_type === "tv" ? t("common.series") : t("common.movie")}
              </span>
            </button>
            <button
              type="button"
              onclick={() => removeFromHistory(entry)}
              aria-label={t("library.removeFromHistory")}
              title={t("library.removeFromHistory")}
              class="shrink-0 rounded px-2 py-1 text-sm text-muted-foreground outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
            >
              <span aria-hidden="true">✕</span>
            </button>
          </div>
        {/each}
      </div>
    </section>
  {/if}

  {#if historyItems.length === 0 && savedItems.length === 0}
    <div class="mt-16 flex flex-col items-center gap-3 text-center">
      <span class="text-4xl" aria-hidden="true">👁</span>
      <h3 class="text-lg font-medium">{t("library.emptyTitle")}</h3>
      <p class="max-w-sm text-sm text-muted-foreground">{t("library.emptyText")}</p>
    </div>
  {/if}
</div>
