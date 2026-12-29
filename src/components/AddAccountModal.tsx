import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import {
  describeFileSource,
  isTauriRuntime,
  openExternalUrl,
  pickAuthJsonFiles,
  type FileSource,
} from "../lib/platform";

import { Modal } from "./Modal";
import type { AccountInfo, OAuthLoginInfo } from "../types";
import type { Addition, ImportReport, Replacement } from "../lib/accountImport";

interface AddAccountModalProps {
  reloginAccount?: AccountInfo | null;
  masked?: boolean;
  savedAccounts: readonly AccountInfo[];
  isOpen: boolean;
  retrySwitch?: boolean;
  onClose: (savedId?: string) => void;
  onImportFiles: (sources: FileSource[], name: string) => Promise<Addition | ImportReport>;
  onFinishReplacement: (id: string, confirm: boolean) => Promise<void>;
  onStartOAuth: (name: string, reauthAccountId?: string) => Promise<OAuthLoginInfo>;
  onCompleteOAuth: () => Promise<Addition>;
  onCancelOAuth: () => Promise<void>;
}

type Tab = "oauth" | "import";

export function AddAccountModal({
  isOpen,
  reloginAccount,
  masked = false,
  savedAccounts,
  retrySwitch = false,
  onClose,
  onImportFiles,
  onFinishReplacement,
  onStartOAuth,
  onCompleteOAuth,
  onCancelOAuth,
}: AddAccountModalProps) {
  const [activeTab, setActiveTab] = useState<Tab>("oauth");
  const [name, setName] = useState(reloginAccount?.name ?? "");
  const [files, setFiles] = useState<FileSource[]>([]);
  const [replacement, setReplacement] = useState<Replacement | null>(null);
  const [report, setReport] = useState<ImportReport | null>(null);
  const batch = activeTab === "import" && files.length > 1;
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const importing = activeTab === "import" && loading;
  const alert = useRef<HTMLDivElement>(null);
  const [login, setLogin] = useState<OAuthLoginInfo | null>(null);
  const link = useRef<HTMLInputElement>(null);
  const openButton = useRef<HTMLButtonElement>(null);
  const [copied, setCopied] = useState<boolean>(false);
  const tauriRuntime = isTauriRuntime();
  const requestId = useRef(0);
  const oauthActive = useRef(false);
  useEffect(() => () => { requestId.current += 1; }, []);

  useEffect(() => {
    if (login) openButton.current?.focus();
  }, [login]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 2000);
    return () => window.clearTimeout(timer);
  }, [copied]);

  useEffect(() => {
    if (error && !loading) alert.current?.scrollIntoView({ block: "nearest" });
  }, [error, loading]);

  const copyLink = async () => {
    if (!login) return;
    setError(null);
    try {
      await navigator.clipboard.writeText(login.auth_url);
      setCopied(true);
    } catch {
      link.current?.select();
      setError(t("Clipboard unavailable. Copy the link manually."));
    }
  };

  const openLink = async () => {
    if (!login) return;
    setError(null);
    try {
      await openExternalUrl(login.auth_url);
    } catch {
      setError(t("Couldn’t open the browser. Copy the link and open it manually."));
    }
  };

  const resetForm = () => {
    setName("");
    setFiles([]);
    setReport(null);
    setReplacement(null);
    setError(null);
    setLoading(false);
    setLogin(null);
    setCopied(false);
  };

  // Never wait here: a stalled request must not keep the dialog open.
  const handleClose = () => {
    requestId.current += 1;
    if (oauthActive.current) void onCancelOAuth();
    if (replacement) void onFinishReplacement(replacement.confirmation_id, false).catch(() => {});
    oauthActive.current = false;
    resetForm();
    onClose();
  };

  const handleAddition = (result: Addition | ImportReport, request: number) => {
    if (request !== requestId.current) {
      if ("confirmation_id" in result) void onFinishReplacement(result.confirmation_id, false).catch(() => {});
      return;
    }
    oauthActive.current = false;
    resetForm();
    if ("confirmation_id" in result) setReplacement(result);
    else if ("added" in result) setReport(result);
    else onClose(result.id);
  };

  const handleReplace = async () => {
    if (!replacement || loading) return;
    setLoading(true);
    try {
      await onFinishReplacement(replacement.confirmation_id, true);
      onClose();
    } catch (err) {
      setError(t(err instanceof Error ? err.message : String(err)));
      setReplacement(null);
      setLoading(false);
    }
  };

  const handleOAuthLogin = async () => {
    const currentRequest = ++requestId.current;
    try {
      setLoading(true);
      setError(null);
      oauthActive.current = true;
      const info = await onStartOAuth(name.trim(), reloginAccount?.id);
      if (currentRequest !== requestId.current) return;
      setLogin(info);
      setLoading(false);
      handleAddition(await onCompleteOAuth(), currentRequest);
    } catch (err) {
      if (currentRequest !== requestId.current) return;
      setError(t(err instanceof Error ? err.message : String(err)));
      oauthActive.current = false;
      setLoading(false);
      setLogin(null);
      setCopied(false);
    }
  };

  const handleSelectFile = async () => {
    const request = ++requestId.current;
    try {
      const selected = await pickAuthJsonFiles();
      if (request === requestId.current && selected.length) {
        setFiles(selected);
        setError(null);
      }
    } catch {
      if (request === requestId.current) setError(t("Could not open the file picker."));
    }
  };

  const handleImportFile = async () => {
    if (loading) return;
    if (!files.length) {
      setError(t("Please select an auth.json file"));
      return;
    }

    const currentRequest = ++requestId.current;
    try {
      setLoading(true);
      setError(null);
      handleAddition(await onImportFiles(files, name.trim()), currentRequest);
    } catch (err) {
      if (currentRequest !== requestId.current) return;
      setError(t(err instanceof Error ? err.message : String(err)));
      setLoading(false);
    }
  };

  if (!isOpen) return null;

  if (replacement || report) {
    const saved = replacement && savedAccounts.find(account => account.id === replacement.account_id);
    return (
      <Modal key="result" labelledBy="import-title" onCancel={loading ? undefined : handleClose}>
        <div className="flex max-h-[calc(100dvh-2rem)] flex-col text-sm">
          <div className="min-h-0 space-y-3 overflow-y-auto overscroll-contain p-5 [overflow-wrap:anywhere]">
            <h2 id="import-title" className="text-lg font-semibold">
              {replacement ? t("Replace saved login?") : t("Import results")}
            </h2>
            {replacement && (
              <>
                {saved && !saved.is_masked && <p className="font-medium"><bdi>{saved.name}</bdi></p>}
                <p className="text-gray-600 dark:text-gray-300">
                  {t("The user and workspace match the saved account with this name. Replacing the login keeps the account name and settings.")}
                </p>
              </>
            )}
            {report && (
              <>
                <dl className="grid grid-cols-3 gap-2 rounded-lg bg-gray-50 px-2 py-3 text-center dark:bg-gray-800">
                  {[
                    [t("Added"), report.added],
                    [t("Skipped"), report.skipped],
                    [t("Failed"), report.failed.length],
                  ].map(([label, count]) => (
                    <div key={label}>
                      <dt className="text-xs text-gray-600 dark:text-gray-300">{label}</dt>
                      <dd className="mt-1 text-lg font-semibold tabular-nums">{count}</dd>
                    </div>
                  ))}
                </dl>
                {report.skipped > 0 && <p>{t("Accounts with duplicate names were skipped.")}</p>}
                {report.failed.length > 0 && (
                  <div>
                    <h3 className="font-medium">{t("Files that couldn’t be imported")}</h3>
                    <ul className="mt-1 list-disc pl-5 text-red-700 dark:text-red-300">
                      {report.failed.map((file, index) => <li key={index}><bdi>{file}</bdi></li>)}
                    </ul>
                  </div>
                )}
              </>
            )}
          </div>
          <div className="flex shrink-0 justify-end gap-2 border-t border-gray-100 px-5 py-3 font-medium dark:border-gray-800">
            <button onClick={handleClose} disabled={loading} className="rounded-lg bg-gray-100 px-4 py-2 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700">
              {report ? t("Done") : t("Cancel")}
            </button>
            {replacement && (
              <button onClick={handleReplace} disabled={loading} className="rounded-lg bg-gray-900 px-4 py-2 text-white hover:bg-gray-800 disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900 dark:hover:bg-gray-200">
                {loading ? t("Please wait...") : t("Replace login")}
              </button>
            )}
          </div>
        </div>
      </Modal>
    );
  }

  return (
    <Modal labelledBy="add-account-title" onCancel={importing ? undefined : handleClose}>
      <div className="flex max-h-[calc(100dvh-2rem)] flex-col">
        {/* Header */}
        <div className="flex shrink-0 items-center justify-between pl-5 pr-3 py-3 border-b border-gray-100 dark:border-gray-800 [@media(max-height:28rem)]:py-1.5">
          <h2 id="add-account-title" className="text-lg font-semibold text-gray-900 dark:text-gray-100">{reloginAccount ? t("Sign in again") : t("Add Account")}</h2>
          <button
            onClick={handleClose}
            disabled={importing}
            aria-label={t("Close")}
            className="grid size-8 shrink-0 place-items-center rounded-lg text-gray-500 hover:bg-gray-100 hover:text-gray-900 focus-visible:outline-gray-500 dark:text-gray-400 dark:hover:bg-gray-800 dark:hover:text-gray-100"
          >
            ✕
          </button>
        </div>

        {/* Tabs */}
        {!reloginAccount && !login && <div className="flex shrink-0 border-b border-gray-100 dark:border-gray-800">
          {(["oauth", "import"] as Tab[]).map((tab) => (
            <button
              key={tab}
              aria-pressed={activeTab === tab}
              disabled={loading}
              onClick={() => {
                requestId.current += 1;
                setActiveTab(tab);
                setError(null);
              }}
              className={`flex-1 px-4 py-3 text-sm font-medium transition-colors ${activeTab === tab
                  ? "text-gray-900 dark:text-gray-100 border-b-2 border-gray-900 dark:border-gray-100 -mb-px"
                  : "text-gray-500 dark:text-gray-400 hover:text-gray-700 dark:hover:text-gray-200"
                }`}
            >
              {tab === "oauth" ? t("ChatGPT Login") : t("Import File")}
            </button>
          ))}
        </div>}

        {/* Content */}
        <div className="min-h-0 space-y-4 overflow-y-auto overscroll-contain p-5 [overflow-wrap:anywhere] [@media(max-height:28rem)]:py-3">
          {reloginAccount && (
            <div className="space-y-2 text-sm text-gray-600 dark:text-gray-300">
              {retrySwitch && !login && <p>{t("Your session expired. If Codex stays closed, Switcher will retry the switch once after you sign in.")}</p>}
              <p>
                {t("Use the same account and workspace as before.")}
                {!masked && <bdi className="mt-1 block font-medium text-gray-900 dark:text-gray-100">{reloginAccount.email ?? reloginAccount.name}</bdi>}
              </p>
              {!login && <p>{t("Your saved account name and settings will be kept.")}</p>}
              {reloginAccount.is_active && <p>{t("Close Codex or switch to another account first so Codex cannot overwrite the renewed login.")}</p>}
            </div>
          )}
          {/* Account name is optional; the backend derives one when blank. */}
          {!reloginAccount && !login && !batch && <div>
            <label htmlFor="account-name" className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
              {t("Account Name (optional)")}
            </label>
            <input
              type="text"
              id="account-name"
              value={name}
              disabled={loading}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("Leave blank to use email")}
              className="w-full px-4 py-2.5 bg-white dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-gray-900 dark:text-gray-100 placeholder-gray-400 dark:placeholder-gray-500 focus:outline-none focus:border-gray-400 dark:focus:border-gray-500 focus:ring-1 focus:ring-gray-400 dark:focus:ring-gray-500 transition-colors"
            />
          </div>}

          {/* Tab-specific content */}
          {activeTab === "oauth" && (
            <div className="text-sm text-gray-500 dark:text-gray-400">
              {login ? (
                <div className="space-y-3 [@media(max-height:28rem)]:space-y-2">
                  <p role="status" className="flex items-center gap-2 font-medium text-gray-800 dark:text-gray-200">
                    <span aria-hidden="true" className="size-4 shrink-0 animate-spin rounded-full border-2 border-current border-t-transparent motion-reduce:animate-none" />
                    {t("Waiting for browser login…")}
                  </p>
                  <p>{t("Open the link and sign in within five minutes.")}</p>
                  <div className="flex items-center gap-2 rounded-lg border border-gray-200 bg-gray-50 p-2 dark:border-gray-700 dark:bg-gray-800">
                    <input
                      ref={link}
                      aria-label={t("Sign-in link")}
                      type="text"
                      readOnly
                      value={login.auth_url}
                      onFocus={(event) => event.currentTarget.select()}
                      className="min-w-0 flex-1 truncate rounded bg-transparent text-xs text-gray-600 dark:text-gray-300"
                    />
                    <button
                      onClick={copyLink}
                      className="shrink-0 rounded border border-gray-200 bg-white px-3 py-1.5 text-xs font-medium text-gray-800 hover:bg-gray-100 dark:border-gray-600 dark:bg-gray-900 dark:text-gray-200"
                    >
                      {copied ? t("Copied!") : t("Copy")}
                    </button>
                  </div>
                  {!tauriRuntime && (
                    <p className="text-xs leading-relaxed">
                      {t("Using Docker or SSH? Forward port {0} to this device.", login.callback_port)}
                    </p>
                  )}
                </div>
              ) : (
                <p>{t("Generate a link to sign in to ChatGPT in your browser.")}</p>
              )}
            </div>
          )}

          {activeTab === "import" && (
            <div>
              <p className="mb-2 text-sm font-medium text-gray-700 dark:text-gray-300">
                {t("Select one or more auth.json files")}
              </p>
              <div className="flex gap-2">
                <div role="status" className="min-w-0 flex-1 px-3 py-2.5 bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-sm text-gray-600 dark:text-gray-300 truncate">
                  {batch ? t("{0} files selected", files.length) : describeFileSource(files[0] ?? null)}
                </div>
                <button
                  onClick={handleSelectFile}
                  disabled={loading}
                  className="px-4 py-2.5 bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 border border-gray-200 dark:border-gray-700 rounded-lg text-sm font-medium text-gray-700 dark:text-gray-200 transition-colors whitespace-nowrap"
                >
                  {t("Browse...")}
                </button>
              </div>
              <p className="text-xs text-gray-500 dark:text-gray-400 mt-2">
                {batch ? t("Names are taken from each login. Duplicate names will be skipped.") : t("Import credentials from an existing Codex auth.json file")}
              </p>
            </div>
          )}

          {/* Error */}
          {error && (
            <div ref={alert} role="alert" className="scroll-mb-3 p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-700 rounded-lg text-red-600 dark:text-red-300 text-sm">
              {error}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="flex shrink-0 gap-3 px-5 py-4 border-t border-gray-100 dark:border-gray-800 [@media(max-height:28rem)]:py-2">
          <button
            onClick={handleClose}
            disabled={importing}
            className="flex-1 px-2 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 transition-colors"
          >
            {t("Cancel")}
          </button>
          <button
            ref={openButton}
            onClick={login ? openLink : activeTab === "oauth" ? handleOAuthLogin : handleImportFile}
            disabled={loading}
            className="flex-[2] px-2 py-2.5 text-sm font-medium rounded-lg bg-gray-900 sm:flex-1 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors disabled:opacity-50"
          >
            {login ? t("Open sign-in page") : loading
              ? t("Please wait...")
              : activeTab === "oauth"
                ? t("Generate Login Link")
                : t("Import")}
          </button>
        </div>
      </div>
    </Modal>
  );
}
