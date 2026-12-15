// Shared appearance state (single owner): shell applies on mount,
// SettingsPage mutates + reapplies on save. Mirrors upstream
// appearance.js accent presets + App.jsx application (CSS vars on root,
// body classes for compact/no-anim; font zoom is applied by the shell
// wrapper since there is no Electron zoom factor here).

export interface AccentPreset {
  id: string;
  label: string;
  color: string;
  color2: string;
  dim: string;
  glow: string;
}

export const ACCENT_PRESETS: AccentPreset[] = [
  { id: "red", label: "Red", color: "#e50914", color2: "#ff1a24", dim: "rgba(229,9,20,0.15)", glow: "0 0 30px rgba(229,9,20,0.3)" },
  { id: "blue", label: "Blue", color: "#2563eb", color2: "#3b82f6", dim: "rgba(37,99,235,0.15)", glow: "0 0 30px rgba(37,99,235,0.3)" },
  { id: "purple", label: "Purple", color: "#7c3aed", color2: "#8b5cf6", dim: "rgba(124,58,237,0.15)", glow: "0 0 30px rgba(124,58,237,0.3)" },
  { id: "green", label: "Green", color: "#059669", color2: "#10b981", dim: "rgba(5,150,105,0.15)", glow: "0 0 30px rgba(5,150,105,0.3)" },
  { id: "orange", label: "Orange", color: "#d97706", color2: "#f59e0b", dim: "rgba(217,119,6,0.15)", glow: "0 0 30px rgba(217,119,6,0.3)" },
  { id: "pink", label: "Pink", color: "#db2777", color2: "#ec4899", dim: "rgba(219,39,119,0.15)", glow: "0 0 30px rgba(219,39,119,0.3)" },
];

export interface AppearanceState {
  accent: string;
  fontSize: string;
  compact: boolean;
  reduceAnimations: boolean;
}

export const appearanceState = $state<AppearanceState>({
  accent: "red",
  fontSize: "normal",
  compact: false,
  reduceAnimations: false,
});

export function fontZoom(fontSize: string): number {
  if (fontSize === "sm") return 0.85;
  if (fontSize === "lg") return 1.15;
  return 1;
}

// TMDB language change counter: shell observes bumps to refetch Home.
export const tmdbLangState = $state<{ version: number }>({ version: 0 });

export function bumpTmdbLangVersion(): void {
  tmdbLangState.version++;
}

export function resolveAccentValue(raw: unknown): string {
  if (typeof raw !== "string" || !raw) return "red";
  if (ACCENT_PRESETS.some((p) => p.id === raw)) return raw;
  if (raw.startsWith("#")) return raw;
  return "red";
}

export function applyAppearance(state: AppearanceState = appearanceState): void {
  if (typeof document === "undefined") return;
  const preset =
    ACCENT_PRESETS.find((p) => p.id === state.accent) ?? ACCENT_PRESETS[0];
  const root = document.documentElement;
  if (preset && ACCENT_PRESETS.some((p) => p.id === state.accent)) {
    root.style.setProperty("--primary", preset.color);
    root.style.setProperty("--ring", preset.color);
    root.style.setProperty("--red", preset.color);
  } else if (state.accent.startsWith("#")) {
    root.style.setProperty("--primary", state.accent);
    root.style.setProperty("--ring", state.accent);
    root.style.setProperty("--red", state.accent);
  } else {
    root.style.setProperty("--primary", preset.color);
    root.style.setProperty("--ring", preset.color);
    root.style.setProperty("--red", preset.color);
  }
  document.body.classList.toggle("compact-mode", state.compact);
  document.body.classList.toggle("no-anim", state.reduceAnimations);
}

export function loadAppearanceState(get: (key: string) => unknown): AppearanceState {
  const accent = get("accentColor");
  const fontSize = get("fontSize");
  appearanceState.accent = resolveAccentValue(accent);
  appearanceState.fontSize =
    fontSize === "sm" || fontSize === "lg" || fontSize === "normal" ? fontSize : "normal";
  appearanceState.compact = !!get("compactMode");
  appearanceState.reduceAnimations = !!get("reduceAnimations");
  return appearanceState;
}
