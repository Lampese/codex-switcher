import type { ProviderTab } from "../types";

/** Codex keeps its times under the plain keys. */
export type TimedProvider = Exclude<ProviderTab, "codex">;

export const AUTO_WARMUP_ALL_STORAGE_KEY = "codex-switcher-auto-warmup-all";
export const AUTO_WARMUP_ACCOUNTS_STORAGE_KEY = "codex-switcher-auto-warmup-accounts";
export const AUTO_WARMUP_LEDGER_STORAGE_KEY = "codex-switcher-auto-warmup-last-success";
export const AUTO_WARMUP_ALL_CHANGED_EVENT = "auto-warmup-all-changed";

export const TIMED_WARMUP_ENABLED_STORAGE_KEY = "codex-switcher-timed-warmup-enabled";
export const TIMED_WARMUP_TIMES_STORAGE_KEY = "codex-switcher-timed-warmup-times";
export const TIMED_WARMUP_LEDGER_STORAGE_KEY = "codex-switcher-timed-warmup-last-fire";

// Codex keeps the original keys, so existing settings survive the update.
function timedKey(key: string, provider?: TimedProvider): string {
  return provider ? `${key}-${provider}` : key;
}

export function readAutoWarmupAllEnabled(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return window.localStorage.getItem(AUTO_WARMUP_ALL_STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}

export function writeAutoWarmupAllEnabled(enabled: boolean): void {
  if (typeof window === "undefined") return;
  window.localStorage.setItem(AUTO_WARMUP_ALL_STORAGE_KEY, String(enabled));
}

/** Validate, normalize, dedupe and sort a list of "HH:MM" times. */
export function normalizeTimedWarmupTimes(times: readonly string[]): string[] {
  const valid = new Set<string>();
  for (const raw of times) {
    const match = /^(\d{1,2}):(\d{1,2})$/.exec(String(raw).trim());
    if (!match) continue;
    const hours = Number(match[1]);
    const minutes = Number(match[2]);
    if (hours < 0 || hours > 23 || minutes < 0 || minutes > 59) continue;
    valid.add(
      `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}`
    );
  }
  return Array.from(valid).sort();
}

export function readTimedWarmupEnabled(provider?: TimedProvider): boolean {
  if (typeof window === "undefined") return false;
  try {
    return (
      window.localStorage.getItem(timedKey(TIMED_WARMUP_ENABLED_STORAGE_KEY, provider)) === "true"
    );
  } catch {
    return false;
  }
}

export function writeTimedWarmupEnabled(enabled: boolean, provider?: TimedProvider): void {
  if (typeof window === "undefined") return;
  window.localStorage.setItem(timedKey(TIMED_WARMUP_ENABLED_STORAGE_KEY, provider), String(enabled));
}

export function readTimedWarmupTimes(provider?: TimedProvider): string[] {
  if (typeof window === "undefined") return [];
  try {
    const parsed = JSON.parse(
      window.localStorage.getItem(timedKey(TIMED_WARMUP_TIMES_STORAGE_KEY, provider)) ?? "[]"
    );
    return Array.isArray(parsed) ? normalizeTimedWarmupTimes(parsed) : [];
  } catch {
    return [];
  }
}

export function writeTimedWarmupTimes(
  times: readonly string[],
  provider?: TimedProvider
): void {
  if (typeof window === "undefined") return;
  window.localStorage.setItem(
    timedKey(TIMED_WARMUP_TIMES_STORAGE_KEY, provider),
    JSON.stringify(normalizeTimedWarmupTimes(times))
  );
}

export function getTimedWarmupLabel(
  enabled: boolean,
  times: readonly string[],
  running: boolean,
  now = new Date()
): string {
  if (running) return "Timed warming...";
  if (!enabled || times.length === 0) return "Timed: off";
  const current = formatTime(now);
  return `Timed: ${times.find((time) => time > current) ?? times[0]}`;
}

function formatTime(date: Date): string {
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

/**
 * True once per scheduled time and day, also when the clock is set back for
 * winter. A time missed while asleep is skipped, the same as for Codex.
 */
export function claimTimedWarmup(
  times: readonly string[],
  provider: TimedProvider,
  now = new Date(),
  storage: Pick<Storage, "getItem" | "setItem"> = window.localStorage
): boolean {
  const time = formatTime(now);
  if (!times.includes(time)) return false;
  const day = `${now.getFullYear()}-${now.getMonth()}-${now.getDate()}`;
  const key = timedKey(TIMED_WARMUP_LEDGER_STORAGE_KEY, provider);
  const lastDays = readLastDays(storage.getItem(key));
  if (lastDays[time] === day) return false;
  storage.setItem(key, JSON.stringify({ ...lastDays, [time]: day }));
  return true;
}

function readLastDays(stored: string | null): Record<string, unknown> {
  try {
    const parsed: unknown = JSON.parse(stored ?? "{}");
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}
