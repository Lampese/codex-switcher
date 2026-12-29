import { useSyncExternalStore } from "react";
import { languageNameTag, preference, resolve, type Language, type Preference } from "./locale.ts";
import { createPreferenceWriter } from "./preferenceWriter.ts";
import { formatMessage } from "./format.ts";
import chinese from "./zh-CN.json" with { type: "json" };

const systemLanguage = () => resolve("system", navigator.language);
const desktop = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const key = "switcher.browser.language";
const subscribers = new Set<() => void>();
let current: Preference = "en";
let locale: Language = "en";
let snapshot = 0;

function apply(next: Preference) {
  const language = resolve(next, navigator.language);
  document.documentElement.lang = language;
  if (current === next && language === locale) return;
  current = next;
  locale = language;
  snapshot++;
  subscribers.forEach(notify => notify());
}

export function t(source: string, ...values: (string | number)[]): string {
  return formatMessage(source, values, locale === "zh-CN" ? chinese : undefined);
}

function subscribe(notify: () => void) {
  subscribers.add(notify);
  return () => { subscribers.delete(notify); };
}

export function useLanguage() {
  useSyncExternalStore(subscribe, () => snapshot);
  return current;
}

const displayNames = new Map<Language, Intl.DisplayNames>();

export function languageOptionName(code: Language, nativeName: string) {
  if (code === locale) return nativeName;
  try {
    let names = displayNames.get(locale);
    if (!names) {
      names = new Intl.DisplayNames([locale], { type: "language", fallback: "none" });
      displayNames.set(locale, names);
    }
    const translated = names.of(languageNameTag(code));
    return translated && translated !== nativeName ? `${translated} · ${nativeName}` : nativeName;
  } catch {
    return nativeName;
  }
}

const writer = createPreferenceWriter(apply, async (next) => {
  if (desktop) {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("set_ui_language", { preference: next, simplified: systemLanguage() === "zh-CN" });
  } else {
    try {
      localStorage.setItem(key, next);
    } catch {
      // Keep the choice for this session when storage is blocked.
    }
  }
});

export const setLanguage = writer.set;

export async function initializeLanguage() {
  if (!desktop) {
    let saved: string | null = null;
    try {
      saved = localStorage.getItem(key);
    } catch {
      // The browser may block storage.
    }
    writer.receive(saved === null ? "system" : preference(saved));
    window.addEventListener("storage", event => {
      if (event.key === key || event.key === null) {
        writer.receive(event.newValue === null ? "system" : preference(event.newValue));
      }
    });
    window.addEventListener("languagechange", () => apply(current));
    return;
  }
  const [{ invoke }, { listen }] = await Promise.all([import("@tauri-apps/api/core"), import("@tauri-apps/api/event")]);
  let notified = false;
  try {
    await listen<string>("ui-language-changed", event => {
      notified = true;
      writer.receive(preference(event.payload));
    });
    const saved = await invoke<string>("get_ui_language", { simplified: systemLanguage() === "zh-CN" });
    if (!notified) writer.receive(preference(saved));
  } catch {
    if (!notified) writer.receive("en");
  }
  window.addEventListener("languagechange", () => {
    apply(current);
    void invoke("get_ui_language", { simplified: systemLanguage() === "zh-CN" }).catch(() => {});
  });
}
