// App-wide gamepad navigation state + wiring (Task 24, M6-1): Svelte 5
// runes replacement for upstream useGamepadNav.js + gamepadPlayerState.js.
// Pure loop/geometry live in gamepad.ts / gamepadSpatialNav.ts so they stay
// unit-testable without the Svelte compiler (same split as blockstats).
//
// Storage: upstream storage.get(STORAGE_KEYS.GAMEPAD_ENABLED) where the key
// is "gamepadEnabled" under the "streambert_" localStorage prefix, JSON
// encoded. Default ON; off only when the stored value is exactly false.
// SettingsPage persists the same key and dispatches
// "streambert:gamepad-settings-changed"; this module listens and stops
// the poll loop entirely (plus clears focus) while disabled, upstream
// useGamepadNav semantics.

import {
  BTN,
  GAMEPAD_ENABLED_KEY,
  GAMEPAD_SETTINGS_CHANGED_EVENT,
  gamepadEnabledFromStoredValue,
  startGamepadLoop,
} from "./gamepad";
import {
  clearGamepadFocus,
  confirmGamepadFocus,
  dismissActiveOverlay,
  ensureInitialFocus,
  moveGamepadFocus,
} from "./gamepadSpatialNav";

export const gamepadState = $state({
  enabled: true,
  connected: false,
  playerActive: false,
});

export function readStoredGamepadEnabled(): boolean {
  try {
    const raw = localStorage.getItem("streambert_" + GAMEPAD_ENABLED_KEY);
    const value = raw ? (JSON.parse(raw) as unknown) : null;
    return gamepadEnabledFromStoredValue(value);
  } catch {
    return true;
  }
}

export function setPlayerGamepadActive(value: boolean): void {
  gamepadState.playerActive = !!value;
}

export function isPlayerGamepadActive(): boolean {
  return gamepadState.playerActive;
}

export interface GamepadNavHandlers {
  onBack: () => void;
  onOpenSearch: () => void;
}

let activeHandlers: GamepadNavHandlers | null = null;
let stopLoop: (() => void) | null = null;
let started = false;
let singletonCleanup: (() => void) | null = null;
let navGeneration = 0;

function syncLoop(): void {
  if (gamepadState.enabled && !stopLoop) {
    stopLoop = startGamepadLoop(
      {
        onConnectionChange: (c) => {
          gamepadState.connected = c;
        },
        onDirection: (dir) => {
          ensureInitialFocus();
          moveGamepadFocus(dir);
        },
        onButtonDown: (i) => {
          if (i === BTN.A) {
            ensureInitialFocus();
            confirmGamepadFocus();
          } else if (i === BTN.B) {
            if (!dismissActiveOverlay()) activeHandlers?.onBack();
          } else if (i === BTN.START) {
            activeHandlers?.onOpenSearch();
          }
        },
      },
      () => !gamepadState.playerActive,
    );
  } else if (!gamepadState.enabled && stopLoop) {
    stopLoop();
    stopLoop = null;
    clearGamepadFocus();
    gamepadState.connected = false;
  }
}

export function initGamepadNav(handlers: GamepadNavHandlers): () => void {
  activeHandlers = handlers;
  if (started && singletonCleanup) return singletonCleanup;

  started = true;
  const myGeneration = ++navGeneration;
  gamepadState.enabled = readStoredGamepadEnabled();

  const onSettingsChanged = () => {
    gamepadState.enabled = readStoredGamepadEnabled();
    syncLoop();
  };
  if (typeof window !== "undefined") {
    window.addEventListener(GAMEPAD_SETTINGS_CHANGED_EVENT, onSettingsChanged);
  }
  syncLoop();

  singletonCleanup = () => {
    if (!started || navGeneration !== myGeneration) return;
    started = false;
    singletonCleanup = null;
    if (typeof window !== "undefined") {
      window.removeEventListener(
        GAMEPAD_SETTINGS_CHANGED_EVENT,
        onSettingsChanged,
      );
    }
    stopLoop?.();
    stopLoop = null;
    activeHandlers = null;
    clearGamepadFocus();
    gamepadState.connected = false;
  };
  return singletonCleanup;
}
