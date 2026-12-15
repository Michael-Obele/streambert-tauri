<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { Input } from "$lib/components/ui/input/index.js";
  import { t } from "$lib/i18n";
  import { secureSet, wyzieValidateKey, openExternal } from "$lib/api";

  // Port of upstream WyzieKeyModal.jsx: prompt -> manual entry -> validate
  // -> save (only on valid, upstream semantics). The upstream redeem popup
  // with automatic key extraction has no backend equivalent in this shell;
  // the redeem button opens the Wyzie dashboard externally instead and the
  // user pastes the key via the manual phase.
  let {
    onDone,
    onSkip,
  }: {
    onDone: (key: string) => void;
    onSkip: () => void;
  } = $props();

  type Phase = "prompt" | "manual" | "validating" | "success";
  let phase = $state<Phase>("prompt");
  let manualKey = $state("");
  let errorMsg = $state("");
  let saveTimer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  let doneFired = false;
  let savedKey = "";

  function completeSuccess() {
    if (disposed || doneFired) return;
    doneFired = true;
    if (saveTimer) clearTimeout(saveTimer);
    onDone(savedKey);
  }

  function handleSkip() {
    // Success phase: key already saved — complete the callback exactly once
    // so the parent refreshes instead of losing the result.
    if (phase === "success") completeSuccess();
    else onSkip();
  }

  let closeButton = $state<HTMLButtonElement | null>(null);
  function captureClose(node: HTMLButtonElement) {
    closeButton = node;
    return () => {
      if (closeButton === node) closeButton = null;
    };
  }
  let returnFocusTo: Element | null = null;

  function stripTags(text: string): string {
    return text.replace(/<[^>]+>/g, "");
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape") return;
    event.stopImmediatePropagation();
    if (phase === "validating") return;
    handleSkip();
  }

  // Finding 4: Tab trap within this (topmost) dialog only.
  function onDialogKeydown(event: KeyboardEvent) {
    if (event.key !== "Tab") return;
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

  function onOverlayClick(event: MouseEvent) {
    if (event.target === event.currentTarget && phase !== "validating") handleSkip();
  }

  async function saveAndFinish(key: string) {
    await secureSet("wyzieKey", key.trim());
    if (disposed) return;
    savedKey = key.trim();
    phase = "success";
    saveTimer = setTimeout(() => completeSuccess(), 1000);
  }

  async function handleManualSubmit() {
    const key = manualKey.trim();
    if (!key) return;
    phase = "validating";
    errorMsg = "";
    try {
      const res = await wyzieValidateKey(key);
      if (disposed) return;
      if (res.ok) {
        await saveAndFinish(key);
      } else {
        phase = "manual";
        errorMsg = res.error || t("wyzieKey.invalidKey");
      }
    } catch (err) {
      if (disposed) return;
      phase = "manual";
      errorMsg = err instanceof Error ? err.message : t("wyzieKey.invalidKey");
    }
  }

  async function handleRedeem() {
    errorMsg = "";
    try {
      await openExternal("https://store.wyzie.io/dashboard");
      if (disposed) return;
    } catch (err) {
      if (disposed) return;
      errorMsg = err instanceof Error ? err.message : t("wyzieKey.extractFailed");
    }
  }

  onMount(() => {
    returnFocusTo = document.activeElement;
    window.addEventListener("keydown", onKeydown);
    void tick().then(() => closeButton?.focus());
    return () => window.removeEventListener("keydown", onKeydown);
  });

  onDestroy(() => {
    disposed = true;
    if (saveTimer) clearTimeout(saveTimer);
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
    aria-label={t("wyzieKey.title")}
    onkeydown={onDialogKeydown}
    class="w-full max-w-md rounded-xl border border-border bg-card p-6 shadow-lg"
  >
    <div class="flex items-start justify-between gap-4">
      <div>
        <p class="font-semibold">{t("wyzieKey.title")}</p>
        <p class="mt-0.5 text-xs text-muted-foreground">{t("wyzieKey.subtitle")}</p>
      </div>
      <button
        type="button"
        {@attach captureClose}
        onclick={handleSkip}
        disabled={phase === "validating"}
        data-gamepad-close aria-label={t("common.close")}
        class="shrink-0 inline-flex min-h-8 min-w-8 items-center justify-center rounded-md p-1.5 text-sm text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
      >
        <span aria-hidden="true">×</span>
      </button>
    </div>

    {#if phase === "prompt"}
      <p class="mt-4 text-sm leading-relaxed text-muted-foreground">{stripTags(t("wyzieKey.intro"))}</p>
      {#if errorMsg}
        <p class="mt-3 rounded-lg border border-destructive/50 bg-card p-2 text-xs text-destructive" role="alert">{errorMsg}</p>
      {/if}
      <div class="mt-4 flex flex-col gap-2">
        <Button class="w-full" onclick={handleRedeem}>{t("wyzieKey.getKey")}</Button>
        <Button
          variant="ghost"
          class="w-full"
          onclick={() => {
            phase = "manual";
            errorMsg = "";
          }}>{t("wyzieKey.haveKey")}</Button>
        <button
          type="button"
          onclick={handleSkip}
          class="rounded-lg px-3 py-2 text-xs text-muted-foreground outline-none hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          {t("wyzieKey.skipNoSubs")}
        </button>
      </div>
    {:else if phase === "manual"}
      <p class="mt-4 text-sm leading-relaxed text-muted-foreground">{stripTags(t("wyzieKey.paste"))}</p>
      <label for="wyzie-key-input" class="mt-3 mb-1.5 block text-sm font-medium">
        {t("wyzieKey.title")}
      </label>
      <Input
        id="wyzie-key-input"
        type="password"
        autocomplete="off"
        placeholder="wyzie-..."
        bind:value={manualKey}
        onkeydown={(e: KeyboardEvent) => e.key === "Enter" && void handleManualSubmit()}
      />
      {#if errorMsg}
        <p class="mt-2 rounded-lg border border-destructive/50 bg-card p-2 text-xs text-destructive" role="alert">{errorMsg}</p>
      {/if}
      <div class="mt-4 flex gap-2">
        <Button
          variant="ghost"
          onclick={() => {
            phase = "prompt";
            errorMsg = "";
          }}>{t("wyzieKey.back")}</Button>
        <Button class="flex-1" disabled={!manualKey.trim()} onclick={handleManualSubmit}>
          {t("wyzieKey.confirm")}
        </Button>
      </div>
    {:else if phase === "validating"}
      <p class="mt-6 text-center text-sm text-muted-foreground" role="status">{t("wyzieKey.validating")}</p>
    {:else}
      <p class="mt-6 text-center text-sm font-semibold text-green-400" role="status">{t("wyzieKey.saved")}</p>
    {/if}
  </div>
</div>
