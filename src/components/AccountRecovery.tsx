import { t } from "../i18n";
import { useEffect, useState } from "react";
import { invokeBackend } from "../lib/platform";

interface RecoveryPreview {
  account_count: number;
  source: "backup" | "prefix";
  revision: string;
}

type Props = {
  error: string;
  onReload: (restored: boolean) => Promise<void>;
};

export function AccountRecovery({ error, onReload }: Props) {
  const [preview, setPreview] = useState<RecoveryPreview | null>();
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");
  const [attempt, setAttempt] = useState(0);

  // Only storage::read_accounts reports this error. Transport and permission
  // failures must not suggest replacing an otherwise healthy account list.
  const damaged = error.startsWith("Failed to parse accounts file:");

  useEffect(() => {
    if (!damaged) return;
    let cancelled = false;
    invokeBackend<RecoveryPreview | null>("preview_account_recovery")
      .then((result) => { if (!cancelled) setPreview(result); })
      .catch((err) => { if (!cancelled) setFailure(String(err)); });
    return () => { cancelled = true; };
  }, [damaged, error, attempt]);

  async function reload() {
    setFailure("");
    setPreview(undefined);
    setConfirming(false);
    await onReload(false);
    setAttempt((value) => value + 1);
  }

  async function restore() {
    if (!preview || busy) return;
    setBusy(true);
    try {
      await invokeBackend("restore_account_list", { revision: preview.revision });
      await onReload(true);
    } catch (err) {
      setFailure(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  const secondary = "rounded-lg border border-gray-300 px-3 py-2 hover:bg-gray-50 dark:border-gray-600 dark:hover:bg-gray-800 disabled:opacity-50";
  return (
    <section
      aria-labelledby="account-recovery-title"
      className="mx-auto my-6 max-w-md space-y-3 rounded-2xl border border-gray-200 bg-white p-4 text-left text-sm text-gray-700 sm:my-12 sm:p-5 dark:border-gray-700 dark:bg-gray-900 dark:text-gray-300"
    >
      <h2 id="account-recovery-title" className="text-base font-semibold text-gray-900 dark:text-gray-100">
        {confirming && !failure ? t("Restore this account list?") : t("Couldn’t load accounts")}
      </h2>
      {failure ? (
        <p role="alert" className="text-red-600 dark:text-red-300 [overflow-wrap:anywhere]">{t(failure)}</p>
      ) : !damaged ? (
        <p>{t("Try reloading. If the problem continues, check the error details.")}</p>
      ) : preview ? (
        <>
          <p>
            {preview.source === "backup"
              ? t("A local backup is available.")
              : t("A complete account list was found before the damaged trailing data.")}
            {" "}{preview.account_count === 1 ? t("It contains one account.") : t("It contains {0} accounts.", preview.account_count)}
          </p>
          {confirming && (
            <p role="alert">
              {t("The damaged file will be kept as a separate copy. Your current Codex login will stay unchanged. Some accounts may need to sign in again.")}
            </p>
          )}
        </>
      ) : preview === null ? (
        <p>{t("No usable local copy was found. Keep the original accounts.json private and restore a known good copy on the machine running Switcher, then reload.")}</p>
      ) : (
        <p role="status">{t("Checking for a recoverable account list…")}</p>
      )}
      <details className="text-xs text-gray-500 dark:text-gray-400">
        <summary className="cursor-pointer py-1">{t("Error details")}</summary>
        <p className="mt-1 select-text [overflow-wrap:anywhere]">{error}</p>
      </details>
      <div className="flex flex-wrap justify-end gap-2 pt-1">
        {confirming && !failure ? (
          <button className={secondary} disabled={busy} onClick={() => setConfirming(false)}>{t("Cancel")}</button>
        ) : (
          <button className={secondary} disabled={busy} onClick={() => void reload()}>{t("Reload")}</button>
        )}
        {damaged && preview && !failure && (
          <button
            className="rounded-lg bg-gray-900 px-3 py-2 font-medium text-white hover:bg-gray-800 dark:bg-gray-100 dark:text-gray-900 dark:hover:bg-gray-200 disabled:opacity-50"
            disabled={busy}
            onClick={() => confirming ? void restore() : setConfirming(true)}
          >
            {busy ? t("Restoring…") : confirming ? t("Confirm restore") : t("Recover accounts")}
          </button>
        )}
      </div>
    </section>
  );
}
