export const languages = [
  ["en", "English"],
  ["zh-CN", "简体中文"],
] as const;

export type Language = typeof languages[number][0];
export type Preference = "system" | Language;

export function preference(raw: unknown): Preference {
  return raw === "system" || raw === "zh-CN" ? raw : "en";
}

export function resolve(value: Preference, locale: string) {
  if (value !== "system") return value;
  try {
    const tag = new Intl.Locale(locale.replace(/_/g, "-"));
    return tag.language === "zh" && tag.maximize().script === "Hans" ? "zh-CN" : "en";
  } catch {
    return "en";
  }
}

// Display writing systems without changing stored preferences or formatting locales.
export function languageNameTag(code: Language): string {
  if (code === "zh-CN") return "zh-Hans";
  return code;
}
