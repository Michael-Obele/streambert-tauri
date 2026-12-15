<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { t } from "$lib/i18n";
  import { openExternal, playerOpen, playerClose, playerSetBounds, onPlayerReady } from "$lib/api";
  import { Button } from "$lib/components/ui/button/index.js";

  let {
    trailerKey,
    title,
    label = "Trailer",
    onClose,
  }: {
    trailerKey: string;
    title: string;
    label?: string;
    onClose: () => void;
  } = $props();

  let closeButton = $state<HTMLButtonElement | null>(null);
  function captureClose(node: HTMLButtonElement) {
    closeButton = node;
    return () => {
      if (closeButton === node) closeButton = null;
    };
  }
  let returnFocusTo: Element | null = null;
  let watchError = $state<string | null>(null);
  let trailerStatus = $state<"loading" | "ready" | "error">("loading");
  let trailerError = $state<string | null>(null);
  let trailerContainerEl = $state<HTMLDivElement | null>(null);
  let opened = false;
  let openGeneration = 0;
  let openedRustGeneration: number | null = null;
  let disposed = false;
  let readyTimer: ReturnType<typeof setTimeout> | undefined;
  let boundsTimer: ReturnType<typeof setTimeout> | undefined;

  function clearReadyTimer() {
    if (readyTimer) {
      clearTimeout(readyTimer);
      readyTimer = undefined;
    }
  }

  async function closeTrailerPlayer() {
    // Always invalidate in-flight opens first, even when not yet opened, so
    // a pending playerOpen continuation cannot take ownership afterwards.
    openGeneration++;
    if (!opened) return;
    opened = false;
    const rustGeneration = openedRustGeneration;
    openedRustGeneration = null;
    clearReadyTimer();
    if (boundsTimer) {
      clearTimeout(boundsTimer);
      boundsTimer = undefined;
    }
    try {
      await playerClose(rustGeneration ?? undefined);
    } catch {}
  }

  async function openTrailerPlayer() {
    const generation = ++openGeneration;
    trailerStatus = "loading";
    trailerError = null;
    await tick();
    if (disposed || generation !== openGeneration) return;
    const rect = trailerContainerEl?.getBoundingClientRect();
    const bounds =
      rect && rect.width > 0
        ? { x: rect.left, y: rect.top, width: rect.width, height: rect.height }
        : { x: 0, y: 0, width: 640, height: 360 };
    try {
      // Single player webview: Rust player_open closes any existing player
      // first, so opening the trailer replaces a playing movie/TV player.
      const rustGeneration = await playerOpen({
        sourceId: "trailer",
        url: "https://www.youtube-nocookie.com/embed/" + encodeURIComponent(trailerKey) + "?autoplay=1&rel=0",
        userAgent: null,
        bounds,
      });
      if (disposed || generation !== openGeneration) {
        // Closed/superseded while the native open was in flight: close the
        // orphan player instead of marking a gone component as opened.
        try {
          await playerClose(rustGeneration);
        } catch {}
        return;
      }
      opened = true;
      openedRustGeneration = rustGeneration;
      clearReadyTimer();
      readyTimer = setTimeout(() => {
        if (generation !== openGeneration || disposed) return;
        if (opened && trailerStatus === "loading") {
          void closeTrailerPlayer();
          trailerStatus = "error";
          trailerError = "Trailer player did not become ready. Use the YouTube button below.";
        }
      }, 20000);
    } catch {
      if (disposed || generation !== openGeneration) return;
      trailerStatus = "error";
      trailerError = "Could not open the trailer player. Use the YouTube button below.";
    }
  }

  function trackTrailerBounds(node: HTMLDivElement) {
    const update = () => {
      if (!opened) return;
      const rect = node.getBoundingClientRect();
      if (rect.width <= 0) return;
      const bounds = { x: rect.left, y: rect.top, width: rect.width, height: rect.height };
      if (boundsTimer) clearTimeout(boundsTimer);
      boundsTimer = setTimeout(() => {
        if (opened) void playerSetBounds(bounds).catch(() => {});
      }, 120);
    };
    const observer = new ResizeObserver(update);
    observer.observe(node);
    window.addEventListener("resize", update);
    return {
      destroy() {
        observer.disconnect();
        window.removeEventListener("resize", update);
      },
    };
  }

  async function watchTrailer() {
    watchError = null;
    await closeTrailerPlayer();
    try {
      await openExternal("https://www.youtube.com/watch?v=" + encodeURIComponent(trailerKey));
    } catch {
      watchError = "Could not open YouTube. Try again.";
    }
  }

  function onOverlayClick(event: MouseEvent) {
    if (event.target === event.currentTarget) onClose();
  }

  function onDialogKeydown(event: KeyboardEvent) {
    if (event.key !== "Tab") return;
    const dialog = event.currentTarget as HTMLElement;
    const focusable = Array.from(
      dialog.querySelectorAll<HTMLElement>('button, a[href], [tabindex]:not([tabindex="-1"])'),
    ).filter((el) => !el.hasAttribute("disabled"));
    if (focusable.length === 0) return;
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
      onClose();
    }
  }

  onMount(() => {
    returnFocusTo = document.activeElement;
    window.addEventListener("keydown", onKeydown);
    let unlistenReady: (() => void) | null = null;
    void onPlayerReady((payload) => {
      if (payload.sourceId === "trailer" && opened && trailerStatus === "loading") {
        clearReadyTimer();
        trailerStatus = "ready";
      }
    }).then((unlisten) => {
      if (disposed) unlisten();
      else unlistenReady = unlisten;
    }).catch(() => {});
    void openTrailerPlayer();
    void tick().then(() => closeButton?.focus());
    return () => {
      disposed = true;
      openGeneration++;
      window.removeEventListener("keydown", onKeydown);
      unlistenReady?.();
      void closeTrailerPlayer();
    };
  });

  onDestroy(() => {
    disposed = true;
    openGeneration++;
    void closeTrailerPlayer();
    if (
      returnFocusTo instanceof HTMLElement &&
      returnFocusTo !== document.body &&
      returnFocusTo.isConnected
    ) {
      returnFocusTo.focus();
    }
  });
</script>

<div
  class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4"
  onclick={onOverlayClick}
  role="presentation"
>
  <div
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    aria-label={title + " \u2014 " + label}
    onkeydown={onDialogKeydown}
    class="w-full max-w-3xl overflow-hidden rounded-xl border border-border bg-card shadow-lg"
  >
    <div class="flex items-center justify-between gap-4 px-4 py-3">
      <p class="min-w-0 truncate text-sm font-medium">{title} — {label}</p>
      <button
        type="button"
        {@attach captureClose}
        onclick={onClose}
        data-gamepad-close aria-label={t("common.close")}
        class="shrink-0 inline-flex min-h-8 min-w-8 items-center justify-center rounded-md p-1.5 text-sm text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
      >
        <span aria-hidden="true">×</span>
      </button>
    </div>
    <div class="px-4 pb-5 pt-1">
      <div
        bind:this={trailerContainerEl}
        {@attach trackTrailerBounds}
        data-testid="trailer-container"
        class="relative flex aspect-video w-full items-center justify-center overflow-hidden rounded-lg bg-black"
      >
        {#if trailerStatus === "loading"}
          <p role="status" class="text-sm text-muted-foreground">Loading trailer…</p>
        {:else if trailerStatus === "error"}
          <p role="alert" class="px-4 text-center text-sm text-destructive">
            {trailerError ?? "Could not open the trailer player."}
          </p>
        {/if}
      </div>
      <p class="mt-3 text-sm text-muted-foreground">
        If the embedded trailer does not play, watch it on YouTube instead.
      </p>
      <Button class="mt-3" onclick={watchTrailer}>Watch trailer on YouTube</Button>
      {#if watchError}
        <p class="mt-3 text-sm text-destructive" role="alert">{watchError}</p>
      {/if}
    </div>
  </div>
</div>
