import { t } from "../i18n/index.ts";
import type { UsageInfo } from "../types";

export interface ShownWindow {
  label: string;
  used: number;
  resetAt: number | null;
  isLongWindow: boolean;
}

export function shownWindows(usage: UsageInfo | undefined): ShownWindow[] {
  if (!usage || usage.error) return [];
  const result: ShownWindow[] = [];
  const add = (used: number | null, minutes: number | null, resetAt: number | null, weekly: boolean) => {
    if (used == null || !Number.isFinite(used)) return;
    const duration = minutes ?? (weekly ? 7 * 1440 : 300);
    const label = duration === 300 ? t("Session")
      : duration === 7 * 1440 ? t("Weekly")
      : duration >= 28 * 1440 && duration <= 31 * 1440 ? t("Monthly")
      : duration >= 1440 ? t("{0}d", Math.ceil(duration / 1440)) : t("{0}h", Math.ceil(duration / 60));
    result.push({ label, used, resetAt, isLongWindow: duration >= 1440 });
  };
  add(usage.primary_used_percent, usage.primary_window_minutes, usage.primary_resets_at, false);
  add(usage.secondary_used_percent, usage.secondary_window_minutes, usage.secondary_resets_at, true);

  for (const window of usage.windows ?? []) {
    if (!Number.isFinite(window.used_percent)) continue;
    const monthly = window.id.toLowerCase() === "monthly" || window.label.toLowerCase() === "monthly";
    const label = monthly ? t("Monthly") : t(window.label);
    if (window.id === "five_hour" && usage.primary_used_percent != null) continue;
    if (window.id === "seven_day" && usage.secondary_used_percent != null) continue;
    if (monthly) {
      const slot = result.find(item => item.label === label && item.used === window.used_percent);
      if (slot) {
        slot.resetAt ??= window.resets_at;
        continue;
      }
    }
    result.push({
      label, used: window.used_percent, resetAt: window.resets_at,
      isLongWindow: monthly || (window.window_minutes ?? 0) >= 1440,
    });
  }
  return result;
}
