import { useSyncExternalStore } from "react";

/** "system" or an IANA time zone name such as "Asia/Seoul". */
export type DisplayTimeZone = string;
const key = "codex-switcher-time-zone";

export function isTimeZone(value: string): boolean {
  try {
    new Intl.DateTimeFormat(undefined, { timeZone: value });
    return true;
  } catch {
    return false;
  }
}

// A zone this runtime no longer knows falls back to the system zone.
function normalize(raw: unknown): DisplayTimeZone {
  return typeof raw === "string" && raw !== "system" && isTimeZone(raw) ? raw : "system";
}

function initial(): DisplayTimeZone {
  try {
    return normalize(localStorage.getItem(key));
  } catch {
    return "system";
  }
}

let current = initial();
const listeners = new Set<() => void>();
function notify(value: DisplayTimeZone) {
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

export function useDisplayTimeZone() {
  return useSyncExternalStore(subscribe, () => current);
}

export function setDisplayTimeZone(value: string) {
  const next = normalize(value);
  notify(next);
  try {
    localStorage.setItem(key, next);
  } catch {
    // A storage-disabled browser can still apply it for this tab.
  }
}

// For instants such as reset and expiry times. Saved schedule times are wall
// time on the host and must not pass through here.
export function timeZoneOptions(zone = current): Intl.DateTimeFormatOptions {
  return zone === "system" ? {} : { timeZone: zone };
}

// UTC first, then the zones this runtime supports. Older runtimes list UTC only.
export function timeZoneChoices(): string[] {
  const supported = (Intl as { supportedValuesOf?: (key: string) => string[] })
    .supportedValuesOf?.("timeZone") ?? [];
  return ["UTC", ...supported.filter((zone) => zone !== "UTC")];
}
