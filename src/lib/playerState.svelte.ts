import type { SourceId } from "./sources";

export interface PlayerBounds {
  width: number;
  height: number;
  x: number;
  y: number;
}

export interface CapturedStream {
  url: string;
  sourceId: string;
  at: number;
}

export interface CapturedSubtitle {
  url: string;
  lang: string;
}

export interface DownloadRequested {
  url: string;
  sourceId: string;
}

// Shared player selection/bounds for the not-yet-mounted child webview (M2-3).
// Movie/TV pages write selection + container bounds here; M2-3 consumes it.
// Bounds are viewport-relative (getBoundingClientRect), matching how a child
// webview overlay is positioned by the shell.
//
// M2-4 capture state: pages reset these per open (on play, and clear on
// close/unmount/source switch). capturedSubtitles is deduped by url and
// capped at 50 by the capturing page.
export const playerState = $state<{
  bounds: PlayerBounds | null;
  selectedSourceId: SourceId;
  season: number | null;
  episode: number | null;
  fullscreen: boolean;
  capturedStream: CapturedStream | null;
  capturedSubtitles: CapturedSubtitle[];
  downloadRequested: DownloadRequested | null;
}>({
  bounds: null,
  selectedSourceId: "vidrift",
  season: null,
  episode: null,
  fullscreen: false,
  capturedStream: null,
  capturedSubtitles: [],
  downloadRequested: null,
});