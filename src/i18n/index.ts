import { useSyncExternalStore } from "react";
import { createLanguages, type Catalog, type Preference } from "./locale.ts";
import { createPreferenceWriter } from "./preferenceWriter.ts";
import { formatMessage } from "./format.ts";

// Vite expands the glob for both windows. Plain Node consumers use the source strings.
const files = import.meta.env
  ? import.meta.glob<Catalog>("./*.json", { eager: true, import: "default" })
  : {};
const { languages, languageNameTag, preference, resolve, catalog } = createLanguages(files);
export { languages };

const systemLanguage = () => resolve("system", navigator.language);
const desktop = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const key = "switcher.browser.language";
const subscribers = new Set<() => void>();
let current: Preference = "en";
let locale = "en";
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
  return formatMessage(source, values, catalog(locale));
}

function subscribe(notify: () => void) {
  subscribers.add(notify);
  return () => { subscribers.delete(notify); };
}

export function useLanguage() {
  useSyncExternalStore(subscribe, () => snapshot);
  return current;
}

const displayNames = new Map<string, Intl.DisplayNames>();

export function languageOptionName(code: string, nativeName: string) {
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
    await invoke("set_ui_language", { preference: next, systemLanguage: systemLanguage() });
  } else {
    try {
      localStorage.setItem(key, next);
    } catch {
      // Keep the choice for this session when storage is blocked.
    }
  }
});

export const setLanguage = (next: Preference) => writer.set(preference(next));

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
    const saved = await invoke<string>("get_ui_language", { systemLanguage: systemLanguage() });
    if (!notified) writer.receive(preference(saved));
  } catch {
    if (!notified) writer.receive("en");
  }
  window.addEventListener("languagechange", () => {
    apply(current);
    void invoke("get_ui_language", { systemLanguage: systemLanguage() }).catch(() => {});
  });
}
