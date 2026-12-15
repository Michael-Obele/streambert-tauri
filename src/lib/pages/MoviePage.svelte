<script lang="ts">
  import { onMount, tick } from "svelte";
  import { Button, buttonVariants } from "$lib/components/ui/button/index.js";
  import TrailerModal from "$lib/components/TrailerModal.svelte";
import SubtitleDownloaderModal from "$lib/components/SubtitleDownloaderModal.svelte";
  import DownloadModal from "$lib/components/DownloadModal.svelte";
  import BlockedStatsModal from "$lib/components/BlockedStatsModal.svelte";
  import {
    blockedStats,
    getSessionDomainsSorted,
    initBlockStats,
    resetSession,
    setBlockedModalOpen,
    setBlockedSessionSource,
  } from "$lib/blockstats.svelte";
  import {
    secureGet,
    playerOpen,
    playerSetBounds,
    playerClose,
    discordRpcUpdateActivity,
    playerControl,
    resolveHianime,
    hianimePlayerUrl,
    onPlayerReady,
    onHianimeProgress,
    onPlayerProgress,
    onPlayerFullscreen,
    onM3u8Found,
    onSubtitleFound,
    openPipWindow,
    closePipWindow,
    onPipWindowClosed,
    onPlayerGamepadExit,
  } from "$lib/api";
  import { imgUrl, tmdbFetch, TmdbError } from "$lib/tmdb";
  import { t } from "$lib/i18n";
  import {
    PLAYER_SOURCES,
    cleanUserAgentFor,
    fetchImdbId,
    fetchKinopoiskId,
    getSourceUrl,
    sourceIdType,
    sourceIsAsync,
    sourceUsesCleanUa,
    type SourceId,
  } from "$lib/sources";
  import { playerState } from "$lib/playerState.svelte";
  import { gamepadState, setPlayerGamepadActive } from "$lib/gamepad.svelte";
  import { matchPlayerGamepadExit } from "$lib/gamepad";
  import { fetchMovieRating, getRatingCountry } from "$lib/ratings";
  import {
    cacheIdleActivity,
    cacheWatchingActivity,
    normalizeDiscordSettings,
  } from "$lib/discord";
  import {
    getProgressMap,
    getProgressSeconds,
    getWatchedMap,
    getWatchedThreshold,
    markWatched,
    markUnwatched,
    progressKeyFor,
    setProgress,
    shouldMarkWatched,
  } from "$lib/progress";
  import { isSaved, recordHistory, toggleSaved } from "$lib/library";
  import {
    decideAutoSkip,
    fetchAniSkipTimings,
    normalizeIntroSkipMode,
    rangeAt,
    segmentKey,
    type SkipTimings,
  } from "$lib/aniskip";

  type Genre = { id: number; name: string };
  type MovieDetails = {
    id: number;
    title?: string;
    name?: string;
    release_date?: string;
    runtime?: number;
    overview?: string;
    backdrop_path?: string | null;
    poster_path?: string | null;
    genres?: Genre[];
    vote_average?: number;
    original_language?: string;
  };
  type TmdbVideo = { key: string; site?: string; type?: string };
  type VideosResponse = { results?: TmdbVideo[] };
  type CreditsResponse = { cast?: Array<{ name?: string }> };
  type PageStatus = "loading" | "ready" | "auth-error" | "unreachable" | "error";

  let {
    id,
    onBack,
    onAuthError,
    onNavigateDownloads,
  }: {
    id: number;
    onBack: () => void;
    onAuthError: () => void;
    onNavigateDownloads: () => void;
  } = $props();

  // Upstream storage.get shape: JSON value under "streambert_<key>".
  function storageGet(key: string): unknown {
    try {
      const raw = localStorage.getItem("streambert_" + key);
      return raw ? (JSON.parse(raw) as unknown) : null;
    } catch {
      return null;
    }
  }

  // Upstream default: saved playerSource, else NON_ANIME_DEFAULT_SOURCE
  // ("vidrift"); an anime-tagged saved source (hianime) bounces to "vidrift"
  // on non-anime pages. Legacy "allmanga" migrates to "hianime" upstream.
  function readStoredSource(): SourceId {
    const saved = storageGet("playerSource");
    const normalized = saved === "allmanga" ? "hianime" : saved;
    const found = PLAYER_SOURCES.find((s) => s.id === normalized);
    if (!found || found.tag) return "vidrift";
    return found.id;
  }

  // Upstream progressLabel time format.
  function fmtDuration(totalSeconds: number): string {
    const h = Math.floor(totalSeconds / 3600);
    const m = Math.floor((totalSeconds % 3600) / 60);
    const sec = Math.floor(totalSeconds % 60);
    return h > 0
      ? `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}`
      : `${m}:${String(sec).padStart(2, "0")}`;
  }

  let status = $state<PageStatus>("loading");
  let details = $state<MovieDetails | null>(null);
  let trailerKey = $state<string | null>(null);
  let castNames = $state<string[]>([]);
  let progressMap = $state<Record<string, number>>({});
  let watchedMap = $state<Record<string, unknown>>({});
  let savedState = $state(false);
  let showTrailer = $state(false);
  let showSubtitles = $state(false);
  let selectedSource = $state<SourceId>(readStoredSource());
  let playerStatus = $state<"idle" | "loading" | "playing" | "error">("idle");
  let playerError = $state<string | null>(null);
  let playerProgress = $state<{ currentTime: number; duration: number; paused: boolean } | null>(null);
  let ratingCert = $state<string | null>(null);
  let hianimeStage = $state<string | null>(null);
  let resolvingHianime = $state(false);
  let skipTimings = $state<SkipTimings | null>(null);
  let autoSkippedKey = $state<string | null>(null);
  let hianimeMalId: number | null = null;
  const dubMode = storageGet("hianimeDubMode") === "dub" ? "dub" : "sub";
  const introSkipMode = normalizeIntroSkipMode(storageGet("introSkipMode"));
  let playerContainerEl = $state<HTMLDivElement | null>(null);
  let openIdentity = $state<{ byMe: boolean; generation: number; sourceId: string | null }>({
    byMe: false,
    generation: 0,
    sourceId: null,
  });
  // Pre-stamp capture buffer (events between Play click and open stamp).
  let pendingStreamUrl: string | null = null;
  let bufferingArmed = false;
  let pendingStreamGeneration = 0;
  let pendingSubtitles: Array<{ url: string; lang: string }> = [];
  let storedSeconds = $state(0);
  // Current stream of the open main player (set at open stamp, cleared on
  // close): everything the pop-out button needs to hand off to PiP.
  let openedStream = $state<{
    sourceId: string;
    url: string;
    title: string;
    userAgent: string | null;
    progressKey: string;
  } | null>(null);
  let poppingOut = $state(false);
  let popoutError = $state<string | null>(null);
  // Active pop-out session: player-progress events carrying this (distinct)
  // sourceId persist progress without driving the closed main player's UI.
  let pipProgressSession = $state<{ sourceId: string; progressKey: string } | null>(null);
  let lastPipSnapshot: { key: string; currentTime: number; duration: number } | null = null;
  let lastPipProgressWriteAt = 0;
  let pipPrevPaused = false;
  let openedRustGeneration: number | null = null;
  let playGeneration = $state(0);
  let openedProgressKey: string | null = null;
  let lastProgressSnapshot: { key: string; currentTime: number; duration: number; generation: number } | null = null;
  let lastProgressWriteAt = 0;
  let prevPaused = false;
  let autoMarkedWatched = false;
  let readyTimer: ReturnType<typeof setTimeout> | undefined;
  let boundsTimer: ReturnType<typeof setTimeout> | undefined;
  const playDisabled = false;

  let headingEl = $state<HTMLHeadingElement | null>(null);
  let trailerBtnEl = $state<HTMLButtonElement | null>(null);
  let sourceGroupEl = $state<HTMLDivElement | null>(null);
  // Incremented per load/unmount; only the latest generation writes state.
  let loadGeneration = 0;

  function captureHeading(node: HTMLHeadingElement) {
    headingEl = node;
    return () => {
      if (headingEl === node) headingEl = null;
    };
  }

  function focusHeading() {
    void tick().then(() => headingEl?.focus());
  }

  const title = $derived(details?.title || details?.name || "");
  const year = $derived((details?.release_date || "").slice(0, 4));
  // Upstream mediaName (MoviePage.jsx:227): the downloader -n filename.
  const mediaName = $derived(`${title}${year ? ` (${year})` : ""}`);
  const backdropUrl = $derived(imgUrl(details?.backdrop_path, "w1280"));
  const posterUrl = $derived(imgUrl(details?.poster_path));
  const rating = $derived(
    details && details.vote_average && details.vote_average > 0
      ? details.vote_average.toFixed(1)
      : null,
  );
  const genres = $derived(details?.genres ?? []);
  const progressKey = $derived(progressKeyFor("movie", id));
  // Upstream reads the threshold once per page (?? 20); mirror that.
  const watchedThresholdSeconds = getWatchedThreshold();
  const continueText = $derived.by(() => {
    if (!details || watchedMap[progressKey]) return null;
    const pct = progressMap[progressKey] ?? 0;
    const secs = storedSeconds;
    if (secs > 0) return `Continue at ${fmtDuration(secs)}`;
    if (pct > 0) return `Continue at ${pct}%`;
    return null;
  });
  const selectedSourceLabel = $derived(
    PLAYER_SOURCES.find((s) => s.id === selectedSource)?.label ?? selectedSource,
  );
  const downloadSourceLabel = $derived.by(() => {
    const capturedId = playerState.capturedStream?.sourceId ?? selectedSource;
    return PLAYER_SOURCES.find((s) => s.id === capturedId)?.label ?? capturedId;
  });
  const canDownload = $derived.by(() => {
    const captured = playerState.capturedStream;
    return (
      captured !== null &&
      openIdentity.byMe &&
      openIdentity.generation === playGeneration &&
      captured.sourceId === openIdentity.sourceId
    );
  });
  // Pop-out needs a stamped-open player with its current stream on hand.
  const canPopOut = $derived(
    openedStream !== null &&
      openIdentity.byMe &&
      openIdentity.generation === playGeneration &&
      (playerStatus === "playing" || playerStatus === "loading"),
  );

  const HI_STAGES = ["search", "episodes", "stream", "player"] as const;
  const stageIndex = $derived(
    Math.max(0, HI_STAGES.indexOf((hianimeStage as (typeof HI_STAGES)[number]) ?? "search")),
  );
  const skipSegment = $derived.by(() => {
    if (introSkipMode !== "manual" || !skipTimings || !playerProgress) return null;
    return rangeAt(skipTimings, playerProgress.currentTime)?.segment ?? null;
  });

  // HiAnime resolve (M4): upstream args; stage text arrives via events.
  // Failure surfaces through the shared error panel (no upstream auto-failover).
  async function resolveHianimeUrl(generation: number): Promise<string | null> {
    hianimeStage = "search";
    resolvingHianime = true;
    try {
      const res = await resolveHianime({
        title,
        seasonNumber: null,
        episodeNumber: null,
        isMovie: true,
        translationType: dubMode,
      });
      if (generation !== playGeneration) return null;
      const streamUrl = res.streamUrl ?? res.url;
      if (!res.ok || !streamUrl) {
        playerStatus = "error";
        playerError = res.error?.trim() ? res.error : t("movie.notFoundOnHiAnime");
        return null;
      }
      hianimeMalId = res.malId ?? null;
      const playerRes = await hianimePlayerUrl({
        streamUrl,
        subtitles: res.subtitles ?? [],
        referer: res.referer,
      });
      if (generation !== playGeneration) return null;
      if (!playerRes.ok || !playerRes.playerUrl) {
        playerStatus = "error";
        playerError = playerRes.error?.trim() ? playerRes.error : "Could not start the player.";
        return null;
      }
      return playerRes.playerUrl;
    } catch (err) {
      if (generation !== playGeneration) return null;
      playerStatus = "error";
      playerError = err instanceof Error ? err.message : "Could not start the player.";
      return null;
    }
  }

  function skipNow() {
    if (!skipSegment || !skipTimings) return;
    const range = skipTimings[skipSegment];
    if (!range) return;
    autoSkippedKey = segmentKey(openedProgressKey ?? "", skipSegment);
    void playerControl("seek", range.endTime).catch(() => {});
  }

  function clearReadyTimer() {
    if (readyTimer) {
      clearTimeout(readyTimer);
      readyTimer = undefined;
    }
  }

  function writeProgressSnapshot(key: string, currentTime: number, duration: number) {
    const stored = setProgress(key, { currentTime, duration });
    if (!stored) return;
    progressMap = { ...progressMap, [key]: stored.pct };
    storedSeconds = stored.currentTime;
    if (
      !autoMarkedWatched &&
      shouldMarkWatched({ currentTime, duration }, watchedThresholdSeconds)
    ) {
      autoMarkedWatched = true;
      watchedMap = { ...markWatched(key) };
    }
  }

  function toggleSave() {
    const res = toggleSaved(globalThis.localStorage, "movie", id, {
      title: title || details?.title || details?.name || "",
      posterPath: details?.poster_path ?? null,
      voteAverage: details?.vote_average ?? null,
      year: year || null,
    });
    savedState = res.saved;
  }

  function toggleWatched() {
    const key = progressKey;
    if (watchedMap[key]) {
      watchedMap = { ...markUnwatched(key) };
    } else {
      watchedMap = { ...markWatched(key) };
    }
  }

  function recordPlayHistory() {
    recordHistory(globalThis.localStorage, {
      id,
      title: title || details?.title || details?.name || "",
      poster_path: details?.poster_path ?? null,
      media_type: "movie",
    });
  }

  let discordStartedAt = Date.now();

  function pushDiscordWatching() {
    const settings = normalizeDiscordSettings({
      enabled: storageGet("discordRpcEnabled"),
      showCover: storageGet("discordRpcShowCover"),
      showTimestamp: storageGet("discordRpcShowTimestamp"),
      showButton: storageGet("discordRpcShowButton"),
    });
    const activity = cacheWatchingActivity(
      { title, subtitle: t("app.discord.movie"), posterUrl, startedAt: discordStartedAt },
      settings,
    );
    if (activity) void discordRpcUpdateActivity(activity).catch(() => {});
  }

  function pushDiscordIdle() {
    const settings = normalizeDiscordSettings({
      enabled: storageGet("discordRpcEnabled"),
      showCover: storageGet("discordRpcShowCover"),
      showTimestamp: storageGet("discordRpcShowTimestamp"),
      showButton: storageGet("discordRpcShowButton"),
    });
    const activity = cacheIdleActivity(settings);
    if (activity) void discordRpcUpdateActivity(activity).catch(() => {});
  }

  function flushLastProgress() {
    const snap = lastProgressSnapshot;
    if (!snap || snap.duration <= 0 || snap.generation !== openIdentity.generation) return;
    writeProgressSnapshot(snap.key, snap.currentTime, snap.duration);
    lastProgressWriteAt = Date.now();
  }

  function flushPipProgress() {
    const snap = lastPipSnapshot;
    const session = pipProgressSession;
    if (!snap || !session || snap.key !== session.progressKey || snap.duration <= 0) return;
    writeProgressSnapshot(snap.key, snap.currentTime, snap.duration);
    lastPipProgressWriteAt = Date.now();
  }

  function resetPlayerCapture() {
    openedStream = null;
    setBlockedSessionSource(null);
    popoutError = null;
    // NOTE: pipProgressSession/lastPipSnapshot/pipPrevPaused are NOT
    // cleared here — popOutPlayer adopts the pip session before closing
    // the main player, and closeOpenedPlayer's reset must not wipe it
    // mid-hand-off. The session is cleared explicitly at startPlay entry,
    // on pip-window-closed, on supersede, and on unmount.
    playerState.capturedStream = null;
    playerState.capturedSubtitles = [];
    playerState.downloadRequested = null;
    lastProgressSnapshot = null;
    lastProgressWriteAt = Date.now();
    prevPaused = false;
    autoMarkedWatched = false;
    openedProgressKey = null;
    bufferingArmed = false;
    pendingStreamUrl = null;
    pendingStreamGeneration = 0;
    pendingSubtitles = [];
    skipTimings = null;
    autoSkippedKey = null;
    hianimeMalId = null;
    resolvingHianime = false;
    hianimeStage = null;
  }

  function requestDownload() {
    const captured = playerState.capturedStream;
    if (
      !captured ||
      !openIdentity.byMe ||
      openIdentity.generation !== playGeneration ||
      captured.sourceId !== openIdentity.sourceId
    ) {
      return;
    }
    playerState.downloadRequested = { url: captured.url, sourceId: captured.sourceId };
  }

  // The modal is open exactly while a download is requested; captured
  // subtitles keep flowing in behind it (upstream prop behaviour).
  const downloadSnapshot = $derived.by(() => {
    const req = playerState.downloadRequested;
    if (!req) return null;
    return {
      url: req.url,
      sourceId: req.sourceId,
      subtitles: playerState.capturedSubtitles.map((s) => ({ url: s.url, lang: s.lang })),
    };
  });

  function closeDownloadModal() {
    playerState.downloadRequested = null;
  }

  function handleDownloadStarted() {
    playerState.downloadRequested = null;
    onNavigateDownloads();
  }

  async function closeOpenedPlayer(force = false) {
    if (!openIdentity.byMe) return;
    flushLastProgress();
    resetPlayerCapture();
    const rustGeneration = openedRustGeneration;
    openIdentity.byMe = false;
    openIdentity.sourceId = null;
    openIdentity.generation = 0;
    openedRustGeneration = null;
    clearReadyTimer();
    playerState.fullscreen = false;
    pushDiscordIdle();
    try {
      // Conditional close with our Rust generation, unless forced (unmount).
      await playerClose(force ? undefined : (rustGeneration ?? undefined));
    } catch {}
  }

  // Pop-out hand-off: open the pip window FIRST (distinct "<source>-pip"
  // session id so pip progress can be told apart from main-player
  // progress), then retire the main player to idle. On failure the main
  // player stays open and the error surfaces inline (role=alert below).
  async function popOutPlayer() {
    const current = openedStream;
    if (
      !current ||
      poppingOut ||
      !openIdentity.byMe ||
      openIdentity.generation !== playGeneration
    ) {
      return;
    }
    const session = {
      sourceId: current.sourceId + "-pip",
      progressKey: current.progressKey,
    };
    const myGeneration = openIdentity.generation;
    poppingOut = true;
    popoutError = null;
    try {
      await openPipWindow({
        sourceId: session.sourceId,
        url: current.url,
        title: current.title,
        userAgent: current.userAgent,
      });
    } catch (err) {
      poppingOut = false;
      if (myGeneration !== playGeneration) return;
      popoutError =
        err instanceof Error
          ? err.message
          : typeof err === "string" && err.trim()
            ? err
            : "Could not open the pop-out player.";
      return;
    }
    // Superseded while the pip window opened (source/episode switch or a
    // replay): retire the pip window we just opened and leave the new
    // play's state untouched.
    if (
      myGeneration !== playGeneration ||
      !openIdentity.byMe ||
      openIdentity.generation !== myGeneration
    ) {
      poppingOut = false;
      await closePipWindow().catch(() => {});
      return;
    }
    // Adopt the pip session BEFORE closing the main player: reset no
    // longer clears it, so pip progress arriving during the hand-off
    // close is accepted/persisted by the pip branch instead of dropped.
    pipProgressSession = session;
    lastPipSnapshot = null;
    pipPrevPaused = false;
    lastPipProgressWriteAt = Date.now();
    await closeOpenedPlayer();
    if (myGeneration !== playGeneration) {
      // Superseded during the close (replay/unmount): retire the pip
      // window + session we adopted instead of orphaning it, and leave
      // the new play's (or unmount's) state untouched.
      pipProgressSession = null;
      lastPipSnapshot = null;
      pipPrevPaused = false;
      poppingOut = false;
      await closePipWindow().catch(() => {});
      return;
    }
    // Pop-out adopted: blocked deltas now arrive on the "<src>-pip" lane.
    setBlockedSessionSource(session.sourceId);
    playerStatus = "idle";
    playerProgress = null;
    poppingOut = false;
  }

  // Resolve-window supersede: switches during a pre-stamp open (byMe false)
  // bump the generation so the pending startPlay continuation aborts, and
  // reset the player UI to idle (the aborted continuation returns early on
  // generation mismatch and must not leave the loading state behind).
  // capturedStream/capturedSubtitles are intentionally untouched: in this
  // window the pending startPlay entry already reset them, and byMe=false
  // means no completed open is active.
  function invalidatePendingPlay() {
    if (openIdentity.byMe) return;
    if (!resolvingHianime && playerStatus !== "loading") return;
    playGeneration++;
    resolvingHianime = false;
    hianimeStage = null;
    playerStatus = "idle";
    clearReadyTimer();
    bufferingArmed = false;
    pendingStreamUrl = null;
    pendingStreamGeneration = 0;
    pendingSubtitles = [];
    playerError = null;
  }

  async function startPlay(sourceOverride?: SourceId) {
    const sourceId = sourceOverride ?? selectedSource;
    const generation = ++playGeneration;
    const snapshot = { sourceId };
    resolvingHianime = false;
    hianimeStage = null;
    flushLastProgress();
    flushPipProgress();
    pipProgressSession = null;
    lastPipSnapshot = null;
    pipPrevPaused = false;
    resetPlayerCapture();
    playerError = null;
    popoutError = null;
    playerProgress = null;
    await closeOpenedPlayer();
    if (generation !== playGeneration) return;
    // Single-stream discipline: a pop-out from an earlier play must not
    // keep streaming underneath a replayed main player (Rust no-ops when
    // no pip window exists).
    await closePipWindow().catch(() => {});
    if (generation !== playGeneration) return;
    let resolvedPlayerUrl: string | null = null;
    if (sourceId === "hianime") {
      playerStatus = "loading";
      recordPlayHistory();
      resolvedPlayerUrl = await resolveHianimeUrl(generation);
      if (generation !== playGeneration) return;
      if (!resolvedPlayerUrl) {
        resolvingHianime = false;
        hianimeStage = null;
        return;
      }
    } else if (sourceIsAsync(sourceId)) {
      // Defensive: hianime is the only async source in PLAYER_SOURCES today.
      playerStatus = "error";
      playerError = "This source resolves in a later milestone.";
      return;
    }
    if (!resolvedPlayerUrl) recordPlayHistory();
    playerStatus = "loading";
    try {
      let mediaId: string | number = id;
      const kind = sourceIdType(sourceId);
      if (kind === "imdb" || kind === "kinopoisk") {
        let token: string | null = null;
        try {
          token = await secureGet("tmdbToken");
        } catch {
          token = null;
        }
        if (generation !== playGeneration) return;
        if (!token?.trim()) throw new Error("TMDB token is missing. Add it in Setup, then try again.");
        mediaId =
          kind === "imdb"
            ? await fetchImdbId("movie", id, token.trim())
            : await fetchKinopoiskId("movie", id, token.trim());
      }
      if (generation !== playGeneration) return;
      const url =
        resolvedPlayerUrl ?? getSourceUrl(sourceId, "movie", mediaId, null, null, {}, null, null);
      if (!url) throw new Error("Could not build a playable URL for this source.");
      await tick();
      const rect = playerContainerEl?.getBoundingClientRect();
      const bounds =
        rect && rect.width > 0
          ? { x: rect.left, y: rect.top, width: rect.width, height: rect.height }
          : (playerState.bounds ?? { x: 0, y: 0, width: 800, height: 450 });
      const userAgent =
        sourceId === "hianime"
          ? null
          : sourceUsesCleanUa(sourceId)
            ? cleanUserAgentFor(navigator.userAgent)
            : null;
      if (sourceId === "hianime") hianimeStage = "player";
      bufferingArmed = true;
      const rustGeneration = await playerOpen({ sourceId, url, userAgent, bounds });
      if (generation !== playGeneration || snapshot.sourceId !== selectedSource) {
        // Superseded attempt: conditional-close only our own Rust generation
        // (Rust-side no-op if a newer open already bumped the generation).
        await playerClose(rustGeneration).catch(() => {});
        if (generation === playGeneration) {
          // Snapshot-only mismatch (no newer owner): clear loader state so
          // the UI cannot stick on the loading branch without a ready timer.
          resolvingHianime = false;
          hianimeStage = null;
          bufferingArmed = false;
          pendingStreamUrl = null;
          pendingStreamGeneration = 0;
          pendingSubtitles = [];
          playerStatus = "idle";
        }
        return;
      }
      openIdentity.byMe = true;
      openIdentity.generation = generation;
      openedRustGeneration = rustGeneration;
      openIdentity.sourceId = sourceId;
      if (pendingStreamGeneration === generation) {
        if (pendingStreamUrl) {
          playerState.capturedStream = { url: pendingStreamUrl, sourceId, at: Date.now() };
        }
        for (const sub of pendingSubtitles) {
          if (playerState.capturedSubtitles.length >= 50) break;
          if (!playerState.capturedSubtitles.some((s) => s.url === sub.url)) {
            playerState.capturedSubtitles = [...playerState.capturedSubtitles, sub];
          }
        }
      }
      bufferingArmed = false;
      pendingStreamUrl = null;
      pendingStreamGeneration = 0;
      pendingSubtitles = [];
      resolvingHianime = false;
      hianimeStage = null;
      if (hianimeMalId != null && introSkipMode !== "off") {
        const malId = hianimeMalId;
        void fetchAniSkipTimings(malId, 1).then((timings) => {
          if (generation !== playGeneration) return;
          if (!openIdentity.byMe || (playerStatus !== "playing" && playerStatus !== "loading")) return;
          skipTimings = timings;
          autoSkippedKey = null;
        });
      }
      openedProgressKey = progressKey;
      openedStream = {
        sourceId,
        url,
        title: title || mediaName,
        userAgent,
        progressKey,
      };
      setBlockedSessionSource(sourceId);
      lastProgressWriteAt = Date.now();
      clearReadyTimer();
      readyTimer = setTimeout(() => {
        if (generation !== playGeneration) return;
        if (openIdentity.byMe && playerStatus === "loading") {
          void closeOpenedPlayer();
          playerStatus = "error";
          playerError = "Player did not become ready in time. Switch source or try again.";
        }
      }, 20000);
    } catch (err) {
      if (generation !== playGeneration) return;
      resolvingHianime = false;
      hianimeStage = null;
      bufferingArmed = false;
      pendingStreamUrl = null;
      pendingStreamGeneration = 0;
      pendingSubtitles = [];
      playerStatus = "error";
      playerError = err instanceof Error ? err.message : "Could not open the player.";
    }
  }

  function selectSource(sourceId: SourceId) {
    const changed = sourceId !== selectedSource;
    if (changed) invalidatePendingPlay();
    if (changed) selectedSource = sourceId;
    try {
      localStorage.setItem("streambert_playerSource", JSON.stringify(sourceId));
    } catch {}
    if (changed && openIdentity.byMe && (playerStatus === "playing" || playerStatus === "loading")) {
      void startPlay(sourceId);
    }
  }

  function onSourceKeydown(event: KeyboardEvent) {
    const keys = ["ArrowDown", "ArrowRight", "ArrowUp", "ArrowLeft", "Home", "End"];
    if (!keys.includes(event.key)) return;
    event.preventDefault();
    const current = PLAYER_SOURCES.findIndex((s) => s.id === selectedSource);
    let next = current;
    if (event.key === "ArrowDown" || event.key === "ArrowRight") {
      next = (current + 1) % PLAYER_SOURCES.length;
    } else if (event.key === "ArrowUp" || event.key === "ArrowLeft") {
      next = (current - 1 + PLAYER_SOURCES.length) % PLAYER_SOURCES.length;
    } else if (event.key === "Home") {
      next = 0;
    } else if (event.key === "End") {
      next = PLAYER_SOURCES.length - 1;
    }
    const src = PLAYER_SOURCES[next];
    if (!src) return;
    selectSource(src.id);
    void tick().then(() => {
      const btns = sourceGroupEl?.querySelectorAll<HTMLButtonElement>('[role="radio"]');
      btns?.[next]?.focus();
    });
  }

  function openTrailer() {
    invalidatePendingPlay();
    trailerBtnEl?.focus();
    showTrailer = true;
  }

  function closeTrailer() {
    const wasOpen = openIdentity.byMe;
    if (openIdentity.byMe) {
      flushLastProgress();
      resetPlayerCapture();
    }
    if (openIdentity.byMe) {
      openIdentity.byMe = false;
      openIdentity.sourceId = null;
      openIdentity.generation = 0;
      openedRustGeneration = null;
      playerStatus = "idle";
      playerProgress = null;
      playerState.fullscreen = false;
    }
    if (wasOpen) pushDiscordIdle();
    else pushDiscordWatching();
    showTrailer = false;
    void tick().then(() => trailerBtnEl?.focus());
  }

  async function load() {
    const generation = ++loadGeneration;
    status = "loading";
    let apiKey: string | null = null;
    try {
      apiKey = await secureGet("tmdbToken");
    } catch {
      apiKey = null;
    }
    if (generation !== loadGeneration) return;
    if (!apiKey?.trim()) {
      onAuthError();
      return;
    }
    const token = apiKey.trim();
    // Upstream fetches details, videos and credits as separate requests;
    // videos/credits failures are swallowed there, details failure is fatal here.
    const [detailsResult, videosResult, creditsResult] = await Promise.allSettled([
      tmdbFetch<MovieDetails>(`/movie/${id}`, token),
      tmdbFetch<VideosResponse>(`/movie/${id}/videos`, token),
      tmdbFetch<CreditsResponse>(`/movie/${id}/credits`, token),
    ]);
    if (generation !== loadGeneration) return;
    if (detailsResult.status === "rejected") {
      const error: unknown = detailsResult.reason;
      if (error instanceof TmdbError && error.code === "auth") {
        status = "auth-error";
      } else if (error instanceof TmdbError && error.code === "unreachable") {
        status = "unreachable";
      } else {
        status = "error";
      }
      await tick();
      if (document.activeElement === document.body) headingEl?.focus();
      return;
    }
    details = detailsResult.value;
    if (videosResult.status === "fulfilled") {
      const videos = videosResult.value.results ?? [];
      // Exact upstream selection: first YouTube Trailer, else first YouTube video.
      const trailer =
        videos.find((v) => v.type === "Trailer" && v.site === "YouTube") ||
        videos.find((v) => v.site === "YouTube");
      trailerKey = trailer?.key ?? null;
    }
    if (creditsResult.status === "fulfilled") {
      castNames = (creditsResult.value.cast ?? [])
        .slice(0, 5)
        .flatMap((c) => (c.name ? [c.name] : []));
    }
    progressMap = getProgressMap();
    savedState = isSaved(globalThis.localStorage, "movie", id);
    void fetchMovieRating(id, token, getRatingCountry(storageGet("ratingCountry"))).then((r) => {
      if (generation === loadGeneration) ratingCert = r.cert;
    });
    pushDiscordWatching();
    watchedMap = getWatchedMap();
    storedSeconds = getProgressSeconds(progressKey);
    status = "ready";
    await tick();
    if (document.activeElement === document.body) headingEl?.focus();
  }

  // AniSkip auto-seek; manual mode shows the below-player button instead.
  $effect(() => {
    if (introSkipMode !== "auto" || !skipTimings || !playerProgress || playerStatus !== "playing") return;
    const decision = decideAutoSkip({
      mode: introSkipMode,
      timings: skipTimings,
      currentTime: playerProgress.currentTime,
      lastSkippedKey: autoSkippedKey,
      episodeKey: openedProgressKey ?? "",
    });
    if (decision.action === "seek") {
      autoSkippedKey = decision.key;
      void playerControl("seek", decision.endTime).catch(() => {});
    } else if (decision.action === "rearm") {
      autoSkippedKey = null;
    }
  });

  // Blocked-stats (M6-3): session counters reset per media (movie id,
  // upstream useBlockedStats(item.id)); all-time + deltas init once.
  $effect(() => {
    resetSession(id);
  });
  $effect(() => {
    void initBlockStats();
  });

  // Publish selection for M2-3 (bounds handled by the observer effect below).
  $effect(() => {
    playerState.selectedSourceId = selectedSource;
    playerState.season = null;
    playerState.episode = null;
  });

  $effect(() => {
    const bounds = playerState.bounds;
    void playerStatus;
    if (!openIdentity.byMe || !bounds) return;
    if (boundsTimer) clearTimeout(boundsTimer);
    boundsTimer = setTimeout(() => {
      if (openIdentity.byMe) void playerSetBounds(bounds).catch(() => {});
    }, 120);
  });

  // Track the player placeholder bounds (viewport-relative) for M2-3.
  function trackPlayerBounds(node: HTMLDivElement) {
    const update = () => {
      const rect = node.getBoundingClientRect();
      playerState.bounds = {
        width: rect.width,
        height: rect.height,
        x: rect.left,
        y: rect.top,
      };
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(node);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, { capture: true, passive: true });
    return {
      destroy() {
        observer.disconnect();
        window.removeEventListener("resize", update);
        window.removeEventListener("scroll", update, { capture: true });
        playerState.bounds = null;
      },
    };
  }

  $effect(() => {
    const active =
      gamepadState.enabled &&
      (playerStatus === "playing" ||
        playerStatus === "loading" ||
        pipProgressSession !== null);
    setPlayerGamepadActive(active);
    return () => setPlayerGamepadActive(false);
  });

  onMount(() => {
    void load();
    focusHeading();
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    void (async () => {
      const results = await Promise.allSettled([
        onPlayerReady((payload) => {
          if (openIdentity.byMe && openIdentity.generation === playGeneration && payload.sourceId === openIdentity.sourceId && playerStatus === "loading") {
            clearReadyTimer();
            playerStatus = "playing";
          }
        }),
        onPlayerProgress((payload) => {
          // Pip session (main player already closed): persist progress
          // keyed by the opened episode/movie, but never drive the closed
          // player's UI, timers, or last-progress snapshot.
          if (pipProgressSession && payload.sourceId === pipProgressSession.sourceId) {
            if (payload.duration > 0) {
              lastPipSnapshot = {
                key: pipProgressSession.progressKey,
                currentTime: payload.currentTime,
                duration: payload.duration,
              };
              const pipPauseTransition = payload.paused && !pipPrevPaused;
              pipPrevPaused = payload.paused;
              const now = Date.now();
              if (pipPauseTransition || (!payload.paused && now - lastPipProgressWriteAt >= 5000)) {
                writeProgressSnapshot(
                  pipProgressSession.progressKey,
                  payload.currentTime,
                  payload.duration,
                );
                lastPipProgressWriteAt = now;
              }
            }
            return;
          }
          if (
            !openIdentity.byMe ||
            openIdentity.generation !== playGeneration ||
            !openIdentity.sourceId ||
            payload.sourceId !== openIdentity.sourceId
          ) {
            return;
          }
          const pauseTransition = payload.paused && !prevPaused;
          prevPaused = payload.paused;
          playerProgress = {
            currentTime: payload.currentTime,
            duration: payload.duration,
            paused: payload.paused,
          };
          if (payload.duration > 0) {
            const key = openedProgressKey ?? progressKey;
            lastProgressSnapshot = {
              key,
              currentTime: payload.currentTime,
              duration: payload.duration,
              generation: openIdentity.generation,
            };
            const now = Date.now();
            if (pauseTransition || (!payload.paused && now - lastProgressWriteAt >= 5000)) {
              writeProgressSnapshot(key, payload.currentTime, payload.duration);
              lastProgressWriteAt = now;
            }
          }
        }),
        onM3u8Found((payload) => {
          const url = payload.url;
          if (!url) return;
          // Pip-originated captures carry the pip session sourceId and must
          // never land in the (closed or re-opening) main player's capture.
          if (payload.sourceId && payload.sourceId !== openIdentity.sourceId) return;
          if (!openIdentity.byMe) {
            if (bufferingArmed && playerStatus === "loading") {
              pendingStreamUrl = url;
              pendingStreamGeneration = playGeneration;
            }
            return;
          }
          if (openIdentity.generation !== playGeneration || !openIdentity.sourceId) return;
          if (playerState.capturedStream?.url !== url) {
            playerState.downloadRequested = null;
          }
          playerState.capturedStream = { url, sourceId: openIdentity.sourceId, at: Date.now() };
        }),
        onSubtitleFound((payload) => {
          if (!payload?.url) return;
          if (payload.sourceId && payload.sourceId !== openIdentity.sourceId) return;
          if (!openIdentity.byMe) {
            if (bufferingArmed && playerStatus === "loading") {
              if (pendingSubtitles.length < 50 && !pendingSubtitles.some((s) => s.url === payload.url)) {
                pendingSubtitles = [...pendingSubtitles, { url: payload.url, lang: payload.lang || "unknown" }];
              }
              pendingStreamGeneration = playGeneration;
            }
            return;
          }
          if (openIdentity.generation !== playGeneration || !openIdentity.sourceId) return;
          if (playerState.capturedSubtitles.some((sub) => sub.url === payload.url)) return;
          if (playerState.capturedSubtitles.length >= 50) return;
          playerState.capturedSubtitles = [
            ...playerState.capturedSubtitles,
            { url: payload.url, lang: payload.lang || "unknown" },
          ];
        }),
        onHianimeProgress((stage) => {
          if (resolvingHianime) hianimeStage = stage;
        }),
        onPlayerFullscreen(({ active, sourceId }) => {
          if (sourceId && sourceId !== openIdentity.sourceId) return;
          playerState.fullscreen = active && openIdentity.byMe;
        }),
        onPipWindowClosed((payload) => {
          if (!pipProgressSession) return;
          if (payload.sourceId && payload.sourceId !== pipProgressSession.sourceId) return;
          flushPipProgress();
          pipProgressSession = null;
          setBlockedSessionSource(null);
          lastPipSnapshot = null;
          pipPrevPaused = false;
        }),
        onPlayerGamepadExit((payload) => {
          const match = matchPlayerGamepadExit(
            payload,
            openIdentity.byMe ? openIdentity.sourceId : null,
            pipProgressSession?.sourceId ?? null,
          );
          if (match === "pip") {
            void closePipWindow().catch(() => {});
            return;
          }
          if (match !== "main") return;
          playerStatus = "idle";
          void closeOpenedPlayer();
          onBack();
        }),

      ]);
      for (const result of results) {
        if (result.status !== "fulfilled") continue;
        if (disposed) result.value();
        else unlisteners.push(result.value);
      }
    })();
    return () => {
      disposed = true;
      playGeneration++;
      loadGeneration++;
      for (const unlisten of unlisteners) unlisten();
      clearReadyTimer();
      if (boundsTimer) {
        clearTimeout(boundsTimer);
        boundsTimer = undefined;
      }
      if (openIdentity.byMe) void closeOpenedPlayer(true);
      flushPipProgress();
      if (pipProgressSession) {
        // Retire an adopted pop-out instead of orphaning its window on
        // unmount. Mid-hand-off unmounts also trip popOutPlayer's
        // generation check, which re-retires harmlessly (Rust no-op).
        pipProgressSession = null;
        lastPipSnapshot = null;
        pipPrevPaused = false;
        void closePipWindow().catch(() => {});
      }
      resetPlayerCapture();
      playerState.fullscreen = false;
      playerState.selectedSourceId = "vidrift";
      playerState.season = null;
      playerState.episode = null;
    };
  });
</script>

<div>
  <div class="mb-4">
    <Button variant="ghost" size="sm" onclick={onBack} aria-label={t("movie.back")}>
      ← {t("movie.back")}
    </Button>
  </div>

  {#if status === "loading"}
    <h1 {@attach captureHeading} tabindex="-1" class="sr-only outline-none">
      Loading…
    </h1>
    <span class="sr-only" role="status">Loading movie</span>
    <div aria-hidden="true" class="overflow-hidden rounded-xl border border-border">
      <div class="aspect-[16/9] animate-pulse bg-muted sm:aspect-[21/9]"></div>
      <div class="flex gap-5 p-6">
        <div class="hidden aspect-[2/3] w-36 shrink-0 animate-pulse rounded-lg bg-muted sm:block"></div>
        <div class="min-w-0 flex-1">
          <div class="h-8 w-2/3 animate-pulse rounded bg-muted"></div>
          <div class="mt-3 h-4 w-1/3 animate-pulse rounded bg-muted"></div>
          <div class="mt-4 space-y-2">
            <div class="h-3 w-full animate-pulse rounded bg-muted"></div>
            <div class="h-3 w-5/6 animate-pulse rounded bg-muted"></div>
            <div class="h-3 w-4/6 animate-pulse rounded bg-muted"></div>
          </div>
        </div>
      </div>
    </div>
  {:else if status === "auth-error"}
    <div class="rounded-lg border border-destructive/50 bg-card p-4" role="alert">
      <h1
        {@attach captureHeading}
        tabindex="-1"
        class="rounded font-medium text-destructive outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {t("setup.errors.invalidToken.title")}
      </h1>
      <p class="mt-1 text-sm text-muted-foreground">{t("setup.errors.invalidToken.body")}</p>
      <Button class="mt-3" onclick={onAuthError}>Replace token</Button>
    </div>
  {:else if status === "unreachable"}
    <div class="rounded-lg border border-border bg-card p-4" role="alert">
      <h1
        {@attach captureHeading}
        tabindex="-1"
        class="rounded font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {t("home.offline.title")}
      </h1>
      <p class="mt-1 text-sm text-muted-foreground">{t("home.offline.text")}</p>
      <Button class="mt-3" onclick={() => void load()}>{t("home.offline.retry")}</Button>
    </div>
  {:else if status === "error"}
    <div class="rounded-lg border border-border bg-card p-4" role="alert">
      <h1
        {@attach captureHeading}
        tabindex="-1"
        class="rounded font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {t("setup.errors.unexpected.title")}
      </h1>
      <p class="mt-1 text-sm text-muted-foreground">{t("setup.errors.unexpected.body")}</p>
      <Button class="mt-3" onclick={() => void load()}>{t("home.offline.retry")}</Button>
    </div>
  {:else if details}
    <section class="relative overflow-hidden rounded-xl border border-border">
      {#if backdropUrl}
        <div
          aria-hidden="true"
          class="absolute inset-0 bg-cover bg-center"
          style:background-image={`url("${backdropUrl}")`}
        ></div>
      {/if}
      <div
        aria-hidden="true"
        class="absolute inset-0 bg-gradient-to-t from-background via-background/80 to-background/30"
      ></div>
      <div class="relative flex gap-5 p-6">
        {#if posterUrl}
          <img
            src={posterUrl}
            alt={title}
            loading="eager"
            fetchpriority="high"
            class="aspect-[2/3] w-36 shrink-0 rounded-lg bg-muted object-cover sm:w-44"
          />
        {:else}
          <div
            aria-hidden="true"
            class="aspect-[2/3] w-36 shrink-0 rounded-lg bg-muted sm:w-44"
          ></div>
        {/if}
        <div class="min-w-0 flex-1">
          <p class="text-xs font-medium tracking-wide text-muted-foreground uppercase">
            {t("common.movie")}
          </p>
          <h1
            {@attach captureHeading}
            tabindex="-1"
            class="mt-1 rounded text-3xl font-semibold tracking-tight outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            {title}
          </h1>
          {#if genres.length > 0}
            <div class="mt-3 flex flex-wrap gap-1.5">
              {#each genres as genre (genre.id)}
                <span
                  class="rounded-full border border-border bg-background/60 px-2 py-0.5 text-xs"
                >
                  {genre.name}
                </span>
              {/each}
            </div>
          {/if}
          <div class="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground">
            {#if rating}
              <span>★ {rating}</span>
            {/if}
            {#if ratingCert}
              <span class="rounded border border-border px-1.5 py-0.5 text-xs">{ratingCert}</span>
            {/if}
            {#if year}
              <span>{year}</span>
            {/if}
            {#if details.runtime}
              <span>{t("movie.runtimeMin", { runtime: details.runtime })}</span>
            {/if}
            {#if details.original_language}
              <span>{details.original_language.toUpperCase()}</span>
            {/if}
          </div>
          {#if details.overview}
            <p class="mt-3 line-clamp-4 text-sm leading-relaxed text-muted-foreground">
              {details.overview}
            </p>
          {/if}
          {#if continueText}
            <p class="mt-3 text-xs text-muted-foreground">{continueText}</p>
          {/if}
          {#if castNames.length > 0}
            <p class="mt-3 text-sm text-muted-foreground">
              <span class="font-medium text-foreground">{t("movie.cast")}:</span>
              {castNames.join(", ")}
            </p>
          {/if}
          <div class="mt-4 flex flex-wrap gap-2">
            <button
              type="button"
              class={buttonVariants({ variant: "secondary" })}
              aria-pressed={savedState}
              onclick={toggleSave}
            >
              {savedState ? t("movie.saved") : t("movie.save")}
            </button>
            <button
              type="button"
              class={buttonVariants({ variant: "ghost" })}
              aria-pressed={!!watchedMap[progressKey]}
              onclick={toggleWatched}
            >
              {watchedMap[progressKey] ? t("movie.watched") : t("movie.markWatched")}
            </button>
            <button
              type="button"
              class={buttonVariants({ variant: "secondary" })}
              onclick={() => (showSubtitles = true)}
            >
              {t("downloadModal.subtitles")}
            </button>
          </div>
          {#if trailerKey}
            <div class="mt-4 flex flex-wrap gap-2">
              <button
                type="button"
                bind:this={trailerBtnEl}
                onclick={openTrailer}
                class={buttonVariants({ variant: "secondary" })}
              >
                {t("movie.trailer")}
              </button>
            </div>
          {/if}
        </div>
      </div>
    </section>

    <section class="mt-8">
      <h2 id="movie-source-label" class="text-lg font-medium">{t("movie.source")}</h2>
      <div
        bind:this={sourceGroupEl}
        role="radiogroup"
        aria-labelledby="movie-source-label"
        tabindex="-1"
        class="mt-3 grid gap-1.5 sm:grid-cols-2"
        onkeydown={onSourceKeydown}
      >
        {#each PLAYER_SOURCES as src (src.id)}
          <button
            type="button"
            role="radio"
            aria-checked={selectedSource === src.id}
            tabindex={selectedSource === src.id ? 0 : -1}
            onclick={() => selectSource(src.id)}
            class="flex items-center gap-2 rounded-lg border px-3 py-2 text-left text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring {selectedSource ===
            src.id
              ? 'border-primary bg-muted text-foreground'
              : 'border-border text-muted-foreground hover:bg-muted hover:text-foreground'}"
          >
            <span>{src.label}</span>
            {#if src.tag}
              <span
                class="rounded bg-primary px-1.5 py-0.5 text-[10px] font-semibold text-primary-foreground"
              >
                {src.tag}
              </span>
            {/if}
            {#if src.note}
              <span class="ml-auto text-xs text-muted-foreground">{src.note}</span>
            {/if}
          </button>
        {/each}
      </div>

      {#if selectedSource === "hianime"}
        <p class="mt-2 text-xs text-muted-foreground">{dubMode === "dub" ? "Dub" : "Sub"}</p>
      {/if}
      <div
        data-testid="player-container"
        bind:this={playerContainerEl}
        {@attach trackPlayerBounds}
        class="relative mt-4 flex aspect-video w-full items-center justify-center overflow-hidden rounded-lg bg-black"
      >
        {#if playerStatus === "idle"}
          <div class="flex flex-col items-center gap-3 px-4 text-center">
            <Button onclick={() => void startPlay()} disabled={playDisabled}>
              ▶ Play with {selectedSourceLabel}
            </Button>
            <p class="text-xs text-muted-foreground">{selectedSourceLabel}</p>
          </div>
        {:else if playerStatus === "loading"}
          {#if resolvingHianime || hianimeStage}
            <div class="flex flex-col items-center gap-3 px-4 text-center">
              <p class="text-sm text-muted-foreground">{t("hianimeLoader.lookingUpMovie")}</p>
              <div role="status" class="flex min-w-48 flex-col gap-1 text-left">
                {#each HI_STAGES as stepId, i (stepId)}
                  <p
                    class="text-xs {i < stageIndex
                      ? 'text-muted-foreground'
                      : i === stageIndex
                        ? 'font-semibold text-foreground'
                        : 'text-muted-foreground opacity-50'}"
                  >
                    <span aria-hidden="true">{i < stageIndex ? "✓" : i === stageIndex ? "●" : "○"}</span>
                    {t("hianimeLoader.steps." + stepId)}
                  </p>
                {/each}
              </div>
            </div>
          {:else}
            <p role="status" class="text-sm text-muted-foreground">Loading player…</p>
          {/if}
        {:else if playerStatus === "error"}
          <div class="flex flex-col items-center gap-3 px-4 text-center" role="alert">
            <p class="text-sm text-destructive">{playerError ?? "Could not open the player."}</p>
            <Button onclick={() => void startPlay()}>Retry</Button>
            <p class="text-xs text-muted-foreground">Switch source above and try again.</p>
          </div>
        {/if}
      </div>
      {#if playerStatus === "playing" && playerProgress}
        <p class="mt-2 text-xs text-muted-foreground">
          Playing {fmtDuration(playerProgress.currentTime)} / {fmtDuration(playerProgress.duration)}
        </p>
      {/if}
      {#if playerStatus === "playing" || playerStatus === "loading"}
        <div class="mt-3 flex flex-wrap items-center gap-3">
          <Button onclick={requestDownload} disabled={!canDownload}>
            Download with {downloadSourceLabel}
          </Button>
          <Button
            onclick={() => setBlockedModalOpen(true)}
            title={t("movie.blockedAdsTrackers")}
            aria-label={blockedStats.sessionTotal > 0
              ? t("movie.blockedAdsTrackersCount", { count: blockedStats.sessionTotal })
              : t("movie.blockedAdsTrackers")}
          >
            <svg aria-hidden="true" class="size-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l7 3v5c0 4.6-3 8.6-7 10-4-1.4-7-5.4-7-10V6l7-3z" /><path d="M9.8 9.8l4.4 4.4M14.2 9.8l-4.4 4.4" /></svg>
            {#if blockedStats.sessionTotal > 0}
              <span class="inline-flex min-w-5 items-center justify-center rounded-full bg-foreground/10 px-1 text-xs font-semibold tabular-nums">{blockedStats.sessionTotal}</span>
            {/if}
          </Button>
          <Button
            onclick={popOutPlayer}
            disabled={!canPopOut || poppingOut}
            aria-label={t("movie.popOutPlayer")}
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
              <rect x="2" y="4" width="20" height="16" rx="2" />
              <rect x="12" y="12" width="6" height="4" rx="1" />
            </svg>
            {t("movie.popOutPlayer")}
          </Button>
          {#if skipSegment}
            <Button onclick={skipNow}>
              {t("tv.player.skip")} {skipSegment === "intro"
                ? t("tv.player.intro")
                : t("tv.player.outro")}
            </Button>
          {/if}
        </div>
        {#if popoutError}
          <p class="mt-2 text-sm text-destructive" role="alert">{popoutError}</p>
        {/if}
        {#if playerState.capturedSubtitles.length > 0}
          <div class="mt-2 flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
            <span>Subtitles:</span>
            {#each playerState.capturedSubtitles as sub (sub.url)}
              <span class="rounded-full border border-border px-2 py-0.5">{sub.lang}</span>
            {/each}
          </div>
        {/if}
      {/if}
    </section>

    {#if showSubtitles}
      <SubtitleDownloaderModal
        open={showSubtitles}
        context={{ kind: "stream", title, tmdbId: id, mediaType: "movie" }}
        onClose={() => (showSubtitles = false)}
      />
    {/if}
    {#if showTrailer && trailerKey}
      <TrailerModal
        trailerKey={trailerKey}
        title={title}
        label={t("movie.trailer")}
        onClose={closeTrailer}
      />
    {/if}

    {#if blockedStats.showModal}
      <BlockedStatsModal
        sessionDomains={getSessionDomainsSorted()}
        sessionTotal={blockedStats.sessionTotal}
        alltimeTotal={blockedStats.alltimeTotal}
        onClose={() => setBlockedModalOpen(false)}
      />
    {/if}

    {#if downloadSnapshot}
      <DownloadModal
        open
        streamUrl={downloadSnapshot.url}
        title={mediaName}
        media={{
          tmdbId: id,
          mediaType: "movie",
          season: null,
          episode: null,
          posterPath: details?.poster_path ?? null,
        }}
        mediaId={id}
        subtitles={downloadSnapshot.subtitles}
        onClose={closeDownloadModal}
        onStarted={handleDownloadStarted}
      />
    {/if}
  {/if}
</div>