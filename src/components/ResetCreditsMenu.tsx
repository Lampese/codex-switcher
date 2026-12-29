import { useEffect, useId, useRef, useState } from "react";
import type { RedemptionReport } from "../hooks/useWarmupPolicy";
import { t } from "../i18n";
import type { AccountResetCredits } from "../types";
import { formatResetCreditDateTime, getAvailableResetCredits, getResetCreditsDisplayCount } from "../lib/resetCredits";

function getResetCreditsTone(expiresAt: string | null): {
  container: string;
  badge: string;
  text: string;
} {
  const fallback = {
    container: "border-sky-200 bg-sky-50/70 dark:border-sky-800 dark:bg-sky-950/30",
    badge: "border-sky-200 bg-sky-100 text-sky-700 dark:border-sky-700 dark:bg-sky-900/50 dark:text-sky-300",
    text: "text-sky-700/80 dark:text-sky-300/80",
  };

  if (!expiresAt) return fallback;

  const expiry = new Date(expiresAt);
  if (Number.isNaN(expiry.getTime())) return fallback;

  const remainingMs = expiry.getTime() - Date.now();
  const dayMs = 24 * 60 * 60 * 1000;

  if (remainingMs <= 3 * dayMs) {
    return {
      container: "border-red-200 bg-red-50/70 dark:border-red-800 dark:bg-red-950/30",
      badge: "border-red-200 bg-red-100 text-red-700 dark:border-red-700 dark:bg-red-900/50 dark:text-red-300",
      text: "text-red-700/80 dark:text-red-300/80",
    };
  }

  if (remainingMs <= 10 * dayMs) {
    return {
      container: "border-amber-200 bg-amber-50/70 dark:border-amber-800 dark:bg-amber-950/30",
      badge: "border-amber-200 bg-amber-100 text-amber-700 dark:border-amber-700 dark:bg-amber-900/50 dark:text-amber-300",
      text: "text-amber-700/80 dark:text-amber-300/80",
    };
  }

  return fallback;
}

function formatExpiryDetail(expiresAt: string | null): string {
  const expiry = formatResetCreditDateTime(expiresAt);
  if (expiry === "No expiry" || expiry === "Expiry unavailable") return t(expiry);
  return t("Expires {0}", expiry);
}

export interface AutomaticReset {
  enabled: boolean;
  saving: boolean;
  last?: RedemptionReport;
  setEnabled: (enabled: boolean) => void;
}

function resultLabel(result: RedemptionReport) {
  switch (result.outcome) {
    case "reset": return t("Limits reset");
    case "nothing_to_reset": return t("Nothing to reset");
    case "already_redeemed": return t("Already redeemed");
    case "no_credit": return t("Credit unavailable");
    default: return t("Reset unconfirmed. Check your account before trying manually.");
  }
}

export function ResetCreditsMenu({
  automatic,
  compact,
  resetCredits,
}: {
  automatic?: AutomaticReset;
  compact: boolean;
  resetCredits: AccountResetCredits | null;
}) {
  const [isOpen, setIsOpen] = useState(false);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const popupId = useId();
  const availableCredits = getAvailableResetCredits(resetCredits);
  const count = getResetCreditsDisplayCount(resetCredits);
  const unknownDetails = Math.max(0, count - availableCredits.length);
  const countLabel = count === 1 ? t("1 reset") : t("{0} resets", count);
  const nextExpiresAt = availableCredits[0]?.expires_at ?? resetCredits?.next_expires_at ?? null;
  const nextExpiry = formatResetCreditDateTime(nextExpiresAt, { compact });
  const nextExpiryLabel =
    nextExpiry === "No expiry"
      ? t("expiry unknown")
      : nextExpiry === "Expiry unavailable"
        ? t("expiry unavailable")
        : t("closest {0}", nextExpiry);
  const tone = getResetCreditsTone(nextExpiresAt);

  useEffect(() => {
    if (!isOpen) return;

    const handlePointerDown = (event: MouseEvent) => {
      if (!wrapperRef.current?.contains(event.target as Node)) {
        setIsOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setIsOpen(false);
      buttonRef.current?.focus();
    };

    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [isOpen]);

  if (!automatic && !count) return null;
  const setting = automatic?.enabled ? t("Auto-reset on") : t("Auto-reset off");

  return (
    <div ref={wrapperRef} className="relative min-w-0 max-w-full">
      <button
        ref={buttonRef}
        type="button"
        aria-expanded={isOpen}
        aria-controls={popupId}
        aria-haspopup="dialog"
        onClick={() => setIsOpen((open) => !open)}
        className={
          count === 0
            ? `flex items-center gap-1 rounded-md px-1.5 py-1 text-xs hover:underline ${automatic?.enabled
                ? "text-emerald-700 dark:text-emerald-300"
                : "text-gray-500 dark:text-gray-400"}`
            : compact
            ? `flex min-w-0 max-w-full items-center gap-1.5 rounded-full border px-2 py-1 text-[11px] leading-none transition-colors hover:brightness-95 focus:outline-none focus:ring-2 focus:ring-sky-400/60 ${tone.container} ${tone.text}`
            : `flex max-w-full items-center gap-2 rounded-lg border px-2 py-1.5 text-xs transition-colors hover:brightness-95 focus:outline-none focus:ring-2 focus:ring-sky-400/60 ${tone.container}`
        }
        title={count ? t("{0} · {1} · Click for expiry details", countLabel, nextExpiryLabel) : t("Automatic reset settings")}
      >
        {count > 0 ? (
          <>
            <span
              className={
                compact
                  ? "shrink-0 whitespace-nowrap font-semibold"
                  : `whitespace-nowrap rounded-full border px-2.5 py-0.5 font-medium ${tone.badge}`
              }
            >
              {countLabel}
            </span>
            <span className={`truncate ${compact ? "" : tone.text}`}>
              · {nextExpiryLabel}
            </span>
            {automatic?.enabled && <span className="shrink-0">{setting}</span>}
          </>
        ) : setting}
        <svg
          className={`h-3 w-3 shrink-0 transition-transform ${isOpen ? "rotate-180" : ""}`}
          viewBox="0 0 12 12"
          fill="none"
          aria-hidden="true"
        >
          <path
            d="m3 4.5 3 3 3-3"
            stroke="currentColor"
            strokeLinecap="round"
            strokeLinejoin="round"
            strokeWidth="1.5"
          />
        </svg>
      </button>

      {isOpen && (
        <div
          id={popupId}
          role="dialog"
          aria-label={t("Reset credit expiry details")}
          className="absolute right-0 top-full z-30 mt-2 w-80 max-w-[calc(100vw-3rem)] overflow-hidden rounded-xl border border-gray-200 bg-white text-left shadow-xl dark:border-gray-700 dark:bg-gray-900"
        >
          {automatic && (
            <div className="border-b border-gray-100 p-3 text-xs dark:border-gray-800">
              <label className="flex cursor-pointer items-start gap-2 text-gray-900 dark:text-gray-100">
                <input
                  type="checkbox"
                  className="mt-0.5 h-4 w-4 shrink-0 accent-emerald-600"
                  checked={automatic.enabled}
                  disabled={automatic.saving}
                  onChange={event => automatic.setEnabled(event.target.checked)}
                />
                <span>
                  <span className="font-medium">{t("Use resets in the last minute before expiry")}</span>
                  <span className="mt-1 block leading-relaxed text-gray-500 dark:text-gray-400">
                    {t("This spends a reset credit on this account even if quota remains. Keep the desktop app or Web server running.")}
                  </span>
                </span>
              </label>
              {automatic.last && (
                <p role="status" className="mt-2 text-gray-600 dark:text-gray-300">
                  {formatResetCreditDateTime(new Date(automatic.last.at).toISOString())} · {resultLabel(automatic.last)}
                </p>
              )}
            </div>
          )}
          {resetCredits && (
            <div className="flex items-center justify-between border-b border-gray-100 px-3 py-2.5 dark:border-gray-800">
              <span className="text-xs font-semibold text-gray-900 dark:text-gray-100">
                {t("Available resets")}
              </span>
              <span className="text-[11px] text-gray-500 dark:text-gray-400">
                {count}
              </span>
            </div>
          )}
          {availableCredits.length > 0 && (
            <div className="max-h-64 overflow-y-auto py-1">
              {availableCredits.map((credit, index) => (
                <div
                  key={credit.id}
                  className="flex items-start gap-2.5 px-3 py-2.5 text-xs"
                >
                  <span className={`flex h-5 w-5 shrink-0 items-center justify-center rounded-full font-semibold ${tone.badge}`}>
                    {index + 1}
                  </span>
                  <div className="min-w-0">
                    <div className="truncate font-medium text-gray-800 dark:text-gray-200">
                      {credit.title?.trim() || t("Reset {0}", index + 1)}
                    </div>
                    <div className="mt-0.5 text-[11px] text-gray-500 dark:text-gray-400">
                      {formatExpiryDetail(credit.expires_at)}
                    </div>
                  </div>
                </div>
              ))}
            </div>
          )}
          {unknownDetails > 0 && (
            <div className="px-3 py-2 text-xs text-gray-500 dark:text-gray-400">
              {unknownDetails} {unknownDetails === 1 ? t("reset has") : t("resets have")} {t("no individual expiry details from OpenAI.")}
            </div>
          )}
          <div className="border-t border-gray-100 px-3 py-2 text-[10px] text-gray-400 dark:border-gray-800 dark:text-gray-500">
            {t("Times shown in your local time")}
          </div>
        </div>
      )}
    </div>
  );
}
