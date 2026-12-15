<script module lang="ts">
  import type { LegacyDataCheck as ModuleLegacyDataCheck } from "$lib/api";

  // Once per launch, across any remount of the shell-level instance: the
  // in-flight (then resolved) check promise is cached at module level, so
  // concurrent/remounted instances join the same check instead of racing
  // a boolean guard, and a resolved "found" result re-presents on remount
  // within the same launch. A deliberate "Not now" dismisses for this
  // session only; the next launch may ask again.
  let migrationCheckPromise: Promise<ModuleLegacyDataCheck | null> | null = null;
</script>

<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import {
    checkLegacyData,
    importLegacyData,
    type LegacyDataCheck,
    type LegacyImportResult,
  } from "$lib/api";
  import { hasLegacyData, summarizeImportResult } from "$lib/migration";
  import { t } from "$lib/i18n";

  // Shell mounts this once at the root; all navigation/refresh side
  // effects live in the shell callbacks. The check is silent on error
  // and never blocks startup; copy shows counts/booleans only.
  let {
    onOpenSettings,
    onImported,
  }: {
    onOpenSettings: () => void;
    onImported: (result: LegacyImportResult) => void;
  } = $props();

  const uid = $props.id();
  type Phase = "checking" | "prompt" | "importing" | "done";
  let phase = $state<Phase>("checking");
  let check = $state<LegacyDataCheck | null>(null);
  let result = $state<LegacyImportResult | null>(null);
  let errorMsg = $state<string | null>(null);
  let dismissed = $state(false);
  let disposed = false;
  let shown = false;
  let focusRestored = false;
  let returnFocusTo: Element | null = null;
  let notNowButton = $state<HTMLElement | null>(null);
  let importButton = $state<HTMLElement | null>(null);
  let doneButton = $state<HTMLElement | null>(null);
  let openSettingsButton = $state<HTMLElement | null>(null);

  function restoreFocus() {
    if (!shown || focusRestored) return;
    focusRestored = true;
    if (
      returnFocusTo instanceof HTMLElement &&
      returnFocusTo !== document.body &&
      returnFocusTo.isConnected
    ) {
      returnFocusTo.focus();
    }
  }

  function dismiss() {
    // During "checking" there is no dialog yet: Escape/backdrop/close are
    // no-ops so a pending prompt still appears when the check resolves.
    if (phase === "checking" || phase === "importing") return;
    dismissed = true;
    restoreFocus();
  }

  function openSettings() {
    // Restore focus first; the shell then moves focus to the token field.
    dismiss();
    onOpenSettings();
  }

  async function runImport() {
    if (phase !== "prompt") return;
    phase = "importing";
    errorMsg = null;
    try {
      const raw = await importLegacyData();
      if (disposed) return;
      const summary = summarizeImportResult(raw);
      result = summary;
      phase = "done";
      onImported(summary);
      void tick().then(() => {
        if (disposed || dismissed) return;
        (summary.needsManualToken ? openSettingsButton : doneButton)?.focus();
      });
    } catch (err) {
      if (disposed) return;
      phase = "prompt";
      errorMsg =
        err instanceof Error && err.message
          ? err.message
          : typeof err === "string" && err.trim()
            ? err
            : t("migration.importFailed");
      void tick().then(() => {
        if (!disposed && !dismissed) importButton?.focus();
      });
    }
  }

  function onOverlayClick(event: MouseEvent) {
    if (event.target === event.currentTarget) dismiss();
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
    if (event.key !== "Escape" || phase === "checking") return;
    event.preventDefault();
    dismiss();
  }

  onMount(() => {
    returnFocusTo = document.activeElement;
    window.addEventListener("keydown", onKeydown);
    void (async () => {
      // Join (or start) the launch-wide cached check; errors resolve to
      // null silently — the migration prompt must never block startup.
      if (!migrationCheckPromise) {
        migrationCheckPromise = checkLegacyData().catch(() => null);
      }
      const found = await migrationCheckPromise;
      if (disposed || !found || !hasLegacyData(found)) return;
      check = found;
      phase = "prompt";
      shown = true;
      void tick().then(() => {
        if (!disposed && !dismissed) notNowButton?.focus();
      });
    })();
    return () => {
      disposed = true;
      window.removeEventListener("keydown", onKeydown);
      restoreFocus();
    };
  });

  onDestroy(() => {
    disposed = true;
    restoreFocus();
  });
</script>

{#if !dismissed && (phase === "prompt" || phase === "importing" || phase === "done")}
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
      aria-describedby="{uid}-body"
      onkeydown={onDialogKeydown}
      class="w-full max-w-md rounded-xl border border-border bg-card p-5 shadow-lg"
    >
      <div class="flex items-start justify-between gap-4">
        <h2 id="{uid}-title" class="text-base font-semibold">
          {phase === "done" ? t("migration.doneTitle") : t("migration.title")}
        </h2>
        <button
          type="button"
          onclick={dismiss}
          disabled={phase === "importing"}
          data-gamepad-close aria-label={t("common.close")}
          class="shrink-0 inline-flex min-h-8 min-w-8 items-center justify-center rounded-md p-1.5 text-sm text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
        >
          <span aria-hidden="true">×</span>
        </button>
      </div>

      {#if phase === "done" && result}
        <div id="{uid}-body" class="mt-2 text-sm text-muted-foreground">
          <p>
            {t("migration.importedDownloads", {
              imported: result.importedDownloads,
              skipped: result.skippedDownloads,
            })}
          </p>
          {#if result.secretsImported > 0}
            <p class="mt-1">
              {t("migration.secretsImported", { count: result.secretsImported })}
            </p>
          {/if}
          {#if result.needsManualToken}
            <p class="mt-2 text-foreground" role="status">
              {t("migration.needsManualToken")}
            </p>
          {/if}
        </div>
        <div class="mt-4 flex items-center justify-end gap-2">
          {#if result.needsManualToken}
            <Button bind:ref={openSettingsButton} onclick={openSettings}>{t("migration.openSettings")}</Button>
          {/if}
          <Button
            bind:ref={doneButton}
            variant={result.needsManualToken ? "outline" : "default"}
            onclick={dismiss}
          >
            {t("migration.done")}
          </Button>
        </div>
      {:else}
        <div id="{uid}-body" class="mt-2 text-sm text-muted-foreground">
          <p>{t("migration.body")}</p>
          {#if check && (check.downloadsCount > 0 || check.secureStoreFound || check.blockstatsFound)}
            <ul class="mt-2 list-disc ps-5">
              {#if check.downloadsCount > 0}
                <li>{t("migration.downloadsFound", { count: check.downloadsCount })}</li>
              {/if}
              {#if check.secureStoreFound}
                <li>{t("migration.secureStoreFound")}</li>
              {/if}
              {#if check.blockstatsFound}
                <li>{t("migration.blockstatsFound")}</li>
              {/if}
            </ul>
          {/if}
          {#if errorMsg}
            <p class="mt-3 text-sm text-destructive" role="alert">{errorMsg}</p>
          {/if}
        </div>
        <div class="mt-4 flex items-center justify-end gap-2">
          <Button
            bind:ref={notNowButton}
            variant="outline"
            onclick={dismiss}
            disabled={phase === "importing"}
          >
            {t("migration.notNow")}
          </Button>
          <Button
            bind:ref={importButton}
            onclick={runImport}
            disabled={phase === "importing"}
          >
            {phase === "importing" ? t("migration.importing") : t("migration.import")}
          </Button>
        </div>
      {/if}
    </div>
  </div>
{/if}
