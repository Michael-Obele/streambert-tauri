<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { t } from "$lib/i18n";
  import {
    cancelUpdate,
    detectUpdateFormat,
    downloadAndInstallUpdate,
    fetchReleaseImage,
    onUpdateProgress,
    openExternal,
  } from "$lib/api";
  import type { UpdateInfo } from "$lib/updates";

  // Port of upstream UpdateModal.jsx (simplified rendering): version info,
  // changelog lines with backend-fetched remote images (data URIs only),
  // format-detected asset download+install with progress + cancel.
  let {
    info,
    onClose,
  }: {
    info: UpdateInfo;
    onClose: () => void;
  } = $props();

  type Phase = "idle" | "downloading" | "installing" | "done" | "error";
  let phase = $state<Phase>("idle");
  let format = $state<string | null>(null);
  let formatDetected = $state(false);
  let progress = $state(0);
  let progressLabel = $state("");
  let errorMsg = $state<string | null>(null);
  let disposed = false;
  let unlisten: (() => void) | null = null;

  const assetUrl = $derived.by(() => {
    if (!format) return null;
    const assets = info.assets;
    if (format === "dmg_arm64") return assets.dmg ?? null;
    return assets[format as keyof typeof assets] ?? null;
  });
  const canInstall = $derived(!!format && !!assetUrl && phase === "idle");
  const progressPct = $derived(Math.min(100, Math.max(0, progress)));
  const busy = $derived(phase === "downloading" || phase === "installing");

  const formatLabel = $derived(
    (
      {
        exe: "Windows installer",
        deb: "Linux package (.deb)",
        pacman: "Linux package (Pacman)",
        dmg: "macOS installer",
        dmg_arm64: "macOS installer (Apple silicon)",
        rpm: "Linux package (.rpm)",
        appimage: "Linux AppImage",
      } as Record<string, string>
    )[format ?? ""] || "installer",
  );

  // Block + inline markdown rendering mirroring upstream UpdateModal
  // renderChangelog/inlineFormat (text only, no raw HTML except <img> lines
  // whose src is proxied/fetched like upstream ReleaseImage).
  type InlineSeg =
    | { kind: "text"; text: string }
    | { kind: "bold" | "italic" | "code" | "strike"; text: string }
    | { kind: "image"; alt: string; src: string }
    | { kind: "link" | "url"; text: string; href: string };
  type Block =
    | { kind: "h1" | "h2" | "h3" | "quote" | "para"; segs: InlineSeg[] }
    | { kind: "hr" | "blank" }
    | { kind: "bullet"; segs: InlineSeg[] }
    | { kind: "numbered"; num: string; segs: InlineSeg[] }
    | { kind: "image"; alt: string; src: string };

  const BT = String.fromCharCode(96);
  const DQ = String.fromCharCode(34);
  const INLINE_RE = new RegExp(
    "(~~[^~]+~~|\\*\\*[^*]+\\*\\*|\\*[^*\\n]+\\*|_[^_\\n]+_|" +
      BT + "[^" + BT + "]+" + BT +
      "|!\\[[^\\]]*\\]\\([^)]+\\)|\\[[^\\]]+\\]\\([^)]+\\)|https?:\\/\\/[^\\s<>" + DQ + "')]+|@[\\w-]+)",
    "g",
  );

  function parseInline(text: string): InlineSeg[] {
    const segs: InlineSeg[] = [];
    let last = 0;
    let m: RegExpExecArray | null;
    INLINE_RE.lastIndex = 0;
    while ((m = INLINE_RE.exec(text)) !== null) {
      if (m.index > last) segs.push({ kind: "text", text: text.slice(last, m.index) });
      const raw = m[0];
      if (raw.startsWith("~~")) segs.push({ kind: "strike", text: raw.slice(2, -2) });
      else if (raw.startsWith("**")) segs.push({ kind: "bold", text: raw.slice(2, -2) });
      else if (raw.startsWith("*") || raw.startsWith("_")) segs.push({ kind: "italic", text: raw.slice(1, -1) });
      else if (raw.startsWith(BT)) segs.push({ kind: "code", text: raw.slice(1, -1) });
      else if (raw.startsWith("![")) {
        const mm = raw.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
        if (mm) segs.push({ kind: "image", alt: mm[1], src: mm[2] });
      } else if (raw.startsWith("[")) {
        const mm = raw.match(/^\[([^\]]+)\]\(([^)]+)\)$/);
        if (mm) segs.push({ kind: "link", text: mm[1], href: mm[2] });
      } else if (raw.startsWith("@")) {
        segs.push({ kind: "text", text: raw });
      } else if (raw.startsWith("http")) {
        let label = raw;
        try {
          const u = new URL(raw);
          const pr = u.pathname.match(/\/(pull|issues?)\/(\d+)$/);
          label = pr ? "#" + pr[2] : u.hostname.replace(/^www\./, "") + u.pathname;
        } catch {}
        segs.push({ kind: "url", text: label, href: raw });
      }
      last = m.index + raw.length;
    }
    if (last < text.length) segs.push({ kind: "text", text: text.slice(last) });
    return segs.length ? segs : [{ kind: "text", text }];
  }

  function parseChangelog(text: string): Block[] {
    if (!text) return [];
    const blocks: Block[] = [];
    for (const line of text.split("\n")) {
      if (line.startsWith("### ")) { blocks.push({ kind: "h3", segs: parseInline(line.slice(4)) }); continue; }
      if (line.startsWith("## ")) { blocks.push({ kind: "h2", segs: parseInline(line.slice(3)) }); continue; }
      if (line.startsWith("# ")) { blocks.push({ kind: "h1", segs: parseInline(line.slice(2)) }); continue; }
      if (/^([-*_])\1{2,}\s*$/.test(line.trim())) { blocks.push({ kind: "hr" }); continue; }
      if (line.startsWith("> ")) { blocks.push({ kind: "quote", segs: parseInline(line.slice(2)) }); continue; }
      const htmlImg = line.match(/<img\b[^>]*\bsrc="([^"]+)"[^>]*>/i);
      if (htmlImg) {
        const altMatch = line.match(/\balt="([^"]*)"/i);
        blocks.push({ kind: "image", alt: altMatch ? altMatch[1] : "", src: htmlImg[1] });
        continue;
      }
      const imgMatch = line.match(/^!\[([^\]]*)\]\(([^)]+)\)$/);
      if (imgMatch) { blocks.push({ kind: "image", alt: imgMatch[1], src: imgMatch[2] }); continue; }
      const numMatch = line.match(/^(\d+)\. (.*)$/);
      if (numMatch) { blocks.push({ kind: "numbered", num: numMatch[1], segs: parseInline(numMatch[2]) }); continue; }
      if (/^[-*] /.test(line)) { blocks.push({ kind: "bullet", segs: parseInline(line.slice(2)) }); continue; }
      if (line.trim() === "") { blocks.push({ kind: "blank" }); continue; }
      blocks.push({ kind: "para", segs: parseInline(line) });
    }
    return blocks;
  }

  const changelogBlocks = $derived(parseChangelog(info.changelog));
  let imageData = $state<Record<string, string>>({});
  let failedImages = $state<Record<string, boolean>>({});
  let linkError = $state<string | null>(null);

  function openLink(url: string) {
    void (async () => {
      try {
        await openExternal(url);
      } catch (err) {
        linkError = err instanceof Error ? err.message : "Could not open link.";
      }
    })();
  }

  function collectImageUrls(blocks: Block[]): string[] {
    const urls: string[] = [];
    for (const b of blocks) {
      if (b.kind === "image") urls.push(b.src);
      if ("segs" in b) {
        for (const s of b.segs) if (s.kind === "image") urls.push(s.src);
      }
    }
    return [...new Set(urls)];
  }

  async function handleInstall() {
    if (!canInstall || !assetUrl || !format) return;
    phase = "downloading";
    progress = 0;
    progressLabel = "";
    errorMsg = null;
    try {
      const result = await downloadAndInstallUpdate({ url: assetUrl, format });
      if (disposed) return;
      if (result.ok) {
        phase = "done";
      } else {
        phase = "error";
        errorMsg = result.error || "Update failed.";
      }
    } catch (err) {
      if (disposed) return;
      phase = "error";
      errorMsg = err instanceof Error ? err.message : "Update failed.";
    }
  }

  async function handleCancel() {
    try {
      await cancelUpdate();
    } catch {}
  }

  function tryClose() {
    if (busy) return;
    onClose();
  }

  function onOverlayClick(event: MouseEvent) {
    if (event.target === event.currentTarget) tryClose();
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") tryClose();
  }

  let closeButton = $state<HTMLButtonElement | null>(null);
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
        const detected = await detectUpdateFormat();
        if (!disposed) format = detected;
      } catch {
        if (!disposed) format = null;
      } finally {
        if (!disposed) formatDetected = true;
      }
      try {
        const off = await onUpdateProgress((payload) => {
          if (disposed) return;
          progress = payload.percent;
          progressLabel = payload.label;
          if (phase === "downloading" && payload.percent >= 100) phase = "installing";
        });
        if (disposed) off();
        else unlisten = off;
      } catch {}
      const urls = collectImageUrls(changelogBlocks);
      for (const url of urls) {
        try {
          const dataUri = await fetchReleaseImage(url);
          if (disposed) continue;
          if (dataUri && dataUri.startsWith("data:")) {
            imageData = { ...imageData, [url]: dataUri };
          } else {
            failedImages = { ...failedImages, [url]: true };
          }
        } catch {
          if (!disposed) failedImages = { ...failedImages, [url]: true };
        }
      }
    })();
    return () => window.removeEventListener("keydown", onKeydown);
  });

  onDestroy(() => {
    disposed = true;
    unlisten?.();
    if (
      returnFocusTo instanceof HTMLElement &&
      returnFocusTo !== document.body &&
      returnFocusTo.isConnected
    ) {
      returnFocusTo.focus();
    }
  });
</script>

{#snippet inlineSegs(segs: InlineSeg[])}
  {#each segs as seg, si (si)}
    {#if seg.kind === "text"}
      <span>{seg.text}</span>
    {:else if seg.kind === "bold"}
      <strong class="font-semibold text-foreground">{seg.text}</strong>
    {:else if seg.kind === "italic"}
      <em class="text-muted-foreground">{seg.text}</em>
    {:else if seg.kind === "code"}
      <code class="rounded border border-input bg-muted px-1 font-mono text-[11px]">{seg.text}</code>
    {:else if seg.kind === "strike"}
      <s class="text-muted-foreground">{seg.text}</s>
    {:else if seg.kind === "image"}
      {#if imageData[seg.src] && !failedImages[seg.src]}
        <img
          src={imageData[seg.src]}
          alt={seg.alt}
          class="max-w-full rounded-lg border border-border align-middle"
          onerror={() => (failedImages = { ...failedImages, [seg.src]: true })}
        />
      {/if}
    {:else if seg.kind === "link" || seg.kind === "url"}
      <button
        type="button"
        onclick={() => openLink(seg.href)}
        class="text-foreground underline underline-offset-2 decoration-primary outline-none hover:decoration-2 focus-visible:ring-2 focus-visible:ring-ring rounded"
      >
        {seg.text}
      </button>
    {/if}
  {/each}
{/snippet}

<div
  class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4"
  onclick={onOverlayClick}
  role="presentation"
>
  <div
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    aria-label={info.status === "unavailable"
      ? "No releases published yet for this build channel."
      : "Update available: v" + info.latest}
    class="flex max-h-[85vh] w-full max-w-lg flex-col overflow-hidden rounded-xl border border-border bg-card shadow-lg"
  >
    <div class="flex items-center justify-between gap-4 px-5 py-3">
      <p class="text-sm font-semibold">
        {info.status === "unavailable"
          ? "No releases published yet for this build channel."
          : "v" + info.latest + " available"}
      </p>
      <button
        type="button"
        {@attach captureClose}
        onclick={tryClose}
        disabled={busy}
        data-gamepad-close aria-label={t("common.close")}
        class="shrink-0 inline-flex min-h-8 min-w-8 items-center justify-center rounded-md p-1.5 text-sm text-muted-foreground outline-none ring-offset-transparent hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
      >
        <span aria-hidden="true">×</span>
      </button>
    </div>

    <div class="overflow-y-auto px-5 pb-3">
      <p class="text-xs text-muted-foreground">
        {t("settings.version.current")}: v{info.current} · {info.sourceLabel}
      </p>
      {#if info.status === "unavailable"}
        <p class="mt-3 text-sm text-muted-foreground" role="status">
          No releases published yet for this build channel.
        </p>
      {:else if changelogBlocks.length > 0}
        <div class="mt-3 text-sm leading-relaxed">
          {#each changelogBlocks as block, bi (bi)}
            {#if block.kind === "h1"}
              <p class="mt-4 mb-2 text-base font-bold">{@render inlineSegs(block.segs)}</p>
            {:else if block.kind === "h2"}
              <p class="mt-4 mb-1.5 border-b border-border pb-1 text-sm font-bold tracking-wide">{@render inlineSegs(block.segs)}</p>
            {:else if block.kind === "h3"}
              <p class="mt-3.5 mb-1 text-[13px] font-bold tracking-wide">{@render inlineSegs(block.segs)}</p>
            {:else if block.kind === "hr"}
              <div class="my-3 border-b border-border"></div>
            {:else if block.kind === "quote"}
              <blockquote class="my-1 border-l-[3px] border-primary pl-2.5 text-[13px] text-muted-foreground italic">
                {@render inlineSegs(block.segs)}
              </blockquote>
            {:else if block.kind === "image"}
              <div class="my-2.5">
                {#if imageData[block.src] && !failedImages[block.src]}
                  <img
                    src={imageData[block.src]}
                    alt={block.alt}
                    class="block max-w-full rounded-lg border border-border"
                    onerror={() => (failedImages = { ...failedImages, [block.src]: true })}
                  />
                {/if}
                {#if block.alt}
                  <p class="mt-1 text-center text-[11px] text-muted-foreground italic">{block.alt}</p>
                {/if}
              </div>
            {:else if block.kind === "numbered"}
              <p class="mb-0.5 flex gap-2 text-[13px] leading-relaxed text-muted-foreground">
                <span class="min-w-[18px] shrink-0 text-right font-semibold text-foreground">{block.num}.</span>
                <span>{@render inlineSegs(block.segs)}</span>
              </p>
            {:else if block.kind === "bullet"}
              <p class="mb-0.5 flex gap-2 text-[13px] leading-relaxed text-muted-foreground">
                <span class="mt-0.5 shrink-0 text-foreground">•</span>
                <span>{@render inlineSegs(block.segs)}</span>
              </p>
            {:else if block.kind === "blank"}
              <div class="h-1.5"></div>
            {:else if block.kind === "para"}
              <p>{@render inlineSegs(block.segs)}</p>
            {/if}
          {/each}
        </div>
      {:else}
        <p class="mt-3 text-sm text-muted-foreground">No changelog available.</p>
      {/if}
      {#if phase === "downloading" || phase === "installing"}
        <div class="mt-4" role="status">
          <div class="h-2 overflow-hidden rounded bg-muted">
            <div class="h-full bg-primary transition-all" style:width={progressPct + "%"}></div>
          </div>
          <p class="mt-1.5 text-xs text-muted-foreground">{progressLabel} {progressPct}%</p>
        </div>
      {:else if phase === "done"}
        <p class="mt-4 text-sm font-semibold text-green-400" role="status">
          Update installed. Restart the app to finish.
        </p>
      {:else if phase === "error"}
        <p class="mt-4 text-sm text-destructive" role="alert">⚠ {errorMsg}</p>
      {:else if !formatDetected && info.status !== "unavailable"}
        <p class="mt-4 text-sm text-muted-foreground" role="status">
          Checking install format…
        </p>
      {:else if !format && info.status !== "unavailable"}
        <p class="mt-4 text-sm text-muted-foreground">
          Could not detect install format. Use the release page instead.
        </p>
      {/if}
    </div>

    {#if linkError}
      <p class="px-5 pt-3 text-xs text-destructive" role="alert">{linkError}</p>
    {/if}
    {#if info.status !== "unavailable" && format && !assetUrl && phase === "idle"}
      <p class="px-5 pt-3 text-xs text-muted-foreground" role="status">
        No installer for this format in the latest release — install manually from the release page.
      </p>
    {/if}
    <div class="flex items-center gap-2 border-t border-border px-5 py-3">
      {#if info.status !== "unavailable"}
      <Button disabled={!canInstall} onclick={handleInstall}>
        {format ? "Download & install (" + formatLabel + ")" : "Download & install"}
      </Button>
      {#if busy}
        <Button variant="ghost" onclick={handleCancel}>Cancel</Button>
      {/if}
      <Button
        variant="ghost"
        onclick={async () => {
          linkError = null;
          try {
            await openExternal(info.url);
          } catch (err) {
            linkError = err instanceof Error ? err.message : "Could not open the release page.";
          }
        }}
      >
        View release
      </Button>
      {/if}
      <span class="flex-1"></span>
      <Button variant="ghost" onclick={tryClose} disabled={busy}>
        Remind later
      </Button>
    </div>
  </div>
</div>
