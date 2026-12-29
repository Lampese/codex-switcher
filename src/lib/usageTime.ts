import { t } from "../i18n/index.ts";

function remainingTime(seconds: number): string {
  if (seconds < 60) return t("{0}s", seconds);
  if (seconds < 3600) return t("{0}m", Math.floor(seconds / 60));
  if (seconds < 86_400) {
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor((seconds % 3600) / 60);
    return minutes ? t("{0}h {1}m", hours, minutes) : t("{0}h", hours);
  }
  const days = Math.floor(seconds / 86_400);
  const hours = Math.floor((seconds % 86_400) / 3600);
  return hours ? t("{0}d {1}h", days, hours) : t("{0}d", days);
}

// Choose the caption before translating so neither view compares localized text.
export function resetCountdown(
  resetAt: number | null | undefined,
  now = Math.floor(Date.now() / 1000),
): string | null {
  if (!resetAt) return null;
  const diff = resetAt - now;
  return diff <= 0 ? t("Resets now") : t("Resets in {0}", remainingTime(diff));
}
