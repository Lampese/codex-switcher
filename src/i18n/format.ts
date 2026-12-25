import type { Language } from "./locale";

type TimeUnit = "second" | "minute" | "hour" | "day";
const units = new Map<string, Intl.NumberFormat>();

export function shortUnit(value: number, unit: TimeUnit, locale: Language): string {
  const key = `${locale}:${unit}`;
  let formatter = units.get(key);
  if (!formatter) {
    formatter = new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: locale === "en" ? "narrow" : "short" });
    units.set(key, formatter);
  }
  return formatter.format(value);
}

export function shortCountdown(seconds: number, locale: Language): string {
  const total = Math.max(0, Math.floor(seconds));
  if (total < 60) return shortUnit(total, "second", locale);
  if (total < 3600) return shortUnit(Math.floor(total / 60), "minute", locale);
  if (total < 86400) {
    return `${shortUnit(Math.floor(total / 3600), "hour", locale)} ${shortUnit(Math.floor(total % 3600 / 60), "minute", locale)}`;
  }
  return `${shortUnit(Math.floor(total / 86400), "day", locale)} ${shortUnit(Math.floor(total % 86400 / 3600), "hour", locale)}`;
}

// Replace placeholders in the message only, never inside account names or diagnostics.
export function formatMessage(message: string, values: readonly (string | number)[]): string {
  if (!values.length) return message;
  return message.replace(/\{(\d+)\}/g, (match, index) => String(values[Number(index)] ?? match));
}
