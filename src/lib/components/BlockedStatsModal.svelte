<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { t, localeState } from "$lib/i18n";
  import { blockedModalKeyAction } from "$lib/blockstats";

  // Port of upstream BlockedStatsModal.jsx: session total, per-domain rows
  // sorted descending, all-time total in the footer. Close on Escape or
  // overlay click (upstream), X button in the header.
  let {
    sessionDomains,
    sessionTotal,
    alltimeTotal,
    onClose,
  }: {
    sessionDomains: Array<[string, number]>;
    sessionTotal: number;
    alltimeTotal: number;
    onClose: () => void;
  } = $props();

  let closeButton = $state<HTMLButtonElement | null>(null);
  let dialogEl = $state<HTMLDivElement | null>(null);
  let returnFocusTo: Element | null = null;

  const fmt = (n: number) => n.toLocaleString(localeState.current);

  const subtitle = $derived(
    sessionTotal > 0
      ? t(
          sessionTotal === 1
            ? "blocked.sessionSummary_one"
            : "blocked.sessionSummary_other",
          { count: sessionTotal },
        )
      : t("blocked.startPlaying"),
  );

  // The alltime strings embed <strong> around the formatted total
  // (upstream <Trans> with a <strong> component); split it back out and
  // render the bold segment as markup we control, never raw HTML.
  const alltimeParts = $derived.by(() => {
    const raw = t(
      alltimeTotal === 1 ? "blocked.alltime_one" : "blocked.alltime_other",
      { formatted: fmt(alltimeTotal) },
    );
    const m = raw.split(/<\/?strong>/);
    return { before: m[0] ?? "", strong: m[1] ?? "", after: m[2] ?? "" };
  });

  onMount(() => {
    returnFocusTo = document.activeElement;
    closeButton?.focus();
    // Backstop for focus outside the dialog; inside, the dialog's own
    // onkeydown handles Escape (item 2) and stops propagation.
    const handler = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  });

  onDestroy(() => {
    if (
      returnFocusTo instanceof HTMLElement &&
      returnFocusTo !== document.body &&
      returnFocusTo.isConnected
    ) {
      returnFocusTo.focus();
    }
  });

  function focusableElements(): HTMLElement[] {
    if (!dialogEl) return [];
    return [
      ...dialogEl.querySelectorAll<HTMLElement>(
        'button, a[href], input:not([disabled]), select, [tabindex]:not([tabindex="-1"])',
      ),
    ].filter((el) => !el.hasAttribute("disabled"));
  }

  // Handled keys only (Escape/Tab trap): stop propagation + prevent
  // default; every other key passes through untouched (item 2).
  function onDialogKeydown(e: KeyboardEvent) {
    const focusables = focusableElements();
    const action = blockedModalKeyAction({
      key: e.key,
      shiftKey: e.shiftKey,
      activeIndex: focusables.indexOf(document.activeElement as HTMLElement),
      focusableCount: focusables.length,
    });
    if (action === "pass") return;
    e.preventDefault();
    e.stopPropagation();
    if (action === "close") onClose();
    else if (action === "wrap-first") focusables[0]?.focus();
    else if (action === "wrap-last") focusables[focusables.length - 1]?.focus();
    else dialogEl?.focus();
  }

  function onOverlayClick(e: MouseEvent) {
    if (e.target === e.currentTarget) onClose();
  }
</script>

<div
  class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4"
  role="presentation"
  onclick={onOverlayClick}
>
  <div
    bind:this={dialogEl}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    aria-label={t("blocked.title")}
    class="w-full max-w-md rounded-xl border border-border bg-card p-6 shadow-lg"
    onclick={(e) => e.stopPropagation()}
    onkeydown={onDialogKeydown}
  >
    <div class="flex items-start justify-between gap-4">
      <div class="flex items-center gap-2 font-semibold">
        <svg
          aria-hidden="true"
          class="size-4 shrink-0"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
        >
          <path d="M12 3l7 3v5c0 4.6-3 8.6-7 10-4-1.4-7-5.4-7-10V6l7-3z" />
          <path d="M9.8 9.8l4.4 4.4M14.2 9.8l-4.4 4.4" />
        </svg>
        <span>{t("blocked.title")}</span>
      </div>
      <button
        bind:this={closeButton}
        type="button"
        class="inline-flex min-h-8 min-w-8 shrink-0 items-center justify-center rounded-md p-1.5 text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        onclick={onClose}
        title={t("common.close")}
        data-gamepad-close aria-label={t("common.close")}
      >
        <svg
          aria-hidden="true"
          class="size-4"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
        >
          <path d="M18 6 6 18M6 6l12 12" />
        </svg>
      </button>
    </div>

    <p class="mt-3 text-sm text-muted-foreground">{subtitle}</p>

    <div class="mt-4 max-h-72 overflow-y-auto">
      {#if sessionDomains.length === 0}
        <p class="py-4 text-center text-sm text-muted-foreground">
          {t("blocked.empty")}
        </p>
      {:else}
        <ul>
          {#each sessionDomains as [domain, count] (domain)}
            <li class="flex items-center justify-between gap-4 py-1.5 text-sm">
              <span class="truncate">{domain}</span>
              <span class="shrink-0 font-medium tabular-nums">{fmt(count)}</span>
            </li>
          {/each}
        </ul>
      {/if}
    </div>

    <div
      class="mt-4 flex items-center gap-1.5 border-t border-border pt-3 text-sm text-muted-foreground"
    >
      <svg
        aria-hidden="true"
        class="size-3.5 shrink-0"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"
      >
        <path d="M12 3l7 3v5c0 4.6-3 8.6-7 10-4-1.4-7-5.4-7-10V6l7-3z" />
        <path d="M9.8 9.8l4.4 4.4M14.2 9.8l-4.4 4.4" />
      </svg>
      <span>
        {alltimeParts.before}<strong>{alltimeParts.strong}</strong>{alltimeParts.after}
      </span>
    </div>
  </div>
</div>
