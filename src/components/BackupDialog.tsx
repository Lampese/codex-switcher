import { useLayoutEffect, useRef, useState, type FormEvent } from "react";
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

  const dialog = useRef<HTMLDialogElement>(null);
  const password = useRef<HTMLInputElement>(null);
  const confirm = useRef<HTMLInputElement>(null);
  const alert = useRef<HTMLParagraphElement>(null);

  useLayoutEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  useLayoutEffect(() => {
    if (!error || busy) return;
    const field = password.current?.value.trim() && confirm.current
      ? confirm.current
      : password.current;
    field?.focus();
    field?.select();
    alert.current?.scrollIntoView({ block: "nearest" });
  }, [busy, error]);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const passphrase = String(fields.get("passphrase"));
    if (exporting && !passphrase.trim()) return setError("A backup passphrase is required.");
    if (exporting && passphrase !== fields.get("confirm")) return setError("Passphrases do not match.");
    form.reset();
    setBusy(true);
    setError("");
    try {
      await onSubmit(passphrase);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  }

  const input = "mt-1 w-full rounded-lg border border-gray-300 bg-transparent px-3 py-2 dark:border-gray-600 [@media(max-height:28rem)]:py-1.5";
  return (
    <dialog
      ref={dialog}
      aria-labelledby="backup-title"
      aria-describedby="backup-hint"
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onClose();
      }}
      className="m-auto w-[calc(100%-2rem)] max-w-md overflow-hidden rounded-2xl bg-white text-sm text-gray-900 shadow-xl backdrop:bg-black/45 dark:bg-gray-900 dark:text-gray-100"
    >
      <form
        className="flex max-h-[calc(100dvh-2rem)] flex-col"
        autoComplete="off"
        onInput={() => setError("")}
        onSubmit={submit}
        method="post"
      >
        <div className="min-h-0 space-y-4 overflow-y-auto overscroll-contain p-5 sm:p-6 [@media(max-height:28rem)]:space-y-1.5 [@media(max-height:28rem)]:py-2.5">
          <h2 className="text-lg font-semibold [@media(max-height:28rem)]:text-base" id="backup-title">
            {exporting ? "Encrypt full backup" : "Open encrypted backup"}
          </h2>
          <p id="backup-hint" className="text-gray-600 dark:text-gray-400">
            {exporting ? "Save this passphrase somewhere safe. You’ll need it to restore the backup."
              : "Enter the passphrase used for export. Leave it blank for legacy v1 backups."}
          </p>
          <label className="block">Backup passphrase
            <input type="password" autoComplete="off" name="passphrase" ref={password} required={exporting} disabled={busy} className={input}/>
          </label>
          {exporting && <label className="block">Confirm passphrase
            <input type="password" autoComplete="off" name="confirm" ref={confirm} required disabled={busy} className={input}/>
          </label>}
          {error && <p ref={alert} role="alert" className="[overflow-wrap:anywhere] text-red-600 dark:text-red-400">{error}</p>}
        </div>
        <div className="flex shrink-0 justify-end gap-2 border-t border-gray-100 px-5 py-3 sm:px-6 dark:border-gray-800 [@media(max-height:28rem)]:py-2">
          <button type="button" onClick={onClose} disabled={busy} className="rounded-lg px-4 py-2 hover:bg-gray-100 dark:hover:bg-gray-800">Cancel</button>
          <button type="submit" disabled={busy} className="rounded-lg bg-gray-900 px-4 py-2 text-white disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900">
            {busy ? "Working…" : exporting ? "Export" : "Import"}
          </button>
        </div>
      </form>
    </dialog>
  );
}
