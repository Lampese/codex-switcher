import { useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { languageNameTag, preference, resolve, type Language, type Preference } from "./locale";
import { createPreferenceWriter } from "./preferenceWriter";
import { formatMessage } from "./format";
import chinese from "./zh-CN.json";

const systemLanguage = () => resolve("system", navigator.language);
const desktop = "__TAURI_INTERNALS__" in window;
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
  const catalog: Record<string, string> = chinese;
  const message = locale !== "en" && Object.prototype.hasOwnProperty.call(catalog, source)
    ? catalog[source] || source
    : source;
  return formatMessage(message, values);
}

function subscribe(notify: () => void) {
  subscribers.add(notify);
  return () => { subscribers.delete(notify); };
}

export function useLanguage() {
  useSyncExternalStore(subscribe, () => snapshot);
  return current;
}

export function getLocale(): Language {
  return locale;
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
    await invoke("set_ui_language", { preference: next, simplified: systemLanguage() === "zh-CN" });
  } else {
    try { localStorage.setItem(key, next); } catch { /* Session-only preference. */ }
  }
});

export const setLanguage = writer.set;

export async function initializeLanguage() {
  if (!desktop) {
    let saved: string | null = null;
    try { saved = localStorage.getItem(key); } catch { /* Storage may be blocked. */ }
    writer.receive(saved === null ? "system" : preference(saved));
    window.addEventListener("storage", event => {
      if (event.key === key) writer.receive(event.newValue === null ? "system" : preference(event.newValue));
    });
    window.addEventListener("languagechange", () => apply(current));
    return;
  }
  let notified = false;
  try {
    await listen<string>("ui-language-changed", event => {
      notified = true;
      writer.receive(preference(event.payload));
    });
    const saved = await invoke<string>("get_ui_language", { simplified: systemLanguage() === "zh-CN" });
    if (!notified) writer.receive(preference(saved));
  } catch { if (!notified) writer.receive("en"); }
  window.addEventListener("languagechange", () => {
    apply(current);
    void invoke("get_ui_language", { simplified: systemLanguage() === "zh-CN" }).catch(() => {});
  });
}
