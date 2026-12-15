import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  isPermissionGranted,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import {
  normalizeM3u8Found,
  normalizePipWindowClosed,
  normalizePlayerFullscreen,
  type M3u8FoundPayload,
  type PipWindowClosedPayload,
  type PlayerFullscreenPayload,
} from "./pip";
import type { LegacyDataCheck, LegacyImportResult } from "./migration";
import {
  normalizeBlockStatsSnapshot,
  normalizeBlockedDelta,
  type BlockedDelta,
} from "./blockstats";
import {
  normalizePlayerGamepadExit,
  type PlayerGamepadExitPayload,
} from "./gamepad";

export type { PlayerGamepadExitPayload };

export type { LegacyDataCheck, LegacyImportResult };
export type {
  M3u8FoundPayload,
  PipWindowClosedPayload,
  PlayerFullscreenPayload,
} from "./pip";

export function secureGet(key: string): Promise<string | null> {
  return invoke<string | null>("secure_get", { key });
}

export function secureSet(key: string, value: string): Promise<void> {
  return invoke<void>("secure_set", { key, value });
}

export function getAppVersion(): Promise<string> {
  return invoke<string>("get_app_version");
}

export function getPlatform(): Promise<string> {
  return invoke<string>("get_platform");
}

export async function openExternal(url: string): Promise<void> {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    throw new Error("Invalid URL");
  }
  const isYouTubeWatch =
    parsed.hostname === "www.youtube.com" &&
    parsed.pathname === "/watch" &&
    !!parsed.searchParams.get("v");
  const isWyzieDashboard =
    parsed.hostname === "store.wyzie.io" && parsed.pathname === "/dashboard";
  const isReleasePage =
    (parsed.hostname === "github.com" || parsed.hostname === "codeberg.org") &&
    (parsed.pathname === "/Michael-Obele/streambert-tauri/releases" ||
      parsed.pathname.startsWith("/Michael-Obele/streambert-tauri/releases/"));
  if (
    parsed.protocol !== "https:" ||
    parsed.username !== "" ||
    parsed.password !== "" ||
    (!isYouTubeWatch && !isWyzieDashboard && !isReleasePage)
  ) {
    throw new Error("Only YouTube watch, Wyzie dashboard, and Streambert release URLs can be opened externally");
  }
  return openUrl(parsed.href);
}

export interface PlayerBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PlayerOpenArgs {
  sourceId: string;
  url: string;
  userAgent?: string | null;
  bounds: PlayerBounds;
}

export interface PlayerReadyPayload {
  sourceId: string;
}

export interface PlayerProgressPayload {
  currentTime: number;
  duration: number;
  paused: boolean;
  sourceId: string;
}

export interface SubtitleFoundPayload {
  url: string;
  lang: string;
  sourceId?: string;
}

export interface PlayerControlResultPayload {
  action: string;
  ok: boolean;
  sourceId?: string;
}

export function playerOpen(args: PlayerOpenArgs): Promise<number> {
  return invoke<number>("player_open", {
    args: {
      sourceId: args.sourceId,
      url: args.url,
      userAgent: args.userAgent ?? null,
      bounds: args.bounds,
    },
  });
}

export function playerSetBounds(bounds: PlayerBounds): Promise<void> {
  return invoke<void>("player_set_bounds", { bounds });
}

// Generation-aware conditional close: pass the Rust generation returned by
// playerOpen to close only that open (stale attempts become no-ops Rust-side);
// omit it to force-close (page-unmount semantics).
export function playerClose(generation?: number | null): Promise<void> {
  return invoke<void>("player_close", { generation: generation ?? null });
}

export function playerControl(action: string, value?: number | null): Promise<void> {
  return invoke<void>("player_control", { action, value: value ?? null });
}

// In-player gamepad gate (fix round): mirrors the SettingsPage toggle into
// the Rust appdata store that gates hook injection (player + pip).
export function setGamepadEnabled(enabled: boolean): Promise<void> {
  return invoke<void>("set_gamepad_enabled", { enabled });
}

export function onPlayerReady(
  cb: (payload: PlayerReadyPayload) => void,
): Promise<UnlistenFn> {
  return listen<PlayerReadyPayload>("player-ready", (event) => cb(event.payload));
}

// Player emits a bare string URL; pip emits {url, sourceId} so pop-out
// captures can be told apart on the shared event name. Normalizes both
// (pure normalizer in ./pip, unit-tested there).
export function onM3u8Found(
  cb: (payload: M3u8FoundPayload) => void,
): Promise<UnlistenFn> {
  return listen<unknown>("m3u8-found", (event) => cb(normalizeM3u8Found(event.payload)));
}

export function onSubtitleFound(
  cb: (payload: SubtitleFoundPayload) => void,
): Promise<UnlistenFn> {
  return listen<SubtitleFoundPayload>("subtitle-found", (event) => cb(event.payload));
}

export function onPlayerProgress(
  cb: (payload: PlayerProgressPayload) => void,
): Promise<UnlistenFn> {
  return listen<PlayerProgressPayload>("player-progress", (event) => cb(event.payload));
}

// Player emits a bare boolean; pip emits {active, sourceId}. Normalizes
// both (pure normalizer in ./pip, unit-tested there).
export function onPlayerFullscreen(
  cb: (payload: PlayerFullscreenPayload) => void,
): Promise<UnlistenFn> {
  return listen<unknown>("player-fullscreen", (event) =>
    cb(normalizePlayerFullscreen(event.payload)),
  );
}

// In-player B-button exit (Task 24): Rust emits {sourceId} on both the
// main-player and pip drains. Normalizer + session matcher are pure and
// unit-tested in ./gamepad.
export function onPlayerGamepadExit(
  cb: (payload: PlayerGamepadExitPayload) => void,
): Promise<UnlistenFn> {
  return listen<unknown>("player-gamepad-exit", (event) =>
    cb(normalizePlayerGamepadExit(event.payload)),
  );
}

export function onPlayerControlResult(
  cb: (payload: PlayerControlResultPayload) => void,
): Promise<UnlistenFn> {
  return listen<PlayerControlResultPayload>("player-control-result", (event) =>
    cb(event.payload),
  );
}

// ── Pop-out (PiP) window (Task 22) ────────────────────────────────────────────
// Mirrors src-tauri/src/commands/pip.rs: open_pip_window(PipOpenArgs
// {url, title, userAgent, sourceId} — camelCase serde) and
// close_pip_window. A second open navigates + reuses the existing pip
// window Rust-side. The "pip-window-closed" lifecycle event rides the
// main window as {sourceId} (legacy bare/null payloads normalized in
// ./pip). No pip-window-maximized listener: nothing consumes it.

export interface PipOpenArgs {
  sourceId?: string | null;
  url: string;
  title?: string | null;
  userAgent?: string | null;
}

export function openPipWindow(args: PipOpenArgs): Promise<void> {
  return invoke<void>("open_pip_window", {
    args: {
      sourceId: args.sourceId ?? null,
      url: args.url,
      title: args.title ?? null,
      userAgent: args.userAgent ?? null,
    },
  });
}

export function closePipWindow(): Promise<void> {
  return invoke<void>("close_pip_window");
}

export function onPipWindowClosed(
  cb: (payload: PipWindowClosedPayload) => void,
): Promise<UnlistenFn> {
  return listen<unknown>("pip-window-closed", (event) =>
    cb(normalizePipWindowClosed(event.payload)),
  );
}


// ── Legacy Electron data migration (Task 22) ──────────────────────────────────
// Mirrors src-tauri/src/commands/storage.rs LegacyDataCheck /
// LegacyImportResult exactly (camelCase; booleans + counts only — no file
// contents or secret values ever cross this boundary).

export function checkLegacyData(): Promise<LegacyDataCheck> {
  return invoke<LegacyDataCheck>("check_legacy_data");
}

export function importLegacyData(): Promise<LegacyImportResult> {
  return invoke<LegacyImportResult>("import_legacy_data");
}

// ── HiAnime (M4) ──────────────────────────────────────────────────────────────
// Mirrors src-tauri/src/commands/hianime.rs ResolveArgs/ResolveResult +
// DebugArgs and hianime_server.rs HianimePlayerArgs/HianimePlayerUrl exactly
// (camelCase serde renames; subtitle entries carry url/label/lang).

export interface HianimeResolveArgs {
  title?: string | null;
  seasonNumber?: number | null;
  episodeNumber?: number | null;
  isMovie?: boolean | null;
  translationType?: string | null;
  dub?: boolean | null;
  anilistId?: unknown;
}

export interface HianimeSubtitle {
  url: string;
  label: string;
  lang?: string | null;
}

export interface HianimeResolveResult {
  ok: boolean;
  url?: string | null;
  streamUrl?: string | null;
  subtitles: HianimeSubtitle[];
  subtitle?: string | null;
  referer?: string | null;
  resolution?: string | null;
  sourceName?: string | null;
  isDirectMp4?: boolean | null;
  malId?: number | null;
  searchTitle?: string | null;
  matchedTitle?: string | null;
  error?: string | null;
}

export interface HianimePlayerArgs {
  streamUrl?: string | null;
  subtitles: HianimeSubtitle[];
  subtitle?: string | null;
  referer?: string | null;
  startTime?: number | null;
}

export interface HianimePlayerUrlResult {
  ok: boolean;
  playerUrl?: string | null;
  error?: string | null;
}

export interface HianimeDebugArgs {
  epId?: unknown;
  showId?: unknown;
  title?: string | null;
  mode?: string | null;
  season?: unknown;
}

export function resolveHianime(args: HianimeResolveArgs): Promise<HianimeResolveResult> {
  return invoke<HianimeResolveResult>("resolve_hianime", { args });
}

export function hianimePlayerUrl(args: HianimePlayerArgs): Promise<HianimePlayerUrlResult> {
  return invoke<HianimePlayerUrlResult>("hianime_player_url", { args });
}

export function debugHianime(args?: HianimeDebugArgs | null): Promise<string> {
  return invoke<string>("debug_hianime", { args: args ?? null });
}

export function onHianimeProgress(cb: (stage: string) => void): Promise<UnlistenFn> {
  return listen<{ stage: string }>("hianime-progress", (event) => cb(event.payload.stage));
}

export type BlockStatsSnapshot = BlockedDelta;

export interface BlockedStatsUpdatePayload extends BlockedDelta {
  /** Legacy bare-count field, kept optional for raw payload typing. */
  count?: number;
  sourceId?: string;
}

/** All-time blocked-request counters (Rust blockstats store, M6-3). */
export function getBlockStats(): Promise<BlockStatsSnapshot> {
  return invoke<BlockStatsSnapshot>("get_block_stats").then((stats) =>
    normalizeBlockedDelta(stats),
  );
}

// Blocked-request batched deltas (M6-3): one {total, domains} emit per
// drain cycle from the player and pip drains (pip adds sourceId); the
// legacy bare {count} shape is normalized to {total, domains:{}}.
// api.ts remains the sole listen site for player events.
export function onBlockedStatsUpdate(
  cb: (payload: BlockedStatsUpdatePayload) => void,
): Promise<UnlistenFn> {
  return listen<unknown>("blocked-stats-update", (event) => {
    const raw = event.payload;
    const sourceId =
      raw !== null &&
      typeof raw === "object" &&
      !Array.isArray(raw) &&
      typeof (raw as { sourceId?: unknown }).sourceId === "string"
        ? (raw as { sourceId: string }).sourceId
        : undefined;
    cb({ ...normalizeBlockedDelta(raw), ...(sourceId ? { sourceId } : {}) });
  });
}

/**
 * Post-merge absolute block-stats refresh (micro-fix item 5): emitted by
 * the Rust legacy import after merge_imported_snapshot; payload is the
 * absolute {total, domains}. Invalid payloads are dropped here.
 */
export function onBlockStatsSnapshot(
  cb: (snap: BlockedDelta) => void,
): Promise<UnlistenFn> {
  return listen<unknown>("block-stats-snapshot", (event) => {
    const snap = normalizeBlockStatsSnapshot(event.payload);
    if (snap) cb(snap);
  });
}

// ── Downloads (M3) ────────────────────────────────────────────────────────────
// Mirrors src-tauri/src/commands/downloads.rs + external_player.rs +
// local_media.rs exactly. Tauri argument keys are the camelCase forms of
// the Rust snake_case parameters; struct fields follow each struct's serde
// rename (RunDownloadArgs/OpenStreamExternalArgs/ScanEntry are camelCase,
// DownloadEntry fields are renamed per-field, SubtitleEntry.file_id is
// snake_case).

export interface SubtitleEntry {
  url: string;
  lang?: string | null;
  name?: string | null;
  file_id?: unknown;
  [key: string]: unknown;
}

export interface SubtitlePathEntry {
  lang: string;
  path: string;
  file_id?: unknown;
}

export interface DownloadEntry {
  id: string;
  name: string;
  m3u8Url: string;
  downloadPath: string;
  filePath: string | null;
  status: string;
  progress: number;
  speed: string;
  size: string;
  totalFragments: number;
  completedFragments: number;
  lastMessage: string;
  startedAt: number;
  completedAt: number | null;
  mediaId: unknown;
  mediaType: unknown;
  season: unknown;
  episode: unknown;
  posterPath: string | null;
  tmdbId: unknown;
  subtitles: SubtitleEntry[];
  subtitlePaths: SubtitlePathEntry[];
  logPath: string | null;
}

export interface CheckDownloaderResult {
  exists: boolean;
  reason?: string;
  token?: string;
}

export interface RunDownloadArgs {
  token: string;
  m3u8Url: string;
  name?: string | null;
  downloadPath: string;
  mediaId?: unknown;
  mediaType?: unknown;
  season?: unknown;
  episode?: unknown;
  posterPath?: string | null;
  tmdbId?: unknown;
  subtitles: SubtitleEntry[];
}

export interface RunDownloadResult {
  ok: boolean;
  error?: string;
  id?: string;
}

export interface DeleteDownloadResult {
  ok: boolean;
  error?: string;
}

export interface ScanEntry {
  filePath: string;
  name: string;
  size: string;
  ext: string;
}

export interface ConfirmClosePayload {
  count: number;
}

export interface OpenStreamExternalArgs {
  url: string;
  title?: string | null;
  subtitles?: unknown;
}

export interface StreamLaunchResult {
  ok: boolean;
  error?: string;
  player?: string;
}

export interface DownloadProgressPayload {
  id: string;
  status?: string;
  progress?: number;
  speed?: string;
  size?: string;
  lastMessage?: string;
  filePath?: string | null;
  name?: string;
  completedAt?: number | null;
  completedFragments?: number;
  totalFragments?: number;
  logPath?: string | null;
  subtitlePaths?: SubtitlePathEntry[];
  [key: string]: unknown;
}

export function checkDownloader(folderPath: string): Promise<CheckDownloaderResult> {
  return invoke<CheckDownloaderResult>("check_downloader", { folderPath });
}

export function runDownload(args: RunDownloadArgs): Promise<RunDownloadResult> {
  return invoke<RunDownloadResult>("run_download", {
    args: {
      token: args.token,
      m3u8Url: args.m3u8Url,
      name: args.name ?? null,
      downloadPath: args.downloadPath,
      mediaId: args.mediaId ?? null,
      mediaType: args.mediaType ?? null,
      season: args.season ?? null,
      episode: args.episode ?? null,
      posterPath: args.posterPath ?? null,
      tmdbId: args.tmdbId ?? null,
      subtitles: args.subtitles,
    },
  });
}

export function getDownloads(): Promise<DownloadEntry[]> {
  return invoke<DownloadEntry[]>("get_downloads");
}

export function deleteDownload(
  id: string,
  filePath?: string | null,
): Promise<DeleteDownloadResult> {
  return invoke<DeleteDownloadResult>("delete_download", {
    id,
    filePath: filePath ?? null,
  });
}

export function showInFolder(path: string): Promise<void> {
  return invoke<void>("show_in_folder", { path });
}

export function fileExists(path: string): Promise<boolean> {
  return invoke<boolean>("file_exists", { path });
}

export function scanDirectory(path: string): Promise<ScanEntry[]> {
  return invoke<ScanEntry[]>("scan_directory", { path });
}

export function getVideoDuration(path: string): Promise<number> {
  return invoke<number>("get_video_duration", { path });
}

export function openPathAtTime(
  filePath: string,
  seconds: number | null | undefined,
  subtitlePaths: unknown,
): Promise<void> {
  return invoke<void>("open_path_at_time", {
    filePath,
    seconds: seconds ?? null,
    subtitlePaths: subtitlePaths ?? null,
  });
}

export function openStreamExternal(
  args: OpenStreamExternalArgs,
): Promise<StreamLaunchResult> {
  return invoke<StreamLaunchResult>("open_stream_external", {
    args: {
      url: args.url,
      title: args.title ?? null,
      subtitles: args.subtitles ?? null,
    },
  });
}

export function localMediaUrl(path: string): Promise<string> {
  return invoke<string>("local_media_url", { path });
}

export function respondClose(confirm: boolean): Promise<void> {
  return invoke<void>("respond_close", { confirm });
}

export function onDownloadProgress(
  cb: (payload: DownloadProgressPayload) => void,
): Promise<UnlistenFn> {
  return listen<DownloadProgressPayload>("download-progress", (event) => cb(event.payload));
}

export function onConfirmClose(
  cb: (payload: ConfirmClosePayload) => void,
): Promise<UnlistenFn> {
  return listen<ConfirmClosePayload>("confirm-close", (event) => cb(event.payload));
}

// ── Settings: cache / backup / discord / updates / notifications (M5) ────────
// Mirrors src-tauri/src/commands/storage.rs + discord.rs + updates.rs.

export function getCacheSize(): Promise<number> {
  return invoke<number>("get_cache_size");
}

export function getDownloadsSize(): Promise<number> {
  return invoke<number>("get_downloads_size");
}

export function clearAppCache(): Promise<void> {
  return invoke<void>("clear_app_cache");
}

export function clearWatchData(): Promise<void> {
  return invoke<void>("clear_watch_data");
}

export function resetApp(): Promise<void> {
  return invoke<void>("reset_app");
}

export interface ScheduledBackupSettings {
  enabled: boolean;
  path: string;
  keepCount: number;
  frequency: string;
  lastRun?: string | null;
}

export function getScheduledBackupSettings(): Promise<ScheduledBackupSettings> {
  return invoke<ScheduledBackupSettings>("get_scheduled_backup_settings");
}

export function setScheduledBackupSettings(settings: ScheduledBackupSettings): Promise<void> {
  return invoke<void>("set_scheduled_backup_settings", { settings });
}

export function writeBackupFile(folder: string, content: string, keepCount?: number | null): Promise<string> {
  return invoke<string>("write_backup_file", { folder, content, keepCount: keepCount ?? null });
}

export function readBackupFile(path: string): Promise<string> {
  return invoke<string>("read_backup_file", { path });
}

export function onScheduledBackupRequested(cb: () => void): Promise<UnlistenFn> {
  return listen("scheduled-backup-requested", () => cb());
}

export function discordRpcSetEnabled(enabled: boolean): Promise<void> {
  return invoke<void>("discord_rpc_set_enabled", { enabled });
}

export function discordRpcUpdateActivity(activity: unknown): Promise<void> {
  return invoke<void>("discord_rpc_update_activity", { activity });
}

export function detectUpdateFormat(): Promise<string> {
  return invoke<string>("detect_update_format");
}

export interface DownloadUpdateArgs {
  url: string;
  format: string;
}

export interface UpdateResult {
  ok: boolean;
  error?: string | null;
}

export interface UpdateProgressPayload {
  percent: number;
  label: string;
}

export function downloadAndInstallUpdate(args: DownloadUpdateArgs): Promise<UpdateResult> {
  return invoke<UpdateResult>("download_and_install_update", { args });
}

export function cancelUpdate(): Promise<void> {
  return invoke<void>("cancel_update");
}

export function fetchReleaseImage(url: string): Promise<string> {
  return invoke<string>("fetch_release_image", { url });
}

export function onUpdateProgress(cb: (payload: UpdateProgressPayload) => void): Promise<UnlistenFn> {
  return listen<UpdateProgressPayload>("update-progress", (event) => cb(event.payload));
}

export interface DeleteAllDownloadsResult {
  ok: boolean;
  deleted: number;
  errors: number;
}

export function deleteAllDownloads(): Promise<DeleteAllDownloadsResult> {
  return invoke<DeleteAllDownloadsResult>("delete_all_downloads");
}

// Notifications: permission requested once on enable (callers gate on the
// persisted preference); sendNotification is fire-and-forget in the plugin JS.
export async function ensureNotificationPermission(): Promise<boolean> {
  try {
    if (await isPermissionGranted()) return true;
    const result = await requestPermission();
    return result === "granted";
  } catch {
    return false;
  }
}

export function showAppNotification(title: string, body: string): void {
  try {
    sendNotification({ title, body });
  } catch {}
}

// ── Subtitles (M5) ────────────────────────────────────────────────────────────
// Mirrors src-tauri/src/commands/subtitles.rs exactly: search args are
// camelCase (tmdbId/mediaType/season/episode/languages/subdlApiKey/
// wyzieApiKey); search/get-url/download results serialize snake_case
// (file_id, direct_url, via_subdl, download_count, hearing_impaired,
// subtitle_paths renamed subtitlePaths); selected-subtitle and file args
// accept camelCase aliases (fileId/directUrl/filePath/selectedSubs/...).

export interface SubtitleSearchArgs {
  tmdbId?: number | string | null;
  mediaType?: string | null;
  season?: number | null;
  episode?: number | null;
  languages?: string | null;
  subdlApiKey?: string | null;
  wyzieApiKey?: string | null;
}

export interface SubtitleSearchResultItem {
  file_id: string;
  direct_url?: string | null;
  file_name: string;
  language: string;
  release: string;
  uploader: string;
  download_count: number;
  hearing_impaired: boolean;
  ai_translated: boolean;
  machine_translated: boolean;
  ratings: number;
  fps?: unknown;
  from_trusted: boolean;
  via_subdl?: boolean;
  via_wyzie?: boolean;
  original_source?: string | null;
}

export interface SearchSubtitlesResult {
  ok: boolean;
  error?: string | null;
  results?: SubtitleSearchResultItem[] | null;
  via_subdl?: boolean;
  via_wyzie?: boolean;
}

export interface GetSubtitleUrlArgs {
  fileId?: number | string | null;
}

export interface GetSubtitleUrlResult {
  ok: boolean;
  error?: string | null;
  url?: string | null;
  file_name?: string | null;
  remaining?: unknown;
  reset_time?: unknown;
  via_subdl?: boolean;
  via_wyzie?: boolean;
}

export interface SelectedSubtitle {
  fileId?: number | string | null;
  directUrl?: string | null;
  url?: string | null;
  language?: string | null;
  lang?: string | null;
  label?: string | null;
  release?: string | null;
  fileName?: string | null;
  name?: string | null;
  viaSubdl?: boolean | null;
  viaWyzie?: boolean | null;
}

export interface DownloadSubtitlesForFileArgs {
  filePath?: string | null;
  selectedSubs: SelectedSubtitle[];
}

export interface DownloadedSubtitle {
  lang: string;
  path: string;
  file_id: unknown;
  release?: string | null;
  source: string;
}

export interface DownloadSubtitlesResult {
  ok: boolean;
  error?: string | null;
  subtitlePaths?: DownloadedSubtitle[] | null;
}

export interface DeleteSubtitleFileArgs {
  downloadId?: string | null;
  subtitlePath?: string | null;
}

export interface DeleteSubtitleResult {
  ok: boolean;
  error?: string | null;
}

export interface PruneSubtitlePathsResult {
  ok: boolean;
  error?: string | null;
  subtitlePaths: SubtitlePathEntry[];
}

export interface WyzieValidateResult {
  ok: boolean;
  error?: string | null;
}

export function searchSubtitles(args: SubtitleSearchArgs): Promise<SearchSubtitlesResult> {
  return invoke<SearchSubtitlesResult>("search_subtitles", { args });
}

export function getSubtitleUrl(args: GetSubtitleUrlArgs): Promise<GetSubtitleUrlResult> {
  return invoke<GetSubtitleUrlResult>("get_subtitle_url", { args });
}

export function downloadSubtitlesForFile(
  args: DownloadSubtitlesForFileArgs,
): Promise<DownloadSubtitlesResult> {
  return invoke<DownloadSubtitlesResult>("download_subtitles_for_file", { args });
}

export function deleteSubtitleFile(args: DeleteSubtitleFileArgs): Promise<DeleteSubtitleResult> {
  return invoke<DeleteSubtitleResult>("delete_subtitle_file", { args });
}

export function wyzieValidateKey(key: string): Promise<WyzieValidateResult> {
  return invoke<WyzieValidateResult>("wyzie_validate_key", { key });
}

export function pruneSubtitlePaths(downloadId: string): Promise<PruneSubtitlePathsResult> {
  return invoke<PruneSubtitlePathsResult>("prune_subtitle_paths", {
    args: { downloadId },
  });
}
