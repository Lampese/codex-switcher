import type { UsageInfo } from "../types";

export type AutoWarmupWindowKind = "session" | "weekly";

function isPresent<T>(value: T | null | undefined): value is T {
  return value !== null && value !== undefined;
}

function hasPrimaryWindow(usage: UsageInfo): boolean {
  return (
    isPresent(usage.primary_used_percent) ||
    isPresent(usage.primary_window_minutes) ||
    isPresent(usage.primary_resets_at)
  );
}

function hasSecondaryWindow(usage: UsageInfo): boolean {
  return (
    isPresent(usage.secondary_used_percent) ||
    isPresent(usage.secondary_window_minutes) ||
    isPresent(usage.secondary_resets_at)
  );
}

export function getAutoWarmupWindowKind(
  usage: UsageInfo | undefined
): AutoWarmupWindowKind | null {
  if (!usage || usage.error) return null;
  if (hasPrimaryWindow(usage)) return "session";
  if (hasSecondaryWindow(usage)) return "weekly";
  return null;
}
