import { useSyncExternalStore } from "react";
import { timeZoneOptions } from "./displayTimeZone.ts";

export type ClockFormat = "system" | "h12" | "h23";
const key = "codex-switcher-clock-format";

function normalize(raw: unknown): ClockFormat {
  return raw === "h12" || raw === "h23" ? raw : "system";
}

function initial(): ClockFormat {
  try {
    return normalize(localStorage.getItem(key));
  } catch {
    return "system";
  }
}

let current = initial();
const listeners = new Set<() => void>();
function notify(value: ClockFormat) {
  if (value === current) return;
  current = value;
  for (const listener of listeners) listener();
}

if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === key || event.key === null) notify(normalize(event.newValue));
  });
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export function useClockFormat() {
  return useSyncExternalStore(subscribe, () => current);
}

export function setClockFormat(value: string) {
  const next = normalize(value);
  notify(next);
  try {
    localStorage.setItem(key, next);
  } catch {
    // A storage-disabled browser can still apply it for this tab.
  }
}

// Leave the locale and system clock defaults to Intl, independently of the UI language.
// h23 uses 00:00 at midnight even in locales where hour12: false selects h24.
export function clockOptions(format = current): Intl.DateTimeFormatOptions {
  return {
    hour: format === "h23" ? "2-digit" : "numeric",
    minute: "2-digit",
    ...(format === "system" ? {} : { hourCycle: format }),
  };
}

export function formatClock(date: Date): string {
  return new Intl.DateTimeFormat(undefined, { ...clockOptions(), ...timeZoneOptions() }).format(date);
}

// A saved HH:mm is wall time on the host. Change its notation without
// converting time zones or normalizing a missing hour during a DST change.
export function formatScheduleTime(time: string, format = current): string {
  if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(time)) return time;
  const [hours, minutes] = time.split(":").map(Number);
  const value = Date.UTC(2000, 0, 1, hours, minutes);
  return new Intl.DateTimeFormat(undefined, { ...clockOptions(format), timeZone: "UTC" }).format(value);
}
