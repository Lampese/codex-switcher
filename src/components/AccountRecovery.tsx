import { t } from "../i18n";
import { useEffect, useState } from "react";
import { invokeBackend } from "../lib/platform";

interface RecoveryPreview {
  account_count: number;
  source: "backup" | "prefix";
  revision: string;
}

type Props = {
  onReload: (restored: boolean) => Promise<void>;
};

export function AccountRecovery({ onReload }: Props) {
  const [preview, setPreview] = useState<RecoveryPreview | null>();
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");

  useEffect(() => {
    let cancelled = false;
    invokeBackend<RecoveryPreview | null>("preview_account_recovery")
      .then((result) => { if (!cancelled) setPreview(result); })
      .catch((error) => { if (!cancelled) setFailure(String(error)); });
    return () => { cancelled = true; };
  }, []);

  async function restore() {
    if (!preview || busy) return;
    setBusy(true);
    try {
      await invokeBackend("restore_account_list", { revision: preview.revision });
      await onReload(true);
    } catch (error) {
      setFailure(error instanceof Error ? error.message : String(error));
      setBusy(false);
    }
  }

  const secondary = "rounded-lg border border-gray-300 px-3 py-2 dark:border-gray-600 disabled:opacity-50";
  return (
    <div className="mx-auto mt-5 max-w-md space-y-3 text-sm text-gray-700 dark:text-gray-300">
      {failure ? (
        <p role="alert">{failure}</p>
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
              {t("Replace the account list? The damaged file will be kept as a separate copy. Your current Codex login will stay unchanged. Some accounts may need to sign in again.")}
            </p>
          )}
        </>
      ) : preview === null ? (
        <p>{t("No usable local copy was found. Keep the original accounts.json private and restore a known good copy on the machine running Switcher, then reload.")}</p>
      ) : (
        <p role="status">{t("Checking for a recoverable account list…")}</p>
      )}
      <div className="flex justify-center gap-2">
        {confirming && !failure ? (
          <button className={secondary} disabled={busy} onClick={() => setConfirming(false)}>{t("Cancel")}</button>
        ) : (
          <button className={secondary} disabled={busy} onClick={() => void onReload(false)}>{t("Reload")}</button>
        )}
        {preview && !failure && (
          <button
            className="rounded-lg bg-gray-900 px-3 py-2 font-medium text-white dark:bg-gray-100 dark:text-gray-900 disabled:opacity-50"
            disabled={busy}
            onClick={() => confirming ? void restore() : setConfirming(true)}
          >
            {busy ? t("Restoring…") : confirming ? t("Confirm restore") : t("Recover accounts")}
          </button>
        )}
      </div>
    </div>
  );
}
