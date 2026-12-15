// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
// @ts-expect-error: node types not installed (same pattern as bun:test above)
import { readFileSync } from "node:fs";
import {
  AXIS_DEADZONE,
  BTN,
  DIR_REPEAT_DELAY,
  DIR_REPEAT_RATE,
  gamepadEnabledFromStoredValue,
  matchPlayerGamepadExit,
  normalizePlayerGamepadExit,
  playerActionForButton,
  playerActionForDirection,
  resolveDirection,
  startGamepadLoop,
  type GamepadLike,
} from "./gamepad";

function padWith(
  pressed: number[] = [],
  axes: number[] = [0, 0],
  connected = true,
): { connected: boolean; buttons: { pressed: boolean; value: number }[]; axes: number[] } {
  const buttons = Array.from({ length: 17 }, () => ({
    pressed: false,
    value: 0,
  }));
  for (const i of pressed) buttons[i] = { pressed: true, value: 1 };
  return { connected, buttons, axes };
}

function makeHarness(initial: Array<GamepadLike | null>) {
  let pads: Array<GamepadLike | null> = initial;
  let time = 0;
  let nextId = 1;
  const pending = new Map<number, () => void>();
  const deps = {
    getGamepads: () => pads,
    requestAnimationFrame: (cb: () => void) => {
      const id = nextId++;
      pending.set(id, cb);
      return id;
    },
    cancelAnimationFrame: (id: number) => {
      pending.delete(id);
    },
    now: () => time,
  };
  return {
    deps,
    setPads(next: Array<GamepadLike | null>) {
      pads = next;
    },
    step(ms = 0) {
      time += ms;
      const cbs = [...pending.values()];
      pending.clear();
      for (const cb of cbs) cb();
    },
  };
}

test("constants match upstream gamepad.js", () => {
  expect(BTN.A).toBe(0);
  expect(BTN.B).toBe(1);
  expect(BTN.Y).toBe(3);
  expect(BTN.LB).toBe(4);
  expect(BTN.START).toBe(9);
  expect(BTN.UP).toBe(12);
  expect(BTN.RIGHT).toBe(15);
  expect(AXIS_DEADZONE).toBe(0.45);
  expect(DIR_REPEAT_DELAY).toBe(420);
  expect(DIR_REPEAT_RATE).toBe(140);
});

test("gamepadEnabledFromStoredValue: off only when stored value is exactly false", () => {
  expect(gamepadEnabledFromStoredValue(false)).toBe(false);
  expect(gamepadEnabledFromStoredValue(null)).toBe(true);
  expect(gamepadEnabledFromStoredValue(undefined)).toBe(true);
  expect(gamepadEnabledFromStoredValue(true)).toBe(true);
  expect(gamepadEnabledFromStoredValue(0)).toBe(true);
});

test("loop: button edge fires once on press and once on release while held", () => {
  const h = makeHarness([padWith([BTN.A])]);
  const downs: number[] = [];
  const ups: number[] = [];
  const stop = startGamepadLoop(
    { onButtonDown: (i) => downs.push(i), onButtonUp: (i) => ups.push(i) },
    undefined,
    h.deps,
  );
  h.step();
  h.step();
  h.step();
  expect(downs).toEqual([BTN.A]);
  expect(ups).toEqual([]);
  h.setPads([padWith([])]);
  h.step();
  h.step();
  expect(downs).toEqual([BTN.A]);
  expect(ups).toEqual([BTN.A]);
  stop();
});

test("loop: connection callback fires on transitions only", () => {
  const h = makeHarness([null]);
  const conns: boolean[] = [];
  const stop = startGamepadLoop(
    { onConnectionChange: (c) => conns.push(c) },
    undefined,
    h.deps,
  );
  h.step();
  h.step();
  expect(conns).toEqual([]);
  h.setPads([padWith([])]);
  h.step();
  h.step();
  expect(conns).toEqual([true]);
  h.setPads([null]);
  h.step();
  expect(conns).toEqual([true, false]);
  stop();
});

test("loop: first connected pad wins; null and disconnected pads skipped", () => {
  const h = makeHarness([
    null,
    padWith([BTN.B], [0, 0], false),
    padWith([BTN.A]),
  ]);
  const downs: number[] = [];
  const stop = startGamepadLoop(
    { onButtonDown: (i) => downs.push(i) },
    undefined,
    h.deps,
  );
  h.step();
  expect(downs).toEqual([BTN.A]);
  stop();
});

test("loop: analog value above 0.5 counts as pressed, 0.5 does not", () => {
  const half = padWith([]);
  half.buttons![BTN.A] = { pressed: false, value: 0.5 };
  const over = padWith([]);
  over.buttons![BTN.A] = { pressed: false, value: 0.6 };
  const h = makeHarness([half]);
  const downs: number[] = [];
  const stop = startGamepadLoop(
    { onButtonDown: (i) => downs.push(i) },
    undefined,
    h.deps,
  );
  h.step();
  expect(downs).toEqual([]);
  h.setPads([over]);
  h.step();
  expect(downs).toEqual([BTN.A]);
  stop();
});

test("loop: stick deadzone is strict; direction repeats at 420ms then every 140ms", () => {
  const h = makeHarness([padWith([], [0, -0.44])]);
  const dirs: string[] = [];
  const stop = startGamepadLoop(
    { onDirection: (d) => dirs.push(d) },
    undefined,
    h.deps,
  );
  h.step(0);
  expect(dirs).toEqual([]);
  h.setPads([padWith([], [0, -0.45])]);
  h.step(0);
  expect(dirs).toEqual([]);
  h.setPads([padWith([], [0.9, 0])]);
  h.step(0);
  expect(dirs).toEqual(["right"]);
  h.step(419);
  expect(dirs).toEqual(["right"]);
  h.step(1);
  expect(dirs).toEqual(["right", "right"]);
  h.step(139);
  expect(dirs).toEqual(["right", "right"]);
  h.step(1);
  expect(dirs).toEqual(["right", "right", "right"]);
  h.setPads([padWith([], [0, 0])]);
  h.step(0);
  h.setPads([padWith([], [0.9, 0])]);
  h.step(0);
  expect(dirs).toEqual(["right", "right", "right", "right"]);
  stop();
});

test("loop: direction change fires immediately without waiting for repeat", () => {
  const h = makeHarness([padWith([], [0.9, 0])]);
  const dirs: string[] = [];
  const stop = startGamepadLoop(
    { onDirection: (d) => dirs.push(d) },
    undefined,
    h.deps,
  );
  h.step(0);
  h.setPads([padWith([], [0, -0.9])]);
  h.step(10);
  expect(dirs).toEqual(["right", "up"]);
  stop();
});

test("loop: disconnect resets button edges and direction state", () => {
  const h = makeHarness([padWith([BTN.A], [0.9, 0])]);
  const downs: number[] = [];
  const dirs: string[] = [];
  const stop = startGamepadLoop(
    {
      onButtonDown: (i) => downs.push(i),
      onDirection: (d) => dirs.push(d),
    },
    undefined,
    h.deps,
  );
  h.step(0);
  expect(downs).toEqual([BTN.A]);
  expect(dirs).toEqual(["right"]);
  h.setPads([null]);
  h.step(0);
  h.setPads([padWith([BTN.A], [0.9, 0])]);
  h.step(0);
  expect(downs).toEqual([BTN.A, BTN.A]);
  expect(dirs).toEqual(["right", "right"]);
  stop();
});

test("loop: inactive gate suppresses dispatch but tracks connection and edges", () => {
  const h = makeHarness([padWith([BTN.A], [0.9, 0])]);
  const downs: number[] = [];
  const dirs: string[] = [];
  const conns: boolean[] = [];
  let active = false;
  const stop = startGamepadLoop(
    {
      onButtonDown: (i) => downs.push(i),
      onDirection: (d) => dirs.push(d),
      onConnectionChange: (c) => conns.push(c),
    },
    () => active,
    h.deps,
  );
  h.step(0);
  expect(conns).toEqual([true]);
  expect(downs).toEqual([]);
  expect(dirs).toEqual([]);
  active = true;
  h.step(10);
  // Button edge was consumed while inactive (upstream tracks prevButtons
  // regardless); direction repeat clock started at t=0, first repeat 420.
  expect(downs).toEqual([]);
  expect(dirs).toEqual([]);
  h.step(410);
  expect(dirs).toEqual(["right"]);
  expect(downs).toEqual([]);
  h.setPads([padWith([], [0, 0])]);
  h.step(0);
  h.setPads([padWith([BTN.A], [0, 0])]);
  h.step(0);
  expect(downs).toEqual([BTN.A]);
  stop();
});

test("loop: stop cancels the pending frame", () => {
  const h = makeHarness([padWith([BTN.A])]);
  const downs: number[] = [];
  const stop = startGamepadLoop(
    { onButtonDown: (i) => downs.push(i) },
    undefined,
    h.deps,
  );
  h.step(0);
  stop();
  h.setPads([padWith([])]);
  h.step(0);
  h.setPads([padWith([BTN.A])]);
  h.step(0);
  expect(downs).toEqual([BTN.A]);
});

test("resolveDirection: upstream priority up > down > left > right", () => {
  expect(resolveDirection(padWith([BTN.UP, BTN.LEFT]).buttons, [0, 0])).toBe("up");
  expect(resolveDirection(padWith([BTN.DOWN, BTN.LEFT]).buttons, [0, 0])).toBe("down");
  expect(resolveDirection(padWith([BTN.RIGHT]).buttons, [0, -0.9])).toBe("up");
  expect(resolveDirection(padWith([]).buttons, [-0.9, 0])).toBe("left");
  expect(resolveDirection(padWith([]).buttons, [0.9, 0])).toBe("right");
  expect(resolveDirection(padWith([]).buttons, [0.45, -0.45])).toBeNull();
  expect(resolveDirection(undefined, undefined)).toBeNull();
});

test("playerActionForButton mirrors playerGamepadScript buttons", () => {
  expect(playerActionForButton(BTN.A, { fullscreen: false })).toEqual({ type: "toggle-play" });
  expect(playerActionForButton(BTN.Y, { fullscreen: false })).toEqual({ type: "toggle-fullscreen" });
  expect(playerActionForButton(BTN.LB, { fullscreen: false })).toEqual({ type: "seek", delta: -15 });
  expect(playerActionForButton(BTN.RB, { fullscreen: true })).toEqual({ type: "seek", delta: 15 });
  expect(playerActionForButton(BTN.B, { fullscreen: true })).toEqual({ type: "exit-fullscreen" });
  expect(playerActionForButton(BTN.B, { fullscreen: false })).toEqual({ type: "gamepad-exit" });
  expect(playerActionForButton(BTN.X, { fullscreen: false })).toBeNull();
  expect(playerActionForButton(BTN.START, { fullscreen: false })).toBeNull();
});

test("playerActionForDirection mirrors seek/volume mapping", () => {
  expect(playerActionForDirection("left")).toEqual({ type: "seek", delta: -10 });
  expect(playerActionForDirection("right")).toEqual({ type: "seek", delta: 10 });
  expect(playerActionForDirection("up")).toEqual({ type: "volume", delta: 0.1 });
  expect(playerActionForDirection("down")).toEqual({ type: "volume", delta: -0.1 });
});

test("normalizePlayerGamepadExit keeps a non-empty sourceId only", () => {
  expect(normalizePlayerGamepadExit({ sourceId: "vidrift" })).toEqual({ sourceId: "vidrift" });
  expect(normalizePlayerGamepadExit({ sourceId: "" })).toEqual({});
  expect(normalizePlayerGamepadExit({ sourceId: 42 })).toEqual({});
  expect(normalizePlayerGamepadExit(null)).toEqual({});
  expect(normalizePlayerGamepadExit("vidrift")).toEqual({});
});

test("matchPlayerGamepadExit routes main/pip and ignores stale sessions", () => {
  expect(matchPlayerGamepadExit({ sourceId: "vidrift" }, "vidrift", "vidrift-pip")).toBe("main");
  expect(matchPlayerGamepadExit({ sourceId: "vidrift-pip" }, "vidrift", "vidrift-pip")).toBe("pip");
  expect(matchPlayerGamepadExit({ sourceId: "hianime" }, "vidrift", "vidrift-pip")).toBeNull();
  expect(matchPlayerGamepadExit({ sourceId: "vidrift-pip" }, "vidrift", null)).toBeNull();
  // Fix round: empty/missing sourceId is unknown identity -> never routes,
  // even with a live main or pip session open.
  expect(matchPlayerGamepadExit({}, "vidrift", "vidrift-pip")).toBeNull();
  expect(matchPlayerGamepadExit({ sourceId: "" }, "vidrift", "vidrift-pip")).toBeNull();
  expect(matchPlayerGamepadExit({ sourceId: "" }, null, "vidrift-pip")).toBeNull();
  expect(matchPlayerGamepadExit({}, null, null)).toBeNull();
  expect(matchPlayerGamepadExit(null, "vidrift", null)).toBeNull();
  expect(matchPlayerGamepadExit(undefined, "vidrift", "vidrift-pip")).toBeNull();
});

test("injected gamepad_player.js pins transport and constants", () => {
  const text = readFileSync(
    new URL("../../src-tauri/src/injected/gamepad_player.js", import.meta.url),
    "utf8",
  );
  expect(text).toContain("__gamepadControlsInjected");
  expect(text).toContain("__sb_q");
  expect(text).toContain('event: "gamepad-exit"');
  expect(text).toContain("postMessage");
  expect(text).toContain("navigator.getGamepads");
  expect(text).toContain("0.45");
  expect(text).toContain("420");
  expect(text).toContain("140");
  expect(text).toContain("requestFullscreen");
  expect(text).toContain("seek(-15)");
  expect(text).toContain("seek(15)");
  expect(text).toContain("changeVolume(0.1)");
  expect(text).toContain("changeVolume(-0.1)");
  expect(text).toContain("window.top === window.self");
  expect(text).toContain("__gamepadControlsCleanup");
});