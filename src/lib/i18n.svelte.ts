import en from "./locales/en/translation.json";
import de from "./locales/de/translation.json";
import es from "./locales/es/translation.json";
import fr from "./locales/fr/translation.json";
import it from "./locales/it/translation.json";
import zh from "./locales/zh/translation.json";

export const SUPPORTED_LOCALES = [
  { value: "en", label: "English" },
  { value: "de", label: "Deutsch" },
  { value: "es", label: "Español" },
  { value: "fr", label: "Français" },
  { value: "it", label: "Italiano" },
  { value: "zh", label: "中文" },
] as const;

export type LocaleCode = (typeof SUPPORTED_LOCALES)[number]["value"];

const RESOURCES: Record<LocaleCode, Record<string, unknown>> = {
  en: en as Record<string, unknown>,
  de: de as Record<string, unknown>,
  es: es as Record<string, unknown>,
  fr: fr as Record<string, unknown>,
  it: it as Record<string, unknown>,
  zh: zh as Record<string, unknown>,
};

// Upstream storage.get() reads JSON from "streambert_<key>"; its UI_LANG key
// is undefined there, so this uses the intended "uiLang" slot with same shape.
const UI_LANG_STORAGE_KEY = "streambert_uiLang";

function isLocale(value: unknown): value is LocaleCode {
  return SUPPORTED_LOCALES.some((l) => l.value === value);
}

function readStoredLocale(): LocaleCode {
  try {
    const raw = localStorage.getItem(UI_LANG_STORAGE_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    return isLocale(parsed) ? parsed : "en";
  } catch {
    return "en";
  }
}

export const localeState = $state<{ current: LocaleCode }>({
  current: readStoredLocale(),
});

if (typeof document !== "undefined") {
  document.documentElement.lang = localeState.current;
}

export function setLocale(code: LocaleCode): void {
  if (!isLocale(code)) return;
  localeState.current = code;
  try {
    localStorage.setItem(UI_LANG_STORAGE_KEY, JSON.stringify(code));
  } catch {}
  document.documentElement.lang = code;
}

function lookup(dict: Record<string, unknown>, keyPath: string): unknown {
  let node: unknown = dict;
  for (const part of keyPath.split(".")) {
    if (node === null || typeof node !== "object") return undefined;
    node = (node as Record<string, unknown>)[part];
  }
  return node;
}

export function t(keyPath: string, vars?: Record<string, string | number>): string {
  const current = RESOURCES[localeState.current];
  let value = lookup(current, keyPath);
  if (typeof value !== "string" || value === "") value = lookup(RESOURCES.en, keyPath);
  if (typeof value !== "string" || value === "") return keyPath;
  if (!vars) return value;
  return value.replace(/\{\{\s*(\w+)\s*\}\}/g, (_m, name: string) =>
    vars[name] !== undefined ? String(vars[name]) : _m,
  );
}
