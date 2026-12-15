<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { t } from "$lib/i18n";

  // Mirrors upstream CloseConfirmModal.jsx (count + cancel/confirm), with
  // the task-specified button labels. Initial focus stays on Cancel (the
  // safe default); Escape cancels.
  let {
    count,
    onConfirm,
    onCancel,
  }: {
    count: number;
    onConfirm: () => void;
    onCancel: () => void;
  } = $props();

  const uid = $props.id();
  let cancelButton = $state<HTMLElement | null>(null);
  let returnFocusTo: Element | null = null;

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
      onCancel();
    }
  }

  onMount(() => {
    returnFocusTo = document.activeElement;
    window.addEventListener("keydown", onKeydown);
    void tick().then(() => cancelButton?.focus());
    return () => {
      window.removeEventListener("keydown", onKeydown);
    };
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
</script>

<div class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4" role="presentation">
  <div
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    aria-labelledby="{uid}-title"
    aria-describedby="{uid}-body"
    onkeydown={onDialogKeydown}
    class="w-full max-w-sm rounded-xl border border-border bg-card p-5 shadow-lg"
  >
    <h2 id="{uid}-title" class="text-base font-semibold">
      {t(count === 1 ? "closeConfirm.title_one" : "closeConfirm.title_other")}
    </h2>
    <p id="{uid}-body" class="mt-2 text-sm text-muted-foreground">
      {count} download(s) are still running.
    </p>
    <div class="mt-4 flex items-center justify-end gap-2">
      <Button
        data-gamepad-close
        bind:ref={cancelButton}
        variant="outline"
        onclick={onCancel}
      >
        Cancel
      </Button>
      <Button variant="destructive" onclick={onConfirm}>Quit anyway</Button>
    </div>
  </div>
</div>
