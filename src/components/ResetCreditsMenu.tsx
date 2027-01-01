import { useId, useLayoutEffect, useRef, useState } from "react";
import { Modal } from "./Modal";
import type { RedemptionReport } from "../hooks/useWarmupPolicy";
import { t } from "../i18n";
import type { AccountResetCredits } from "../types";
import { formatResetCreditDateTime, getResetCreditDetails } from "../lib/resetCredits";
import { useDisplayTimeZone } from "../lib/displayTimeZone";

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

function formatExpiryDetail(expiresAt: string | null, compact = false): string {
  const expiry = formatResetCreditDateTime(expiresAt, { compact });
  if (expiry === "No expiry" || expiry === "Expiry unavailable") return t(expiry);
  return t("Expires {0}", expiry);
}

export interface AutomaticReset {
  enabled: boolean;
  saving: boolean;
  last?: RedemptionReport;
  setEnabled: (enabled: boolean, onError: (message: string) => void) => void;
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
  accountName,
  automatic,
  resetCredits,
  unverified,
}: {
  accountName: string | null;
  automatic?: AutomaticReset;
  resetCredits: AccountResetCredits | null;
  unverified: boolean;
}) {
  const displayTimeZone = useDisplayTimeZone();
  const [isOpen, setIsOpen] = useState(false);
  const [error, setError] = useState("");
  const titleId = useId();
  const hintId = useId();
  const accountId = useId();
  const checkbox = useRef<HTMLInputElement>(null);
  const closeRequested = useRef(false);
  const saving = automatic?.saving;
  const close = () => {
    if (saving) closeRequested.current = true;
    else setIsOpen(false);
  };

  useLayoutEffect(() => {
    if (!isOpen || saving) return;
    // Restore focus after the checkbox was disabled. Honor Escape during the
    // write, but keep a failed change visible so it can be retried.
    if (closeRequested.current && !error) setIsOpen(false);
    else checkbox.current?.focus({ preventScroll: true });
    closeRequested.current = false;
  }, [isOpen, saving, error]);

  const { count, available, nextExpiry } = getResetCreditDetails(resetCredits);
  if (!automatic && !count) return null;

  const unknownDetails = Math.max(0, count - available.length);
  const countLabel = count === 1 ? t("1 reset") : t("{0} resets", count);
  const tone = getResetCreditsTone(nextExpiry);
  const setting = automatic?.enabled ? t("Auto-reset on") : t("Auto-reset off");

  return (
    <>
      <button
        type="button"
        aria-expanded={isOpen}
        aria-haspopup="dialog"
        onClick={event => {
          event.currentTarget.focus({ preventScroll: true });
          setError("");
          setIsOpen(true);
        }}
        className={`flex min-w-0 max-w-full items-center gap-1.5 rounded-lg px-2 py-1 text-xs transition-colors ${count
          ? `border hover:brightness-95 ${tone.container} ${tone.text}`
          : `hover:bg-gray-100 dark:hover:bg-gray-800 ${automatic?.enabled
            ? "text-emerald-700 dark:text-emerald-300" : "text-gray-500 dark:text-gray-400"}`}`}
        title={nextExpiry ? `${countLabel} · ${formatExpiryDetail(nextExpiry)}`
          : count ? countLabel : t("Automatic reset settings")}
      >
        {count > 0 && (
          <>
            <span className="shrink-0 font-medium">{countLabel}</span>
            {nextExpiry && (
              <span className={`truncate ${automatic?.enabled ? "hidden @min-[46rem]:inline" : ""}`}>
                · {formatExpiryDetail(nextExpiry, true)}
              </span>
            )}
          </>
        )}
        {(!count || automatic?.enabled) && (
          <span className="shrink-0">{count > 0 && "· "}{setting}</span>
        )}
        <svg className="h-3 w-3 shrink-0" viewBox="0 0 12 12" fill="none" aria-hidden="true">
          <path d="m4.5 3 3 3-3 3" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" strokeWidth="1.5" />
        </svg>
      </button>

      {isOpen && (
        <Modal labelledBy={titleId} describedBy={accountId} onCancel={close}>
          <div className="flex max-h-[calc(100dvh-2rem)] flex-col text-left text-sm">
            <div className="min-h-0 space-y-4 overflow-y-auto overscroll-contain p-5 sm:p-6 [@media(max-height:28rem)]:space-y-2 [@media(max-height:28rem)]:py-3">
              <div>
                <h2 id={titleId} className="text-lg font-semibold">{t("Reset credits")}</h2>
                <p id={accountId} className="truncate text-gray-500 dark:text-gray-400">{accountName || t("Account details hidden")}</p>
              </div>
              {automatic && (
                <div className="rounded-xl bg-gray-50 p-3 dark:bg-gray-800">
                  <label className="flex cursor-pointer items-start gap-2 font-medium">
                    <input
                      ref={checkbox}
                      type="checkbox"
                      aria-describedby={hintId}
                      className="mt-0.5 h-4 w-4 shrink-0 accent-emerald-600"
                      checked={automatic.enabled}
                      disabled={saving}
                      onChange={event => {
                        setError("");
                        automatic.setEnabled(event.target.checked, setError);
                      }}
                    />
                    {t("Use resets in the last minute before expiry")}
                  </label>
                  <p id={hintId} className="ml-6 mt-1 text-xs leading-relaxed text-gray-600 dark:text-gray-300">
                    {t("This spends a reset credit on this account even if quota remains. Keep the desktop app or Web server running.")}
                  </p>
                  {error && <p role="alert" className="mt-2 text-xs leading-relaxed text-red-600 dark:text-red-400">{error}</p>}
                  {automatic.last && (
                    <p role="status" className="mt-2 text-xs text-gray-600 dark:text-gray-300">
                      {formatResetCreditDateTime(new Date(automatic.last.at).toISOString())} · {resultLabel(automatic.last)}
                    </p>
                  )}
                </div>
              )}
              {unverified && (
                <p role="status" className="text-amber-700 dark:text-amber-300">
                  {t("Reset credits could not be checked. Your reset count may be out of date.")}
                </p>
              )}
              {resetCredits ? (
                <div>
                  <div className="flex items-center justify-between gap-2 font-medium">
                    <span>{t("Available resets")}</span>
                    <span>{count}</span>
                  </div>
                  {!available.length && nextExpiry && (
                    <p className="mt-2 text-gray-600 dark:text-gray-300">{formatExpiryDetail(nextExpiry)}</p>
                  )}
                  <ol className="divide-y divide-gray-100 dark:divide-gray-800">
                    {available.map((credit, index) => (
                      <li key={credit.id} className="flex items-start gap-2.5 py-2">
                        <span className={`flex h-5 min-w-5 shrink-0 items-center justify-center rounded-full px-1 text-xs font-medium ${getResetCreditsTone(credit.expires_at).badge}`}>
                          {index + 1}
                        </span>
                        <div className="min-w-0">
                          {credit.title?.trim() && <p className="truncate font-medium">{credit.title}</p>}
                          <p className="text-gray-600 dark:text-gray-300">{formatExpiryDetail(credit.expires_at)}</p>
                        </div>
                      </li>
                    ))}
                  </ol>
                  {unknownDetails > 0 && !(count === 1 && nextExpiry) && (
                    <p className="mt-2 text-xs text-gray-500 dark:text-gray-400">
                      {unknownDetails === 1
                        ? t("No expiry details for 1 credit.")
                        : t("No expiry details for {0} credits.", unknownDetails)}
                    </p>
                  )}
                </div>
              ) : !unverified && <p role="status">{t("Checking resets…")}</p>}
            </div>
            <div className="flex shrink-0 items-center justify-end gap-2 border-t border-gray-100 px-5 py-3 sm:px-6 dark:border-gray-800 [@media(max-height:28rem)]:py-2">
              {available.length > 0 && <p className="mr-auto text-xs text-gray-500 dark:text-gray-400">{displayTimeZone === "system" ? t("Times shown in your local time") : t("Times shown in {0}", displayTimeZone)}</p>}
              <button
                type="button"
                onClick={close}
                disabled={saving}
                className="shrink-0 rounded-lg bg-gray-900 px-4 py-2 font-medium text-white disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900"
              >
                {saving ? t("Working…") : t("Done")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </>
  );
}
