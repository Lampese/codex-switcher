import { t } from "../i18n";
import { useState, type FormEvent } from "react";
import type { FileSource } from "../lib/platform";

export type BackupAction = { mode: "export" } | { mode: "import"; source: FileSource };

type Props = {
  action: BackupAction;
  onSubmit: (passphrase: string) => Promise<void>;
  onClose: () => void;
};

export function BackupDialog({ action, onSubmit, onClose }: Props) {
  const exporting = action.mode === "export";
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const passphrase = String(fields.get("passphrase"));
    if (exporting && !passphrase.trim()) return setError(t("A backup passphrase is required."));
    if (exporting && passphrase !== fields.get("confirm")) return setError(t("Passphrases do not match."));
    form.reset();
    setBusy(true);
    setError("");
    try {
      await onSubmit(passphrase);
      onClose();
    } catch (err) {
      setError(t(err instanceof Error ? err.message : String(err)));
      setBusy(false);
    }
  }

  const input = "mt-1.5 w-full rounded-lg border border-gray-300 bg-transparent px-3 py-2 dark:border-gray-600";
  return (
    <div className="fixed inset-0 z-50 grid place-items-center bg-black/45 p-4">
      <form role="dialog" aria-modal="true" aria-labelledby="backup-title" autoComplete="off"
        className="w-full max-w-md space-y-4 rounded-2xl bg-white p-6 text-sm shadow-xl dark:bg-gray-900"
        onKeyDown={(event) => { if (!busy && event.key === "Escape") onClose(); }}
        onSubmit={submit} method="post">
        <h2 className="text-lg font-semibold" id="backup-title">
          {exporting ? t("Encrypt full backup") : t("Open encrypted backup")}
        </h2>
        <p className="text-gray-600 dark:text-gray-400">
          {exporting ? t("Save this passphrase somewhere safe. You’ll need it to restore the backup.")
            : t("Enter the passphrase used for export. Leave it blank for legacy v1 backups.")}
        </p>
        <label className="block">{t("Backup passphrase")}
          <input type="password" autoComplete="off" name="passphrase" autoFocus required={exporting} disabled={busy} className={input}/>
        </label>
        {exporting && <label className="block">{t("Confirm passphrase")}
          <input type="password" autoComplete="off" name="confirm" required disabled={busy} className={input}/>
        </label>}
        {error && <p role="alert" className="break-words text-red-600 dark:text-red-400">{error}</p>}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={onClose} disabled={busy} className="rounded-lg px-4 py-2 hover:bg-gray-100 dark:hover:bg-gray-800">{t("Cancel")}</button>
          <button type="submit" disabled={busy} className="rounded-lg bg-gray-900 px-4 py-2 text-white disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900">
            {busy ? t("Working…") : exporting ? t("Export") : t("Import")}
          </button>
        </div>
      </form>
    </div>
  );
}
