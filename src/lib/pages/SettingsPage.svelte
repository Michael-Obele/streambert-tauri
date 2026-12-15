<script lang="ts">
  import { onMount, tick } from "svelte";
  import { Button } from "$lib/components/ui/button/index.js";
  import { Input } from "$lib/components/ui/input/index.js";
  import WyzieKeyModal from "$lib/components/WyzieKeyModal.svelte";
  import UpdateModal from "$lib/components/UpdateModal.svelte";
  import { t, localeState, setLocale, SUPPORTED_LOCALES, type LocaleCode } from "$lib/i18n";
  import {
    clearAppCache,
    clearWatchData,
    deleteAllDownloads,
    discordRpcSetEnabled,
    discordRpcUpdateActivity,
    ensureNotificationPermission,
    getAppVersion,
    getCacheSize,
    getDownloadsSize,
    getScheduledBackupSettings,
    readBackupFile,
    resetApp,
    secureGet,
    secureSet,
    setScheduledBackupSettings,
    setGamepadEnabled,
    writeBackupFile,
    type ScheduledBackupSettings,
  } from "$lib/api";
  import { clearTmdbCache, tmdbFetch, TmdbError } from "$lib/tmdb";
  import { PLAYER_SOURCES } from "$lib/sources";
  import {
    appearanceState,
    applyAppearance,
    bumpTmdbLangVersion,
    ACCENT_PRESETS,
  } from "$lib/settingsState.svelte";
  import {
    buildBackupEnvelope,
    collectBackupData,
    filterBackupData,
    restoreBackupData,
  } from "$lib/backup";
  import { UnavailableError, autoCheckEnabled, checkForUpdatesWithFallback, type UpdateInfo } from "$lib/updates";
  import { normalizeDiscordSettings, sendCurrentDiscordActivity } from "$lib/discord";
  import {
    RATING_COUNTRIES,
    normalizeHomeRowOrder,
    resolveHomeVisibility,
  } from "$lib/ratings";

  // Upstream storage.get/set shape: JSON value under "streambert_<key>".
  function sget(key: string): unknown {
    try {
      const raw = localStorage.getItem("streambert_" + key);
      return raw ? (JSON.parse(raw) as unknown) : null;
    } catch {
      return null;
    }
  }
  function openConfirm(kind: "deleteAll" | "clearWatch" | "reset") {
    confirmKind = kind;
    void tick().then(() => document.getElementById("settings-confirm-cancel")?.focus());
  }

  function sset(key: string, value: unknown): void {
    try {
      localStorage.setItem("streambert_" + key, JSON.stringify(value));
    } catch {}
  }
  function sremove(key: string): void {
    try {
      localStorage.removeItem("streambert_" + key);
    } catch {}
  }
  function fmtBytes(n: number): string {
    if (!Number.isFinite(n) || n <= 0) return "0 B";
    const units = ["B", "KB", "MB", "GB"];
    let v = n;
    let i = 0;
    while (v >= 1024 && i < units.length - 1) {
      v /= 1024;
      i++;
    }
    return v.toFixed(i === 0 ? 0 : 1) + " " + units[i];
  }

  let disposed = false;

  // ── TMDB token ──
  let tokenStatus = $state<string | null>(null);
  let tokenInput = $state("");
  let tokenError = $state<string | null>(null);
  let tokenSaving = $state(false);

  async function loadTokenStatus() {
    try {
      const current = await secureGet("tmdbToken");
      tokenStatus = current && current.trim() ? "••••" + current.trim().slice(-4) : null;
    } catch {
      tokenStatus = null;
    }
  }

  async function saveToken() {
    const candidate = tokenInput.trim();
    tokenError = null;
    if (!candidate) {
      tokenError = t("setup.errors.invalidToken.body");
      return;
    }
    tokenSaving = true;
    try {
      await tmdbFetch("/configuration", candidate);
      if (disposed) return;
      await secureSet("tmdbToken", candidate);
      if (disposed) return;
      clearTmdbCache();
      window.location.reload();
    } catch (err) {
      if (disposed) return;
      if (err instanceof TmdbError && err.code === "auth") {
        tokenError = t("setup.errors.invalidToken.body");
      } else if (err instanceof TmdbError && err.code === "unreachable") {
        tokenError = t("setup.errors.unreachable.body");
      } else {
        tokenError = err instanceof Error ? err.message : t("setup.errors.unexpected.body");
      }
    } finally {
      if (!disposed) tokenSaving = false;
    }
  }

  async function clearToken() {
    tokenError = null;
    try {
      await secureSet("tmdbToken", "");
      if (!disposed) {
        clearTmdbCache();
        window.location.reload();
      }
    } catch (err) {
      if (!disposed) tokenError = err instanceof Error ? err.message : "Could not clear token.";
    }
  }

  // ── TMDB metadata language ──
  const TMDB_LANGUAGES = [
    { value: "en-US", label: "English (en-US)" },
    { value: "de-DE", label: "Deutsch (de-DE)" },
    { value: "fr-FR", label: "Français (fr-FR)" },
    { value: "es-ES", label: "Español (es-ES)" },
    { value: "it-IT", label: "Italiano (it-IT)" },
    { value: "pt-BR", label: "Português (Brasil) (pt-BR)" },
    { value: "nl-NL", label: "Nederlands (nl-NL)" },
    { value: "pl-PL", label: "Polski (pl-PL)" },
    { value: "sv-SE", label: "Svenska (sv-SE)" },
    { value: "nb-NO", label: "Norsk (nb-NO)" },
    { value: "da-DK", label: "Dansk (da-DK)" },
    { value: "fi-FI", label: "Suomi (fi-FI)" },
    { value: "tr-TR", label: "Türkçe (tr-TR)" },
    { value: "ru-RU", label: "Русский (ru-RU)" },
    { value: "ja-JP", label: "日本語 (ja-JP)" },
    { value: "ko-KR", label: "한국어 (ko-KR)" },
    { value: "zh-CN", label: "中文 (简体) (zh-CN)" },
    { value: "ar-SA", label: "العربية (ar-SA)" },
  ];
  let tmdbLangSel = $state(typeof sget("tmdbLang") === "string" ? (sget("tmdbLang") as string) : "en-US");
  let tmdbLangSaved = $state(false);
  let tmdbLangTimer: ReturnType<typeof setTimeout> | undefined;

  function saveTmdbLang() {
    sset("tmdbLang", tmdbLangSel);
    clearTmdbCache();
    bumpTmdbLangVersion();
    tmdbLangSaved = true;
    if (tmdbLangTimer) clearTimeout(tmdbLangTimer);
    tmdbLangTimer = setTimeout(() => (tmdbLangSaved = false), 2000);
  }

  // ── Appearance (local copies; Save applies via shared settingsState) ──
  let accentLocal = $state(appearanceState.accent);
  let fontLocal = $state(appearanceState.fontSize);
  let compactLocal = $state(appearanceState.compact);
  let reduceLocal = $state(appearanceState.reduceAnimations);
  let controllerLocal = $state(sget("gamepadEnabled") !== false);
  let appearanceSaved = $state(false);
  let appearanceTimer: ReturnType<typeof setTimeout> | undefined;

  let controllerWriteChain: Promise<void> = Promise.resolve();

  function syncControllerSetting(value: boolean): Promise<void> {
    controllerWriteChain = controllerWriteChain.then(async () => {
      try {
        await setGamepadEnabled(value);
      } catch (err) {
        console.warn(
          "Settings: could not persist controller setting to the Rust store; applying locally",
          err,
        );
      }
      sset("gamepadEnabled", value);
      window.dispatchEvent(new CustomEvent("streambert:gamepad-settings-changed"));
    });
    return controllerWriteChain;
  }

  function handleControllerToggle(event?: Event) {
    if (event?.currentTarget instanceof HTMLInputElement) {
      controllerLocal = event.currentTarget.checked;
    }
    void syncControllerSetting(controllerLocal);
  }

  async function saveAppearance() {
    sset("accentColor", accentLocal);
    sset("fontSize", fontLocal);
    sset("compactMode", compactLocal ? 1 : 0);
    sset("reduceAnimations", reduceLocal ? 1 : 0);
    await syncControllerSetting(controllerLocal);
    appearanceState.accent = accentLocal;
    appearanceState.fontSize = fontLocal;
    appearanceState.compact = compactLocal;
    appearanceState.reduceAnimations = reduceLocal;
    applyAppearance();
    appearanceSaved = true;
    if (appearanceTimer) clearTimeout(appearanceTimer);
    appearanceTimer = setTimeout(() => (appearanceSaved = false), 2000);
  }

  // ── Home layout + start page ──
  const HOME_ROWS_DEF = [
    { id: "continue", labelKey: "home.rows.continue" },
    { id: "recommended", labelKey: "home.rows.recommended" },
    { id: "trendingMovies", labelKey: "home.rows.trendingMovies" },
    { id: "trendingTV", labelKey: "home.rows.trendingTV" },
    { id: "topRated", labelKey: "home.rows.topRated" },
  ];
  const HOME_ROW_IDS = HOME_ROWS_DEF.map((r) => r.id);
  let homeOrder = $state<string[]>(normalizeHomeRowOrder(sget("homeRowOrder"), HOME_ROW_IDS, HOME_ROW_IDS));
  let homeVisible = $state<Record<string, boolean>>(
    resolveHomeVisibility(sget("homeRowVisible"), HOME_ROW_IDS),
  );
  let homeViewMode = $state(typeof sget("homeViewMode") === "string" ? (sget("homeViewMode") as string) : "carousel");
  let homeLayoutSaved = $state(false);
  let homeLayoutTimer: ReturnType<typeof setTimeout> | undefined;

  function moveRow(index: number, dir: -1 | 1) {
    const next = [...homeOrder];
    const target = index + dir;
    if (target < 0 || target >= next.length) return;
    const tmp = next[index];
    next[index] = next[target];
    next[target] = tmp;
    homeOrder = next;
  }

  function saveHomeLayout() {
    sset("homeRowOrder", homeOrder);
    sset("homeRowVisible", homeVisible);
    sset("homeViewMode", homeViewMode);
    homeLayoutSaved = true;
    if (homeLayoutTimer) clearTimeout(homeLayoutTimer);
    homeLayoutTimer = setTimeout(() => (homeLayoutSaved = false), 2000);
  }

  let startPage = $state(typeof sget("startPage") === "string" ? (sget("startPage") as string) : "home");
  let startPageSaved = $state(false);
  let startPageTimer: ReturnType<typeof setTimeout> | undefined;

  function saveStartPage() {
    sset("startPage", startPage);
    startPageSaved = true;
    if (startPageTimer) clearTimeout(startPageTimer);
    startPageTimer = setTimeout(() => (startPageSaved = false), 2000);
  }

  // ── Playback ──
  let playerSourceSel = $state(typeof sget("playerSource") === "string" ? (sget("playerSource") as string) : "");
  let dubModeSel = $state(sget("hianimeDubMode") === "dub" ? "dub" : "sub");
  let introModeSel = $state(
    sget("introSkipMode") === "auto" || sget("introSkipMode") === "manual"
      ? (sget("introSkipMode") as string)
      : "off",
  );

  function persistPlayerSource(v: string) {
    playerSourceSel = v;
    if (v) sset("playerSource", v);
    else sremove("playerSource");
  }

  // ── Autoplay next ──
  let autoplayEnabled = $state(!(sget("autoplayNextEnabled") === false || sget("autoplayNextEnabled") === 0));
  let autoplayDuration = $state(
    typeof sget("autoplayNextDuration") === "number" ? (sget("autoplayNextDuration") as number) : 5,
  );
  let autoplayLayout = $state(typeof sget("autoplayNextLayout") === "string" ? (sget("autoplayNextLayout") as string) : "right");

  // ── Ratings ──
  const AGE_LIMIT_OPTIONS = [
    { value: "", labelKey: "settings.ageLimit.none" },
    { value: "0", labelKey: "settings.ageLimit.a0" },
    { value: "7", labelKey: "settings.ageLimit.a7" },
    { value: "12", labelKey: "settings.ageLimit.a12" },
    { value: "13", labelKey: "settings.ageLimit.a13" },
    { value: "15", labelKey: "settings.ageLimit.a15" },
    { value: "16", labelKey: "settings.ageLimit.a16" },
    { value: "17", labelKey: "settings.ageLimit.a17" },
    { value: "18", labelKey: "settings.ageLimit.a18" },
  ];
  let ratingCountry = $state(typeof sget("ratingCountry") === "string" ? (sget("ratingCountry") as string) : "US");
  let ageLimit = $state(sget("ageLimit") === null ? "" : String(sget("ageLimit")));
  let ageSaved = $state(false);
  let ageTimer: ReturnType<typeof setTimeout> | undefined;

  function saveAgeSettings() {
    sset("ratingCountry", ratingCountry);
    if (ageLimit === "") sremove("ageLimit");
    else sset("ageLimit", Number(ageLimit));
    ageSaved = true;
    if (ageTimer) clearTimeout(ageTimer);
    ageTimer = setTimeout(() => (ageSaved = false), 2000);
  }

  // ── Watched threshold ──
  let thresholdInput = $state(String(typeof sget("watchedThreshold") === "number" ? (sget("watchedThreshold") as number) : 20));
  let thresholdSaved = $state(false);
  let thresholdTimer: ReturnType<typeof setTimeout> | undefined;

  function saveThreshold() {
    const val = Math.max(1, Math.min(300, Number(thresholdInput) || 20));
    thresholdInput = String(val);
    sset("watchedThreshold", val);
    thresholdSaved = true;
    if (thresholdTimer) clearTimeout(thresholdTimer);
    thresholdTimer = setTimeout(() => (thresholdSaved = false), 2000);
  }

  // ── Library ──
  let librarySort = $state(
    ["title", "rating", "year"].includes(sget("librarySort") as string)
      ? (sget("librarySort") as string)
      : "manual",
  );
  let historyEnabled = $state(!(sget("historyEnabled") === 0 || sget("historyEnabled") === false));
  let librarySaved = $state(false);
  let libraryTimer: ReturnType<typeof setTimeout> | undefined;

  function saveLibrary() {
    sset("librarySort", librarySort);
    sset("historyEnabled", historyEnabled ? 1 : 0);
    librarySaved = true;
    if (libraryTimer) clearTimeout(libraryTimer);
    libraryTimer = setTimeout(() => (librarySaved = false), 2000);
  }

  // ── Notifications ──
  let notifyDownload = $state(!(sget("notifyDownloadComplete") === false || sget("notifyDownloadComplete") === 0));
  let notifyEpisode = $state(!(sget("notifyNewEpisode") === false || sget("notifyNewEpisode") === 0));

  async function toggleNotifyDownload(v: boolean) {
    notifyDownload = v;
    sset("notifyDownloadComplete", v);
    if (v) await ensureNotificationPermission();
  }
  async function toggleNotifyEpisode(v: boolean) {
    notifyEpisode = v;
    sset("notifyNewEpisode", v);
    if (v) await ensureNotificationPermission();
  }

  // ── Subtitles ──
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
  let subtitleLang = $state(typeof sget("subtitleLang") === "string" ? (sget("subtitleLang") as string) : "en");
  let subtitleDownload = $state(!(sget("subtitleDownload") === 0 || sget("subtitleDownload") === "0"));
  let subdlStatus = $state<string | null>(null);
  let subdlInput = $state("");
  let subdlError = $state<string | null>(null);
  let wyzieStatus = $state<string | null>(null);
  let showWyzie = $state(false);

  async function loadKeyStatuses() {
    try {
      const [subdl, wyzie] = await Promise.all([
        secureGet("subdlKey").catch(() => null),
        secureGet("wyzieKey").catch(() => null),
      ]);
      if (disposed) return;
      subdlStatus = subdl && subdl.trim() ? "••••" + subdl.trim().slice(-4) : null;
      wyzieStatus = wyzie && wyzie.trim() ? "••••" + wyzie.trim().slice(-4) : null;
    } catch {}
  }

  async function clearSubdlKey() {
    subdlError = null;
    try {
      await secureSet("subdlKey", "");
      if (disposed) return;
      subdlInput = "";
      subdlStatus = null;
    } catch (err) {
      if (!disposed) subdlError = err instanceof Error ? err.message : "Could not clear key.";
    }
  }

  async function saveSubdlKey() {
    subdlError = null;
    const key = subdlInput.trim();
    if (!key && subdlStatus) {
      subdlError = t("settings.subtitles.emptyKeyGuard");
      return;
    }
    try {
      await secureSet("subdlKey", key);
      if (disposed) return;
      subdlStatus = key ? "••••" + key.slice(-4) : null;
      subdlInput = "";
    } catch (err) {
      if (!disposed) subdlError = err instanceof Error ? err.message : "Could not save key.";
    }
  }

  // ── Downloads & data ──
  let downloadPath = $state(typeof sget("downloadPath") === "string" ? (sget("downloadPath") as string) : "");
  let downloaderFolder = $state(typeof sget("downloaderFolder") === "string" ? (sget("downloaderFolder") as string) : "");
  let cacheSize = $state<number | null>(null);
  let downloadsSize = $state<number | null>(null);
  let storageMsg = $state<string | null>(null);
  let storageBusy = $state(false);
  let confirmKind = $state<"deleteAll" | "clearWatch" | "reset" | null>(null);

  async function refreshSizes() {
    try {
      const [c, d] = await Promise.all([
        getCacheSize().catch(() => null),
        getDownloadsSize().catch(() => null),
      ]);
      if (disposed) return;
      cacheSize = c;
      downloadsSize = d;
    } catch {}
  }

  async function doClearCache() {
    storageBusy = true;
    storageMsg = null;
    try {
      await clearAppCache();
      if (disposed) return;
      await refreshSizes();
      storageMsg = t("settings.storage.cacheCleared");
    } catch (err) {
      if (!disposed) storageMsg = err instanceof Error ? err.message : "Could not clear cache.";
    } finally {
      if (!disposed) storageBusy = false;
    }
  }

  async function doDeleteAll() {
    confirmKind = null;
    storageBusy = true;
    storageMsg = null;
    try {
      const res = await deleteAllDownloads();
      if (disposed) return;
      downloadsSize = 0;
      let msg = t("settings.storage.allRemoved");
      if (res && res.deleted != null) {
        msg = t("settings.storage.removedFiles_other", { count: res.deleted });
        if (res.errors > 0) msg += " " + t("settings.storage.couldNotDelete", { errors: res.errors });
      }
      storageMsg = msg;
      void refreshSizes();
    } catch (err) {
      if (!disposed) storageMsg = err instanceof Error ? err.message : t("settings.storage.allRemoved");
    } finally {
      if (!disposed) storageBusy = false;
    }
  }

  async function doClearWatch() {
    confirmKind = null;
    storageBusy = true;
    storageMsg = null;
    try {
      sremove("progress");
      sremove("history");
      sremove("watched");
      await clearWatchData();
      if (disposed) return;
      storageMsg = t("settings.storage.watchDataCleared");
      void refreshSizes();
      setTimeout(() => window.location.reload(), 800);
    } catch (err) {
      if (!disposed) storageMsg = err instanceof Error ? err.message : t("settings.storage.watchDataCleared");
    } finally {
      if (!disposed) storageBusy = false;
    }
  }

  async function doResetApp() {
    confirmKind = null;
    storageBusy = true;
    try {
      await resetApp();
      for (const key of Object.keys(localStorage)) {
        if (key.startsWith("streambert_") || key.startsWith("dlDur_")) {
          try {
            localStorage.removeItem(key);
          } catch {}
        }
      }
      window.location.reload();
    } catch (err) {
      if (!disposed) {
        storageMsg = err instanceof Error ? err.message : "Reset failed.";
        storageBusy = false;
      }
    }
  }

  // ── Backup ──
  let exportFolder = $state(
    typeof sget("backupFolder") === "string" && sget("backupFolder")
      ? (sget("backupFolder") as string)
      : typeof sget("downloadPath") === "string"
        ? (sget("downloadPath") as string)
        : "",
  );
  let importPath = $state("");
  let backupMsg = $state<string | null>(null);
  let backupBusy = $state(false);
  let pendingImport = $state<Record<string, unknown> | null>(null);

  async function doExport(folder: string, keepCount?: number | null): Promise<string | null> {
    const fileName = await writeBackupFile(
      folder,
      JSON.stringify(buildBackupEnvelope(collectBackupData()), null, 2),
      keepCount ?? null,
    );
    return fileName;
  }

  async function handleExport() {
    backupBusy = true;
    backupMsg = null;
    try {
      const name = await doExport(exportFolder.trim());
      if (!disposed) backupMsg = name;
    } catch (err) {
      if (!disposed) backupMsg = err instanceof Error ? err.message : "Export failed.";
    } finally {
      if (!disposed) backupBusy = false;
    }
  }

  async function handleImportRead() {
    backupBusy = true;
    backupMsg = null;
    pendingImport = null;
    try {
      const raw = await readBackupFile(importPath.trim());
      if (disposed) return;
      const parsed: unknown = JSON.parse(raw);
      const data =
        parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)
          ? (parsed as Record<string, unknown>).data
          : null;
      if (data === null || typeof data !== "object") {
        backupMsg = t("settings.backup.invalidFile");
        return;
      }
      const filtered = filterBackupData(data);
      if (Object.keys(filtered).length === 0) {
        pendingImport = null;
        backupMsg = t("settings.backup.noRecognizable");
        return;
      }
      pendingImport = filtered;
      void tick().then(() => document.getElementById("settings-import-cancel")?.focus());
    } catch (err) {
      if (!disposed) backupMsg = err instanceof Error ? err.message : t("settings.backup.couldNotRead");
    } finally {
      if (!disposed) backupBusy = false;
    }
  }

  async function confirmImport() {
    if (!pendingImport) return;
    let result: { applied: string[]; errors: string[] };
    try {
      result = restoreBackupData(pendingImport);
    } catch (err) {
      backupMsg = err instanceof Error ? err.message : t("settings.backup.couldNotRead");
      return;
    }
    if (result.errors.length > 0) {
      backupMsg = t("settings.backup.writeFailed", {
        errors: result.errors.join(", "),
        applied: result.applied.join(", ") || "none",
      });
      pendingImport = null;
      return;
    }
    pendingImport = null;
    backupMsg = t("settings.backup.restored");
    setTimeout(() => window.location.reload(), 1200);
  }

  // ── Scheduled backup ──
  let schedEnabled = $state(false);
  let schedPath = $state("");
  let schedKeep = $state("5");
  let schedFreq = $state("startup");
  let schedLastRun = $state<string | null>(null);
  let schedSaved = $state(false);
  let schedTimer: ReturnType<typeof setTimeout> | undefined;

  async function loadScheduled() {
    try {
      const s = await getScheduledBackupSettings();
      if (disposed) return;
      schedEnabled = !!s.enabled;
      schedPath = s.path || "";
      schedKeep = String(s.keepCount ?? 5);
      schedFreq = s.frequency || "startup";
      schedLastRun = s.lastRun ?? null;
    } catch {}
  }

  async function saveScheduled() {
    const keep = Math.max(1, Math.min(99, Number(schedKeep) || 5));
    schedKeep = String(keep);
    try {
      const existing = await getScheduledBackupSettings().catch(() => null);
      await setScheduledBackupSettings({
        enabled: schedEnabled,
        path: schedPath.trim(),
        keepCount: keep,
        frequency: schedFreq,
        lastRun: existing?.lastRun ?? schedLastRun,
      });
      if (disposed) return;
      schedSaved = true;
      if (schedTimer) clearTimeout(schedTimer);
      schedTimer = setTimeout(() => (schedSaved = false), 2000);
    } catch (err) {
      if (!disposed) backupMsg = err instanceof Error ? err.message : "Could not save schedule.";
    }
  }

  async function backupNowScheduled() {
    backupBusy = true;
    backupMsg = null;
    try {
      const keep = Math.max(1, Math.min(99, Number(schedKeep) || 5));
      const name = await doExport(schedPath.trim(), keep);
      if (disposed) return;
      const lastRun = new Date().toISOString();
      schedLastRun = lastRun;
      await setScheduledBackupSettings({
        enabled: schedEnabled,
        path: schedPath.trim(),
        keepCount: keep,
        frequency: schedFreq,
        lastRun,
      });
      if (!disposed) backupMsg = name;
    } catch (err) {
      if (!disposed) backupMsg = err instanceof Error ? err.message : "Backup failed.";
    } finally {
      if (!disposed) backupBusy = false;
    }
  }

  // ── Updates ──
  let appVersion = $state("");
  let autoCheck = $state(autoCheckEnabled(sget("autoCheckUpdates")));
  let updateSource = $state(typeof sget("updateSource") === "string" ? (sget("updateSource") as string) : "github");
  let updateStatus = $state<string | null>(null);
  let updateChecking = $state(false);
  let updateInfo = $state<UpdateInfo | null>(null);
  let showUpdate = $state(false);

  async function runUpdateCheck() {
    updateChecking = true;
    updateStatus = null;
    try {
      const info = await checkForUpdatesWithFallback(updateSource);
      if (disposed) return;
      updateInfo = info;
      if (info.hasUpdate || info.status === "unavailable") {
        showUpdate = true;
        updateStatus = null;
      } else {
        updateStatus = t("settings.version.upToDate");
      }
    } catch (err) {
      if (!disposed) {
        updateStatus =
          err instanceof UnavailableError
            ? err.message
            : t("settings.version.couldNotReach", { name: t("settings.version.theUpdateServer") });
      }
    } finally {
      if (!disposed) updateChecking = false;
    }
  }

  // ── Discord ──
  function readDiscordRaw() {
    return normalizeDiscordSettings({
      enabled: sget("discordRpcEnabled"),
      showCover: sget("discordRpcShowCover"),
      showTimestamp: sget("discordRpcShowTimestamp"),
      showButton: sget("discordRpcShowButton"),
    });
  }
  let discordOn = $state(false);
  let discordCover = $state(true);
  let discordTime = $state(true);
  let discordButton = $state(true);

  async function persistDiscord(patch: Partial<Record<string, boolean>>) {
    if (patch.enabled !== undefined) {
      discordOn = patch.enabled;
      sset("discordRpcEnabled", patch.enabled);
      try {
        await discordRpcSetEnabled(patch.enabled);
      } catch {}
    }
    if (patch.showCover !== undefined) {
      discordCover = patch.showCover;
      sset("discordRpcShowCover", patch.showCover);
    }
    if (patch.showTimestamp !== undefined) {
      discordTime = patch.showTimestamp;
      sset("discordRpcShowTimestamp", patch.showTimestamp);
    }
    if (patch.showButton !== undefined) {
      discordButton = patch.showButton;
      sset("discordRpcShowButton", patch.showButton);
    }
    sendCurrentDiscordActivity(readDiscordRaw(), (a) => void discordRpcUpdateActivity(a).catch(() => {}));
  }

  onMount(() => {
    void loadTokenStatus();
    void loadKeyStatuses();
    void refreshSizes();
    void loadScheduled();
    void (async () => {
      try {
        const v = await getAppVersion();
        if (!disposed) appVersion = v;
      } catch {}
    })();
    const d = readDiscordRaw();
    discordOn = d.enabled;
    discordCover = d.showCover;
    discordTime = d.showTimestamp;
    discordButton = d.showButton;
    return () => {
      disposed = true;
    };
  });

  function onLocaleSelect(event: Event) {
    const select = event.currentTarget as HTMLSelectElement;
    setLocale(select.value as LocaleCode);
  }
</script>

<div>
  <h1 id="settings-heading" tabindex="-1" class="rounded text-2xl font-semibold outline-none focus-visible:ring-2 focus-visible:ring-ring">
    {t("sidebar.settings")}
  </h1>

  <!-- TMDB token -->
  <section class="mt-8">
    <h2 class="text-lg font-medium">{t("settings.general.tmdbTitle")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.general.tmdbDesc")}</p>
    <p class="mt-2 text-sm">
      {tokenStatus ? tokenStatus : t("settings.general.notSet")}
    </p>
    <div class="mt-3 flex flex-wrap items-end gap-2">
      <div>
        <label for="settings-token" class="mb-1 block text-xs text-muted-foreground">
          {t("settings.general.changeToken")}
        </label>
        <Input
          id="settings-token"
          type="password"
          autocomplete="off"
          placeholder="eyJ..."
          bind:value={tokenInput}
          disabled={tokenSaving}
          class="w-80"
        />
      </div>
      <Button disabled={tokenSaving} onclick={saveToken}>
        {tokenSaving ? t("setup.checking") : t("common.save")}
      </Button>
      {#if tokenStatus}
        <Button variant="destructive" disabled={tokenSaving} onclick={clearToken}>
          Clear token
        </Button>
      {/if}
    </div>
    {#if tokenError}
      <p class="mt-2 text-sm text-destructive" role="alert">{tokenError}</p>
    {/if}
  </section>

  <!-- Interface language -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.uiLanguage.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.uiLanguage.description")}</p>
    <label for="settings-locale" class="sr-only">{t("settings.uiLanguage.title")}</label>
    <select
      id="settings-locale"
      value={localeState.current}
      onchange={onLocaleSelect}
      class="mt-3 rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      {#each SUPPORTED_LOCALES as locale (locale.value)}
        <option value={locale.value}>{locale.label}</option>
      {/each}
    </select>
  </section>

  <!-- TMDB metadata language -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.tmdbLanguage.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.tmdbLanguage.description")}</p>
    <div class="mt-3 flex flex-wrap items-center gap-3">
      <select
        bind:value={tmdbLangSel}
        aria-label={t("settings.tmdbLanguage.title")}
        class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {#each TMDB_LANGUAGES as l (l.value)}
          <option value={l.value}>{l.label}</option>
        {/each}
      </select>
      <Button onclick={saveTmdbLang}>{t("common.save")}</Button>
      {#if tmdbLangSaved}<span class="text-sm text-green-400">✓</span>{/if}
    </div>
  </section>

  <!-- Appearance -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.appearance.title")}</h2>
    <div class="mt-3 flex flex-wrap items-center gap-2">
      <span class="text-sm text-muted-foreground">{t("settings.appearance.accents")}</span>
      {#each ACCENT_PRESETS as preset (preset.id)}
        <button
          type="button"
          aria-pressed={accentLocal === preset.id}
          aria-label={preset.label}
          title={preset.label}
          onclick={() => (accentLocal = preset.id)}
          class="h-7 w-7 rounded-full border-2 outline-none focus-visible:ring-2 focus-visible:ring-ring {accentLocal === preset.id ? "border-foreground" : "border-transparent"}"
          style={"background:" + preset.color}
        ></button>
      {/each}
      <input
        type="color"
        aria-label="Custom accent color"
        value={accentLocal.startsWith("#") ? accentLocal : ACCENT_PRESETS[0].color}
        onchange={(e) => (accentLocal = (e.currentTarget as HTMLInputElement).value)}
        class="h-7 w-10 cursor-pointer rounded border border-border bg-transparent outline-none focus-visible:ring-2 focus-visible:ring-ring"
      />
    </div>
    <div class="mt-4 flex flex-wrap items-center gap-4">
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.appearance.fontSize")}</span>
        <select
          bind:value={fontLocal}
          class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="sm">{t("settings.appearance.fontSmall")}</option>
          <option value="normal">{t("settings.appearance.fontNormal")}</option>
          <option value="lg">{t("settings.appearance.fontLarge")}</option>
        </select>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={compactLocal} class="h-4 w-4" />
        {t("settings.appearance.compact")}
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={reduceLocal} class="h-4 w-4" />
        {t("settings.appearance.reduceAnim")}
      </label>
      <Button onclick={saveAppearance}>{t("common.save")}</Button>
      {#if appearanceSaved}
        <span class="text-sm text-green-400">✓</span>
      {/if}
    </div>
    <label class="mt-4 flex items-start gap-2">
      <input
        type="checkbox"
        bind:checked={controllerLocal}
        onchange={handleControllerToggle}
        aria-label={t("settings.appearance.controller")}
        class="mt-0.5 h-4 w-4"
      />
      <div>
        <div class="text-sm font-medium">{t("settings.appearance.controller")}</div>
        <div class="mt-0.5 text-xs text-muted-foreground">
          {t("settings.appearance.controllerDesc")}
        </div>
      </div>
    </label>
  </section>

  <!-- Home layout + start page -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.homeLayout.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.homeLayout.description")}</p>
    <ul class="mt-3 flex max-w-md flex-col gap-1.5">
      {#each homeOrder as rowId, i (rowId)}
        {@const def = HOME_ROWS_DEF.find((r) => r.id === rowId)}
        <li class="flex items-center gap-2 rounded-lg border border-border px-3 py-2">
          <span class="flex-1 text-sm">{def ? t(def.labelKey) : rowId}</span>
          <button type="button" aria-label={"Move up: " + rowId} disabled={i === 0} onclick={() => moveRow(i, -1)} class="rounded px-2 py-0.5 text-sm outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-40">↑</button>
          <button type="button" aria-label={"Move down: " + rowId} disabled={i === homeOrder.length - 1} onclick={() => moveRow(i, 1)} class="rounded px-2 py-0.5 text-sm outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-40">↓</button>
          <label class="flex items-center gap-1 text-xs text-muted-foreground">
            <input type="checkbox" bind:checked={homeVisible[rowId]} class="h-4 w-4" />
            {homeVisible[rowId] ? t("settings.homeLayout.showRow") : t("settings.homeLayout.hideRow")}
          </label>
        </li>
      {/each}
    </ul>
    <div class="mt-3 flex flex-wrap items-center gap-3">
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.homeLayout.rowStyle")}</span>
        <select bind:value={homeViewMode} class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">
          <option value="carousel">{t("settings.homeLayout.carousel")}</option>
          <option value="list">{t("settings.homeLayout.grid")}</option>
        </select>
      </label>
      <Button onclick={saveHomeLayout}>{t("settings.homeLayout.save")}</Button>
      {#if homeLayoutSaved}<span class="text-sm text-green-400">✓</span>{/if}
    </div>

    <h3 class="mt-8 text-base font-medium">{t("settings.startPage.title")}</h3>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.startPage.description")}</p>
    <div class="mt-3 flex flex-wrap items-center gap-3">
      <select bind:value={startPage} aria-label={t("settings.startPage.title")} class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">
        <option value="home">{t("settings.startPage.home")}</option>
        <option value="history">{t("settings.startPage.history")}</option>
        <option value="downloads">{t("settings.startPage.downloads")}</option>
      </select>
      <Button onclick={saveStartPage}>{t("common.save")}</Button>
      {#if startPageSaved}<span class="text-sm text-green-400">✓</span>{/if}
    </div>
  </section>

  <!-- Playback -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.groups.playback.title")}</h2>
    <div class="mt-3 flex flex-col gap-3">
      <label class="flex flex-wrap items-center gap-2 text-sm">
        <span class="text-muted-foreground">Default player source</span>
        <select
          value={playerSourceSel}
          onchange={(e) => persistPlayerSource((e.currentTarget as HTMLSelectElement).value)}
          class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="">Auto (default)</option>
          {#each PLAYER_SOURCES as src (src.id)}
            <option value={src.id}>{src.label}{src.movieOnly ? " (movies only)" : src.tag === "ANIME" ? " (anime)" : ""}</option>
          {/each}
        </select>
      </label>
      <label class="flex flex-wrap items-center gap-2 text-sm">
        <span class="text-muted-foreground">HiAnime dub mode</span>
        <select
          bind:value={dubModeSel}
          onchange={() => sset("hianimeDubMode", dubModeSel)}
          class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="sub">Sub</option>
          <option value="dub">Dub</option>
        </select>
      </label>
      <div>
        <p class="text-sm font-medium">{t("settings.playback.introTitle")}</p>
        <p class="mt-0.5 text-xs text-muted-foreground">{t("settings.playback.introDesc")}</p>
        <select
          bind:value={introModeSel}
          onchange={() => sset("introSkipMode", introModeSel)}
          aria-label={t("settings.playback.introTitle")}
          class="mt-2 rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="off">{t("settings.playback.introOff")}</option>
          <option value="auto">{t("settings.playback.introAuto")}</option>
          <option value="manual">{t("settings.playback.introManual")}</option>
        </select>
      </div>
    </div>
  </section>

  <!-- Autoplay next -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.playback.autoplayTitle")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.playback.autoplayDesc")}</p>
    <div class="mt-3 flex flex-col gap-3">
      <label class="flex items-center gap-2 text-sm">
        <input
          type="checkbox"
          bind:checked={autoplayEnabled}
          onchange={() => sset("autoplayNextEnabled", autoplayEnabled)}
          class="h-4 w-4"
        />
        {t("settings.playback.enableAutoplay")}
        <span class="text-xs text-muted-foreground">{t("settings.playback.enableAutoplayDesc")}</span>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.playback.countdown")}</span>
        <input
          type="number"
          min="0"
          bind:value={autoplayDuration}
          onchange={() => sset("autoplayNextDuration", Math.max(0, Math.floor(Number(autoplayDuration) || 0)))}
          aria-label={t("settings.playback.countdown")}
          class="w-20 rounded-md border border-border bg-transparent px-2 py-1 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        />
        <span class="text-xs text-muted-foreground">{t("settings.playback.countdownDesc")}</span>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.playback.overlayPosition")}</span>
        <select
          bind:value={autoplayLayout}
          onchange={() => sset("autoplayNextLayout", autoplayLayout)}
          class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="right">{t("settings.playback.right")}</option>
          <option value="left">{t("settings.playback.left")}</option>
        </select>
        <span class="text-xs text-muted-foreground">{t("settings.playback.overlayDesc")}</span>
      </label>
    </div>
  </section>

  <!-- Ratings -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.content.ageTitle")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.content.ageDescription")}</p>
    <div class="mt-3 flex flex-wrap items-center gap-3">
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.content.ratingCountry")}</span>
        <select bind:value={ratingCountry} class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">
          {#each RATING_COUNTRIES as c (c.code)}
            <option value={c.code}>{c.label}</option>
          {/each}
        </select>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.content.maxAge")}</span>
        <select bind:value={ageLimit} class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">
          {#each AGE_LIMIT_OPTIONS as o (o.value)}
            <option value={o.value}>{t(o.labelKey)}</option>
          {/each}
        </select>
      </label>
      <Button onclick={saveAgeSettings}>{t("common.save")}</Button>
      {#if ageSaved}<span class="text-sm text-green-400">✓</span>{/if}
    </div>
  </section>

  <!-- Watched threshold -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.playback.thresholdTitle")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.playback.thresholdDesc")}</p>
    <div class="mt-3 flex items-center gap-2">
      <input
        type="number"
        min="1"
        max="300"
        bind:value={thresholdInput}
        aria-label={t("settings.playback.thresholdTitle")}
        class="w-24 rounded-md border border-border bg-transparent px-2 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
      />
      <span class="text-sm text-muted-foreground">{t("settings.playback.seconds")}</span>
      <Button onclick={saveThreshold}>{t("common.save")}</Button>
      {#if thresholdSaved}<span class="text-sm text-green-400">✓</span>{/if}
    </div>
  </section>

  <!-- Library -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.library.title")}</h2>
    <div class="mt-3 flex flex-wrap items-center gap-4">
      <label class="flex items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.library.sortOrder")}</span>
        <select bind:value={librarySort} class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">
          <option value="manual">{t("settings.library.sortManual")}</option>
          <option value="title">{t("settings.library.sortTitle")}</option>
          <option value="rating">{t("settings.library.sortRating")}</option>
          <option value="year">{t("settings.library.sortYear")}</option>
        </select>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={historyEnabled} class="h-4 w-4" />
        {t("settings.library.recordHistory")}
      </label>
      <Button onclick={saveLibrary}>{t("common.save")}</Button>
      {#if librarySaved}<span class="text-sm text-green-400">✓</span>{/if}
    </div>
    <p class="mt-1 text-xs text-muted-foreground">{t("settings.library.sortOrderDesc")} {t("settings.library.recordHistoryDesc")}</p>
  </section>

  <!-- Notifications -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.notifications.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.notifications.description")}</p>
    <div class="mt-3 flex flex-col gap-2">
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={notifyDownload} onchange={(e) => void toggleNotifyDownload((e.currentTarget as HTMLInputElement).checked)} class="h-4 w-4" />
        {t("settings.notifications.downloadLabel")}
        <span class="text-xs text-muted-foreground">{t("settings.notifications.downloadDesc")}</span>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={notifyEpisode} onchange={(e) => void toggleNotifyEpisode((e.currentTarget as HTMLInputElement).checked)} class="h-4 w-4" />
        {t("settings.notifications.episodeLabel")}
        <span class="text-xs text-muted-foreground">{t("settings.notifications.episodeDesc")}</span>
      </label>
    </div>
  </section>

  <!-- Subtitles -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.subtitles.title")}</h2>
    <div class="mt-3 flex flex-col gap-3">
      <label class="flex flex-wrap items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.subtitles.defaultLanguage")}</span>
        <select
          bind:value={subtitleLang}
          onchange={() => sset("subtitleLang", subtitleLang)}
          class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          {#each SUBTITLE_LANGUAGES as l (l.code)}
            <option value={l.code}>{l.label}</option>
          {/each}
        </select>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input
          type="checkbox"
          bind:checked={subtitleDownload}
          onchange={() => sset("subtitleDownload", subtitleDownload ? 1 : 0)}
          class="h-4 w-4"
        />
        {t("settings.subtitles.autoDownload")}
      </label>
      <div>
        <p class="text-sm">
          SubDL: {subdlStatus ? subdlStatus + " (" + t("settings.subtitles.keySet") + ")" : t("settings.subtitles.keyRequired")}
        </p>
        <div class="mt-2 flex flex-wrap items-end gap-2">
          <Input
            type="password"
            autocomplete="off"
            placeholder={t("settings.subtitles.subdlPlaceholder")}
            bind:value={subdlInput}
            aria-label="SubDL API key"
            class="w-72"
          />
          <Button onclick={saveSubdlKey}>{t("common.save")}</Button>
          {#if subdlStatus}
            <Button
              variant="ghost"
              onclick={async () => {
                void clearSubdlKey();
              }}>{t("settings.subtitles.clearKey")}</Button>
          {/if}
        </div>
        {#if subdlError}
          <p class="mt-1 text-sm text-destructive" role="alert">{subdlError}</p>
        {/if}
        <p class="mt-1 text-xs text-muted-foreground">{t("settings.subtitles.subdlKeyDesc")}</p>
      </div>
      <div>
        <p class="text-sm">
          Wyzie: {wyzieStatus ? wyzieStatus + " (" + t("settings.subtitles.keySet") + ")" : t("settings.subtitles.keyRequired")}
        </p>
        <Button variant="secondary" class="mt-2" onclick={() => (showWyzie = true)}>
          {t("settings.subtitles.wyzieKey")}
        </Button>
      </div>
    </div>
  </section>

  <!-- Downloads & data -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.storage.installTitle")}</h2>
    <div class="mt-3 flex flex-col gap-3">
      <label class="block text-sm">
        <span class="text-muted-foreground">Downloads folder</span>
        <Input bind:value={downloadPath} onchange={() => sset("downloadPath", downloadPath)} class="mt-1 w-96" placeholder="/path/to/downloads" />
      </label>
      <label class="block text-sm">
        <span class="text-muted-foreground">Downloader folder</span>
        <Input bind:value={downloaderFolder} onchange={() => sset("downloaderFolder", downloaderFolder)} class="mt-1 w-96" placeholder="/path/to/yt-dlp" />
      </label>
      <p class="text-sm text-muted-foreground">
        Cache: {cacheSize === null ? "…" : fmtBytes(cacheSize)} · Downloads: {downloadsSize === null ? "…" : fmtBytes(downloadsSize)}
      </p>
      <div class="flex flex-wrap gap-2">
        <Button variant="secondary" disabled={storageBusy} onclick={() => void refreshSizes()}>Refresh</Button>
        <Button variant="secondary" disabled={storageBusy} onclick={doClearCache}>{t("settings.storage.clearCacheBtn")}</Button>
        <Button variant="destructive" disabled={storageBusy} onclick={() => openConfirm("deleteAll")}>{t("settings.storage.deleteAll")}</Button>
        <Button variant="secondary" disabled={storageBusy} onclick={() => openConfirm("clearWatch")}>{t("settings.storage.clearProgress")}</Button>
        <Button variant="destructive" disabled={storageBusy} onclick={() => openConfirm("reset")}>{t("settings.storage.resetApp")}</Button>
      </div>
      {#if storageMsg}
        <p class="text-sm text-muted-foreground" role="status">{storageMsg}</p>
      {/if}
    </div>
  </section>

  <!-- Backup -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.backup.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.backup.description")}</p>
    <div class="mt-3 flex flex-col gap-3">
      <div class="flex flex-wrap items-end gap-2">
        <label class="block text-sm">
          <span class="text-muted-foreground">{t("settings.backup.folder")}</span>
          <Input bind:value={exportFolder} onchange={() => sset("backupFolder", exportFolder)} class="mt-1 w-96" placeholder="/path/for/backups" />
        </label>
        <Button disabled={backupBusy || !exportFolder.trim()} onclick={handleExport}>{t("settings.backup.export")}</Button>
      </div>
      <div class="flex flex-wrap items-end gap-2">
        <label class="block text-sm">
          <span class="text-muted-foreground">Import file path</span>
          <Input bind:value={importPath} class="mt-1 w-96" placeholder="/path/to/streambert-backup-....json" />
        </label>
        <Button variant="secondary" disabled={backupBusy || !importPath.trim()} onclick={handleImportRead}>{t("settings.backup.import")}</Button>
      </div>
      {#if pendingImport}
        <div
          class="rounded-lg border border-destructive/50 p-3"
          role="alertdialog"
          tabindex="-1"
          aria-label="Confirm import"
          onkeydown={(e: KeyboardEvent) => {
            if (e.key === "Escape") pendingImport = null;
          }}
        >
          <p class="text-sm">
            Importing will overwrite {Object.keys(pendingImport).length} settings keys (saved, history, progress, preferences). This cannot be undone.
          </p>
          <div class="mt-2 flex gap-2">
            <Button onclick={confirmImport}>Import</Button>
            <Button id="settings-import-cancel" variant="ghost" onclick={() => (pendingImport = null)}>{t("common.close")}</Button>
          </div>
        </div>
      {/if}
      {#if backupMsg}
        <p class="text-sm text-muted-foreground" role="status">{backupMsg}</p>
      {/if}

      <h3 class="mt-4 text-base font-medium">{t("settings.backup.scheduled")}</h3>
      <p class="text-sm text-muted-foreground">{t("settings.backup.scheduledDesc")}</p>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" bind:checked={schedEnabled} class="h-4 w-4" />
        {t("settings.backup.scheduled")}
      </label>
      <label class="block text-sm">
        <span class="text-muted-foreground">{t("settings.backup.folder")}</span>
        <Input bind:value={schedPath} class="mt-1 w-96" placeholder="/path/for/scheduled/backups" />
      </label>
      <div class="flex flex-wrap items-end gap-3">
        <label class="text-sm">
          <span class="mr-2 text-muted-foreground">{t("settings.backup.frequency")}</span>
          <select bind:value={schedFreq} class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring">
            <option value="startup">{t("settings.backup.onStart")}</option>
            <option value="daily">{t("settings.backup.daily")}</option>
            <option value="weekly">{t("settings.backup.weekly")}</option>
            <option value="monthly">{t("settings.backup.monthly")}</option>
          </select>
        </label>
        <label class="text-sm">
          <span class="mr-2 text-muted-foreground">{t("settings.backup.keepLast")}</span>
          <input type="number" min="1" max="99" bind:value={schedKeep} aria-label={t("settings.backup.keepLast")} class="w-20 rounded-md border border-border bg-transparent px-2 py-1 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring" />
        </label>
        <Button onclick={saveScheduled}>{t("common.save")}</Button>
        {#if schedSaved}<span class="text-sm text-green-400">✓</span>{/if}
        <Button variant="secondary" disabled={backupBusy || !schedPath.trim()} onclick={backupNowScheduled}>Backup now</Button>
      </div>
      {#if schedLastRun}
        <p class="text-xs text-muted-foreground">Last run: {schedLastRun}</p>
      {/if}
    </div>
  </section>

  <!-- Updates -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.version.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">
      {t("settings.version.current")}: {appVersion || "…"}
    </p>
    <div class="mt-3 flex flex-col gap-2">
      <label class="flex items-center gap-2 text-sm">
        <input
          type="checkbox"
          bind:checked={autoCheck}
          onchange={() => sset("autoCheckUpdates", autoCheck ? 1 : 0)}
          class="h-4 w-4"
        />
        {t("settings.version.autoCheckTitle")}
        <span class="text-xs text-muted-foreground">{t("settings.version.autoCheckDesc")}</span>
      </label>
      <label class="flex flex-wrap items-center gap-2 text-sm">
        <span class="text-muted-foreground">{t("settings.version.checkVia", { source: updateSource })}</span>
        <select
          bind:value={updateSource}
          onchange={() => sset("updateSource", updateSource)}
          class="rounded-lg border border-border bg-transparent ps-2 pe-7 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <option value="github">GitHub</option>
          <option value="codeberg">Codeberg</option>
        </select>
      </label>
      <div class="flex items-center gap-2">
        <Button disabled={updateChecking} onclick={runUpdateCheck}>
          {updateChecking ? t("settings.version.checking") : t("settings.version.check")}
        </Button>
        {#if updateStatus}
          <span class="text-sm text-muted-foreground" role="status">{updateStatus}</span>
        {/if}
      </div>
    </div>
  </section>

  <!-- Discord -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.discord.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">{t("settings.discord.description")}</p>
    <div class="mt-3 flex flex-col gap-2">
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={discordOn} onchange={(e) => void persistDiscord({ enabled: (e.currentTarget as HTMLInputElement).checked })} class="h-4 w-4" />
        {t("settings.discord.enableLabel")}
        <span class="text-xs text-muted-foreground">{t("settings.discord.enableDesc")}</span>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={discordCover} onchange={(e) => void persistDiscord({ showCover: (e.currentTarget as HTMLInputElement).checked })} class="h-4 w-4" />
        {t("settings.discord.coverLabel")}
        <span class="text-xs text-muted-foreground">{t("settings.discord.coverDesc")}</span>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={discordTime} onchange={(e) => void persistDiscord({ showTimestamp: (e.currentTarget as HTMLInputElement).checked })} class="h-4 w-4" />
        {t("settings.discord.timeLabel")}
        <span class="text-xs text-muted-foreground">{t("settings.discord.timeDesc")}</span>
      </label>
      <label class="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={discordButton} onchange={(e) => void persistDiscord({ showButton: (e.currentTarget as HTMLInputElement).checked })} class="h-4 w-4" />
        {t("settings.discord.buttonLabel")}
        <span class="text-xs text-muted-foreground">{t("settings.discord.buttonDesc")}</span>
      </label>
    </div>
  </section>

  <!-- About -->
  <section class="mt-10">
    <h2 class="text-lg font-medium">{t("settings.about.title")}</h2>
    <p class="mt-1 text-sm text-muted-foreground">
      {t("settings.version.current")}: {appVersion || "…"}
    </p>
    <div class="mt-3 flex flex-col gap-2 text-sm text-muted-foreground">
      <p>{t("settings.about.license")} {t("settings.about.warranty")}</p>
      <p>{t("settings.about.upstream")}</p>
      <p>{t("settings.about.tmdb")}</p>
    </div>
  </section>

  {#if confirmKind}
    <div
      class="overlay fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4"
      role="presentation"
      onkeydown={(e: KeyboardEvent) => {
        if (e.key === "Escape") confirmKind = null;
      }}
    >
      <div role="alertdialog" aria-modal="true" aria-label={confirmKind === "reset" ? t("settings.storage.resetApp") : confirmKind === "deleteAll" ? t("settings.storage.deleteTitle") : t("settings.storage.progressConfirmTitle")} class="w-full max-w-md rounded-xl border border-border bg-card p-5 shadow-lg">
        {#if confirmKind === "deleteAll"}
          <p class="font-semibold">{t("settings.storage.deleteTitle")}</p>
          <p class="mt-2 text-sm text-muted-foreground">{t("settings.storage.deleteDesc")}</p>
          <div class="mt-4 flex gap-2">
            <Button variant="destructive" disabled={storageBusy} onclick={doDeleteAll}>{t("settings.storage.deleteConfirmBtn")}</Button>
            <Button variant="ghost" data-gamepad-close id="settings-confirm-cancel" onclick={() => (confirmKind = null)}>{t("common.close")}</Button>
          </div>
        {:else if confirmKind === "clearWatch"}
          <p class="font-semibold">{t("settings.storage.progressConfirmTitle")}</p>
          <p class="mt-2 text-sm text-muted-foreground">{t("settings.storage.progressConfirmDesc")}</p>
          <div class="mt-4 flex gap-2">
            <Button disabled={storageBusy} onclick={doClearWatch}>{t("settings.storage.progressConfirmBtn")}</Button>
            <Button variant="ghost" data-gamepad-close id="settings-confirm-cancel" onclick={() => (confirmKind = null)}>{t("common.close")}</Button>
          </div>
        {:else}
          <p class="font-semibold text-destructive">{t("settings.storage.resetApp")}</p>
          <p class="mt-2 text-sm text-muted-foreground">{t("settings.storage.resetDesc")} {t("settings.storage.irreversible")}</p>
          <div class="mt-4 flex gap-2">
            <Button variant="destructive" disabled={storageBusy} onclick={doResetApp}>{t("settings.storage.resetApp")}</Button>
            <Button variant="ghost" data-gamepad-close id="settings-confirm-cancel" onclick={() => (confirmKind = null)}>{t("common.close")}</Button>
          </div>
        {/if}
      </div>
    </div>
  {/if}

  {#if showWyzie}
    <WyzieKeyModal
      onDone={() => {
        showWyzie = false;
        void loadKeyStatuses();
      }}
      onSkip={() => (showWyzie = false)}
    />
  {/if}

  {#if showUpdate && updateInfo}
    <UpdateModal info={updateInfo} onClose={() => (showUpdate = false)} />
  {/if}
</div>
