// Framework-free gamepad core (Task 24, M6-1): faithful port of upstream
// streambert src/utils/gamepad.js (startGamepadLoop) plus the pure
// player-action mapper mirroring src/utils/playerGamepadScript.js and the
// player-gamepad-exit payload normalizer for api.ts. The injected Rust
// file src-tauri/src/injected/gamepad_player.js is the source of truth for
// the in-player script; the mapper here MUST stay in parity with it
// (Rust substring tests + gamepad.test.ts pin both sides).

export const BTN = {
  A: 0,
  B: 1,
  X: 2,
  Y: 3,
  LB: 4,
  RB: 5,
  LT: 6,
  RT: 7,
  BACK: 8,
  START: 9,
  LS: 10,
  RS: 11,
  UP: 12,
  DOWN: 13,
  LEFT: 14,
  RIGHT: 15,
  HOME: 16,
} as const;

export const AXIS_DEADZONE = 0.45;
export const DIR_REPEAT_DELAY = 420;
export const DIR_REPEAT_RATE = 140;

export const GAMEPAD_ENABLED_KEY = "gamepadEnabled";
export const GAMEPAD_SETTINGS_CHANGED_EVENT =
  "streambert:gamepad-settings-changed";

export function gamepadEnabledFromStoredValue(raw: unknown): boolean {
  return raw !== false;
}

export type GamepadDirection = "up" | "down" | "left" | "right";

export interface GamepadButtonLike {
  pressed?: boolean;
  value?: number;
}

export type GamepadButtonInput =
  | GamepadButtonLike
  | boolean
  | number
  | null
  | undefined;

export interface GamepadLike {
  connected?: boolean;
  buttons?: ArrayLike<GamepadButtonInput>;
  axes?: ArrayLike<number>;
}

export function buttonPressed(b: GamepadButtonInput): boolean {
  if (b === null || b === undefined) return false;
  if (typeof b === "boolean") return b;
  if (typeof b === "number") return b > 0.5;
  return !!b.pressed || (b.value || 0) > 0.5;
}

export function resolveDirection(
  buttons: ArrayLike<GamepadButtonInput> | undefined,
  axes: ArrayLike<number> | undefined,
): GamepadDirection | null {
  const lx = axes?.[0] || 0;
  const ly = axes?.[1] || 0;
  if (buttonPressed(buttons?.[BTN.UP]) || ly < -AXIS_DEADZONE) return "up";
  if (buttonPressed(buttons?.[BTN.DOWN]) || ly > AXIS_DEADZONE) return "down";
  if (buttonPressed(buttons?.[BTN.LEFT]) || lx < -AXIS_DEADZONE) return "left";
  if (buttonPressed(buttons?.[BTN.RIGHT]) || lx > AXIS_DEADZONE) return "right";
  return null;
}

export interface GamepadLoopHandlers {
  onButtonDown?: (buttonIndex: number) => void;
  onButtonUp?: (buttonIndex: number) => void;
  onDirection?: (dir: GamepadDirection) => void;
  onConnectionChange?: (connected: boolean) => void;
}

export interface GamepadLoopDeps {
  getGamepads?: () =>
    | ArrayLike<GamepadLike | null | undefined>
    | null
    | undefined;
  requestAnimationFrame?: (cb: () => void) => number;
  cancelAnimationFrame?: (id: number) => void;
  now?: () => number;
}

function defaultGetGamepads(): ArrayLike<GamepadLike | null | undefined> {
  const nav = (globalThis as { navigator?: Navigator }).navigator;
  return nav?.getGamepads ? nav.getGamepads() : [];
}

export function readFirstPad(
  getGamepads: GamepadLoopDeps["getGamepads"],
): GamepadLike | null {
  const pads = getGamepads ? getGamepads() : defaultGetGamepads();
  if (!pads) return null;
  for (let i = 0; i < pads.length; i++) {
    const p = pads[i];
    if (p && p.connected !== false) return p;
  }
  return null;
}

export function startGamepadLoop(
  handlers: GamepadLoopHandlers,
  isActive?: () => boolean,
  deps: GamepadLoopDeps = {},
): () => void {
  const { onButtonDown, onButtonUp, onDirection, onConnectionChange } =
    handlers;
  const requestFrame =
    deps.requestAnimationFrame ??
    ((cb: () => void) => globalThis.requestAnimationFrame(cb));
  const cancelFrame =
    deps.cancelAnimationFrame ??
    ((id: number) => globalThis.cancelAnimationFrame(id));
  const now = deps.now ?? (() => performance.now());

  let raf: number | null = null;
  let prevButtons: boolean[] = [];
  let wasConnected = false;
  let dirState: { dir: GamepadDirection; next: number } | null = null;

  const markConnected = (v: boolean) => {
    if (wasConnected === v) return;
    wasConnected = v;
    onConnectionChange?.(v);
  };

  const tick = () => {
    raf = requestFrame(tick);
    const pad = readFirstPad(deps.getGamepads);

    if (!pad) {
      markConnected(false);
      prevButtons = [];
      dirState = null;
      return;
    }
    markConnected(true);

    const active = isActive ? isActive() : true;

    const buttons = pad.buttons;
    const buttonCount = buttons ? buttons.length : 0;
    for (let i = 0; i < buttonCount; i++) {
      const pressed = buttonPressed(buttons?.[i]);
      const wasPressed = !!prevButtons[i];
      if (active && pressed && !wasPressed) onButtonDown?.(i);
      if (active && !pressed && wasPressed) onButtonUp?.(i);
      prevButtons[i] = pressed;
    }

    const dir = resolveDirection(buttons, pad.axes);
    const t = now();
    if (dir) {
      if (!dirState || dirState.dir !== dir) {
        dirState = { dir, next: t + DIR_REPEAT_DELAY };
        if (active) onDirection?.(dir);
      } else if (t >= dirState.next) {
        dirState.next = t + DIR_REPEAT_RATE;
        if (active) onDirection?.(dir);
      }
    } else {
      dirState = null;
    }
  };

  raf = requestFrame(tick);

  return function stop() {
    if (raf !== null) cancelFrame(raf);
    raf = null;
  };
}

export type PlayerGamepadAction =
  | { type: "toggle-play" }
  | { type: "seek"; delta: number }
  | { type: "volume"; delta: number }
  | { type: "toggle-fullscreen" }
  | { type: "exit-fullscreen" }
  | { type: "gamepad-exit" };

export function playerActionForButton(
  index: number,
  opts: { fullscreen: boolean },
): PlayerGamepadAction | null {
  if (index === BTN.A) return { type: "toggle-play" };
  if (index === BTN.Y) return { type: "toggle-fullscreen" };
  if (index === BTN.LB) return { type: "seek", delta: -15 };
  if (index === BTN.RB) return { type: "seek", delta: 15 };
  if (index === BTN.B) {
    return opts.fullscreen
      ? { type: "exit-fullscreen" }
      : { type: "gamepad-exit" };
  }
  return null;
}

export function playerActionForDirection(
  dir: GamepadDirection,
): PlayerGamepadAction {
  if (dir === "left") return { type: "seek", delta: -10 };
  if (dir === "right") return { type: "seek", delta: 10 };
  if (dir === "up") return { type: "volume", delta: 0.1 };
  return { type: "volume", delta: -0.1 };
}

export interface PlayerGamepadExitPayload {
  sourceId?: string;
}

function sourceIdOf(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

export function normalizePlayerGamepadExit(
  payload: unknown,
): PlayerGamepadExitPayload {
  if (payload === null || typeof payload !== "object" || Array.isArray(payload)) {
    return {};
  }
  const sourceId = sourceIdOf(
    (payload as Record<string, unknown>).sourceId,
  );
  return sourceId !== undefined ? { sourceId } : {};
}

export function matchPlayerGamepadExit(
  payload: unknown,
  mainSourceId: string | null | undefined,
  pipSourceId: string | null | undefined,
): "main" | "pip" | null {
  const { sourceId } = normalizePlayerGamepadExit(payload);
  // Fix round: missing/empty sourceId is UNKNOWN identity (Rust may emit ""
  // via unwrap_or_default in races before current_source_id is stamped).
  // Never close a live player on an unknown exit; only an exact match
  // against an open main/pip session routes.
  if (sourceId === undefined) return null;
  if (mainSourceId && sourceId === mainSourceId) return "main";
  if (pipSourceId && sourceId === pipSourceId) return "pip";
  return null;
}
