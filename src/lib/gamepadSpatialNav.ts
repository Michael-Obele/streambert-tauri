// DOM geometric focus navigation (Task 24, M6-1): faithful port of upstream
// streambert src/utils/gamepadSpatialNav.js with scoring extracted as pure
// functions over rects for bun tests. Upstream scoring: primary =
// projection onto pressed direction (must be > 0), perpendicular drift
// penalised x2.5, lowest score wins, no wrap-around. Initial pick:
// min(max(0,top)*2 + max(0,left)). dismissActiveOverlay upstream does NOT
// dispatch Escape: it clicks a close control inside the top modal root.
// Fix round: backdrop root.click() is a last resort ONLY when root.onclick
// is set; otherwise returns false so B falls through to page-back.

export interface RectLike {
  left: number;
  top: number;
  width: number;
  height: number;
}

export type SpatialDirection = "up" | "down" | "left" | "right";

export const DIR_VECTOR: Record<SpatialDirection, [number, number]> = {
  up: [0, -1],
  down: [0, 1],
  left: [-1, 0],
  right: [1, 0],
};

export function rectCenter(r: RectLike): { x: number; y: number } {
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
}

function sameRect(a: RectLike, b: RectLike): boolean {
  return (
    a.left === b.left && a.top === b.top &&
    a.width === b.width && a.height === b.height
  );
}

export function scoreSpatialCandidate(
  fromRect: RectLike,
  candidateRect: RectLike,
  dir: SpatialDirection,
): number | null {
  const fromCenter = rectCenter(fromRect);
  const center = rectCenter(candidateRect);
  const vx = center.x - fromCenter.x;
  const vy = center.y - fromCenter.y;
  const [dx, dy] = DIR_VECTOR[dir];
  const primary = vx * dx + vy * dy;
  if (primary <= 0) return null;
  const perpendicular = Math.abs(vx * dy - vy * dx);
  return primary + perpendicular * 2.5;
}

export function pickSpatialNextIndex(
  currentRect: RectLike,
  candidates: RectLike[],
  dir: SpatialDirection,
): number | null {
  let best: number | null = null;
  let bestScore = Infinity;
  for (let i = 0; i < candidates.length; i++) {
    const r = candidates[i];
    if (sameRect(r, currentRect)) continue;
    const score = scoreSpatialCandidate(currentRect, r, dir);
    if (score === null) continue;
    if (score < bestScore) {
      bestScore = score;
      best = i;
    }
  }
  return best;
}

export function pickInitialIndex(rects: RectLike[]): number | null {
  if (rects.length === 0) return null;
  let best: number | null = null;
  let bestScore = Infinity;
  for (let i = 0; i < rects.length; i++) {
    const score = Math.max(0, rects[i].top) * 2 + Math.max(0, rects[i].left);
    if (score < bestScore) {
      bestScore = score;
      best = i;
    }
  }
  return best;
}

export const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not(:disabled)",
  '[role="button"]:not([aria-disabled="true"])',
  ".card",
  ".sidebar-btn",
  '[tabindex]:not([tabindex="-1"])',
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
].join(",");

export const GAMEPAD_FOCUS_CLASS = "gamepad-focused";

const CLICKABLE_CURSORS = new Set(["pointer", "grab"]);

let currentEl: HTMLElement | null = null;

function isHTMLElement(el: unknown): el is HTMLElement {
  return typeof HTMLElement !== "undefined" && el instanceof HTMLElement;
}

function isVisible(el: Element): boolean {
  if (!(el instanceof HTMLElement)) return false;
  if (el.closest("[data-gamepad-ignore]")) return false;
  const style = getComputedStyle(el);
  if (style.visibility === "hidden" || style.display === "none") return false;
  if (el.offsetParent === null && style.position !== "fixed") return false;
  const rect = el.getBoundingClientRect();
  if (rect.width === 0 && rect.height === 0) return false;
  return rect.bottom > -80 && rect.top < window.innerHeight + 80;
}

function collectPointerRoots(root: ParentNode): HTMLElement[] {
  const nodes = root.querySelectorAll(
    "div, span, li, article, section, figure",
  );
  const out: HTMLElement[] = [];
  for (const el of Array.from(nodes)) {
    if (!isHTMLElement(el)) continue;
    if (!CLICKABLE_CURSORS.has(getComputedStyle(el).cursor)) continue;
    const parent = el.parentElement;
    if (parent && CLICKABLE_CURSORS.has(getComputedStyle(parent).cursor)) {
      continue;
    }
    if (!isVisible(el)) continue;
    out.push(el);
  }
  return out;
}

function isModalRoot(el: Element): boolean {
  if (!isHTMLElement(el)) return false;
  const style = getComputedStyle(el);
  if (style.position !== "fixed") return false;
  const rect = el.getBoundingClientRect();
  return (
    rect.width >= window.innerWidth * 0.6 &&
    rect.height >= window.innerHeight * 0.6
  );
}

export function getScopeRoot(): ParentNode {
  const overlays = Array.from(
    document.querySelectorAll('[class*="overlay"]'),
  ).filter((el) => isVisible(el) && isModalRoot(el));
  if (overlays.length === 0) return document;
  return overlays[overlays.length - 1] as ParentNode;
}

export function collectFocusables(
  root: ParentNode = getScopeRoot(),
): HTMLElement[] {
  const semantic = root.querySelectorAll(FOCUSABLE_SELECTOR);
  const pointerRoots = collectPointerRoots(root);
  const seen = new Set<Element>();
  const out: HTMLElement[] = [];
  for (const el of Array.from(semantic)) {
    if (!isVisible(el) || seen.has(el) || !isHTMLElement(el)) continue;
    seen.add(el);
    out.push(el);
  }
  for (const el of pointerRoots) {
    if (seen.has(el)) continue;
    seen.add(el);
    out.push(el);
  }
  return out;
}

function clearHighlight() {
  currentEl?.classList.remove(GAMEPAD_FOCUS_CLASS);
}

export function setGamepadFocus(
  el: HTMLElement | null,
  opts: { scroll?: boolean } = {},
): void {
  const { scroll = true } = opts;
  clearHighlight();
  currentEl = el || null;
  if (!currentEl) return;
  currentEl.classList.add(GAMEPAD_FOCUS_CLASS);
  try {
    currentEl.focus?.({ preventScroll: true });
  } catch {}
  if (scroll) {
    currentEl.scrollIntoView?.({
      block: "nearest",
      inline: "nearest",
      behavior: "smooth",
    });
  }
}

export function getGamepadFocus(): HTMLElement | null {
  return currentEl && document.contains(currentEl) ? currentEl : null;
}

export function clearGamepadFocus(): void {
  clearHighlight();
  currentEl = null;
}

export function confirmGamepadFocus(): boolean {
  const el = getGamepadFocus();
  if (!el) return false;
  el.click();
  return true;
}

export type OverlayDismissAction = "data-close" | "labelled-close" | "backdrop";

/** Pure dismiss-choice matrix (fix round): data-close > labelled > backdrop > none. */
export function chooseOverlayDismissAction(input: {
  hasDataClose: boolean;
  hasLabelledClose: boolean;
  rootHasOnclick: boolean;
}): OverlayDismissAction | null {
  if (input.hasDataClose) return "data-close";
  if (input.hasLabelledClose) return "labelled-close";
  if (input.rootHasOnclick) return "backdrop";
  return null;
}

export function isCloseLikeLabel(
  value: string | null | undefined,
): boolean {
  return !!value && /\b(cancel|close)\b/i.test(value);
}

export interface LabelledCloseCandidate {
  ariaLabel?: string | null;
  title?: string | null;
  text?: string | null;
}

/**
 * Pure labelled-close predicate (micro-fix 2): aria-label/title word match,
 * or short visible text (<= 40 chars, so body copy containing "close"
 * cannot false-positive). DOM querying stays in findLabelledClose.
 */
export function isLabelledCloseCandidate(c: LabelledCloseCandidate): boolean {
  if (isCloseLikeLabel(c.ariaLabel) || isCloseLikeLabel(c.title)) return true;
  const text = c.text?.trim() ?? "";
  return text.length > 0 && text.length <= 40 && isCloseLikeLabel(text);
}

function findLabelledClose(root: ParentNode): HTMLElement | null {
  const els = root.querySelectorAll(
    'button[aria-label], button[title], button, [role="button"]',
  );
  for (const el of Array.from(els)) {
    if (!isHTMLElement(el)) continue;
    if (
      isLabelledCloseCandidate({
        ariaLabel: el.getAttribute("aria-label"),
        title: el.getAttribute("title"),
        text: el.textContent,
      })
    ) {
      return el;
    }
  }
  return null;
}

export function dismissActiveOverlay(): boolean {
  const root = getScopeRoot();
  if (root === document) return false;
  const dataClose = (root as ParentNode).querySelector("[data-gamepad-close]");
  const labelledClose = findLabelledClose(root);
  const action = chooseOverlayDismissAction({
    hasDataClose: isHTMLElement(dataClose),
    hasLabelledClose: labelledClose !== null,
    rootHasOnclick: isHTMLElement(root) && !!root.onclick,
  });
  if (action === "data-close" && isHTMLElement(dataClose)) {
    dataClose.click();
    return true;
  }
  if (action === "labelled-close" && labelledClose) {
    labelledClose.click();
    return true;
  }
  if (action === "backdrop" && isHTMLElement(root)) {
    root.click();
    return true;
  }
  return false;
}

function pickInitial(candidates: HTMLElement[]): HTMLElement | null {
  const idx = pickInitialIndex(
    candidates.map((el) => el.getBoundingClientRect()),
  );
  return idx === null ? null : candidates[idx];
}

export function moveGamepadFocus(direction: SpatialDirection): void {
  const candidates = collectFocusables();
  if (candidates.length === 0) return;

  const from = getGamepadFocus();
  if (!from || !candidates.includes(from)) {
    setGamepadFocus(pickInitial(candidates));
    return;
  }

  const fromRect = from.getBoundingClientRect();
  const rects = candidates.map((el) => el.getBoundingClientRect());
  const idx = pickSpatialNextIndex(fromRect, rects, direction);
  if (idx !== null) setGamepadFocus(candidates[idx]);
}

export function ensureInitialFocus(): void {
  if (getGamepadFocus()) return;
  setGamepadFocus(pickInitial(collectFocusables()));
}
