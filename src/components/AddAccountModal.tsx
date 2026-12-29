import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import {
  describeFileSource,
  isTauriRuntime,
  openExternalUrl,
  pickAuthJsonFiles,
  type FileSource,
} from "../lib/platform";

import type { Addition, ImportReport, Replacement } from "../lib/accountImport";
import type { AccountInfo } from "../types";

interface AddAccountModalProps {
  reloginAccount?: AccountInfo | null;
  masked?: boolean;
  isOpen: boolean;
  retrySwitch?: boolean;
  onClose: (savedId?: string) => void;
  onImportFiles: (sources: FileSource[], name: string) => Promise<Addition | ImportReport>;
  onFinishReplacement: (id: string, confirm: boolean) => Promise<void>;
  onStartOAuth: (name: string, reauthAccountId?: string) => Promise<{ auth_url: string }>;
  onCompleteOAuth: () => Promise<Addition>;
  onCancelOAuth: () => Promise<void>;
}

type Tab = "oauth" | "import";

export function AddAccountModal({
  isOpen,
  reloginAccount,
  masked = false,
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
  const [oauthPending, setOauthPending] = useState(false);
  const [authUrl, setAuthUrl] = useState<string>("");
  const [copied, setCopied] = useState<boolean>(false);
  const isPrimaryDisabled = loading || (activeTab === "oauth" && oauthPending);
  const tauriRuntime = isTauriRuntime();
  const requestId = useRef(0);
  const oauthActive = useRef(false);
  useEffect(() => () => { requestId.current += 1; }, []);

  const resetForm = () => {
    setName("");
    setFiles([]);
    setReport(null);
    setReplacement(null);
    setError(null);
    setLoading(false);
    setOauthPending(false);
    setAuthUrl("");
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
      setError(err instanceof Error ? err.message : String(err));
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
      setAuthUrl(info.auth_url);
      setOauthPending(true);
      setLoading(false);
      handleAddition(await onCompleteOAuth(), currentRequest);
    } catch (err) {
      if (currentRequest !== requestId.current) return;
      setError(err instanceof Error ? err.message : String(err));
      oauthActive.current = false;
      setLoading(false);
      setOauthPending(false);
    }
  };

  const handleSelectFile = async () => {
    try {
      const selected = await pickAuthJsonFiles();
      if (selected.length) {
        setFiles(selected);
        setError(null);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleImportFile = async () => {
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
      setError(err instanceof Error ? err.message : String(err));
      setLoading(false);
    }
  };

  if (!isOpen) return null;

  if (replacement || report) {
    return (
      <div className="fixed inset-0 bg-black/40 flex items-center justify-center z-50">
        <div role="dialog" aria-modal="true" aria-labelledby="import-title" className="bg-white dark:bg-gray-900 text-gray-900 dark:text-gray-100 rounded-2xl w-full max-w-md mx-4 shadow-xl p-5 space-y-4">
          <h2 id="import-title" className="text-lg font-semibold">
            {replacement ? t("Replace saved login?") : t("Import results")}
          </h2>
          {replacement && (
            <p className="text-sm">
              {t("An account with this name belongs to the same user and workspace. Replace its login and keep its name and settings?")}
            </p>
          )}
          {report && (
            <div className="text-sm space-y-2">
              <p>{t("Added {0}, skipped {1} duplicates, failed {2}.", report.added, report.skipped, report.failed.length)}</p>
              {report.failed.length > 0 && (
                <ul className="max-h-40 overflow-auto list-disc pl-5 break-all text-red-600 dark:text-red-300">
                  {report.failed.map((file, index) => <li key={index}>{file}</li>)}
                </ul>
              )}
            </div>
          )}
          <div className="flex justify-end gap-3 text-sm font-medium">
            <button onClick={handleClose} disabled={loading} className="px-4 py-2 rounded-lg bg-gray-100 dark:bg-gray-800">
              {report ? t("Done") : t("Cancel")}
            </button>
            {replacement && (
              <button onClick={handleReplace} disabled={loading} className="px-4 py-2 rounded-lg bg-gray-900 dark:bg-gray-100 text-white dark:text-gray-900 disabled:opacity-50">
                {loading ? t("Please wait...") : t("Replace login")}
              </button>
            )}
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="fixed inset-0 bg-black/40 flex items-center justify-center z-50">
      <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-2xl w-full max-w-md mx-4 shadow-xl">
        {/* Header */}
        <div className="flex items-center justify-between p-5 border-b border-gray-100 dark:border-gray-800">
          <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100">{reloginAccount ? t("Re-login to account") : t("Add Account")}</h2>
          <button
            onClick={handleClose}
            disabled={loading && activeTab === "import"}
            className="text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
          >
            ✕
          </button>
        </div>

        {/* Tabs */}
        {!reloginAccount && <div className="flex border-b border-gray-100 dark:border-gray-800">
          {(["oauth", "import"] as Tab[]).map((tab) => (
            <button
              key={tab}
              disabled={loading || oauthPending}
              onClick={() => {
                requestId.current += 1;
                setActiveTab(tab);
                setError(null);
              }}
              className={`flex-1 px-4 py-3 text-sm font-medium transition-colors ${activeTab === tab
                  ? "text-gray-900 dark:text-gray-100 border-b-2 border-gray-900 dark:border-gray-100 -mb-px"
                  : "text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300"
                }`}
            >
              {tab === "oauth" ? t("ChatGPT Login") : t("Import File")}
            </button>
          ))}
        </div>}

        {/* Content */}
        <div className="p-5 space-y-4">
          {reloginAccount && (
            <div className="space-y-2 text-sm text-gray-600 dark:text-gray-300">
              {retrySwitch && <p>{t("Your login expired. After you sign in, Switcher will try switching once if Codex is still closed.")}</p>}
              <p>{t("Sign in as")} {masked ? t("this card's account") : <strong>{reloginAccount.email ?? reloginAccount.name}</strong>} {t("and select the same workspace.")}</p>
              <p>{t("Your saved account name and settings will be kept.")}</p>
              {reloginAccount.is_active && <p>{t("Close Codex or switch to another account first so Codex cannot overwrite the renewed login.")}</p>}
            </div>
          )}
          {/* Account name is optional; the backend derives one when blank. */}
          {!reloginAccount && !batch && <div>
            <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
              {t("Account Name (optional)")}
            </label>
            <input
              type="text"
              value={name}
              disabled={loading || oauthPending}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("Leave blank to use email")}
              className="w-full px-4 py-2.5 bg-white dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-gray-900 dark:text-gray-100 placeholder-gray-400 dark:placeholder-gray-500 focus:outline-none focus:border-gray-400 dark:focus:border-gray-500 focus:ring-1 focus:ring-gray-400 dark:focus:ring-gray-500 transition-colors"
            />
          </div>}

          {/* Tab-specific content */}
          {activeTab === "oauth" && (
            <div className="text-sm text-gray-500 dark:text-gray-400">
              {oauthPending ? (
                <div className="text-center py-4">
                  <div className="animate-spin h-8 w-8 border-2 border-gray-900 dark:border-gray-100 border-t-transparent rounded-full mx-auto mb-3"></div>
                  <p className="text-gray-700 dark:text-gray-300 font-medium mb-2">{t("Waiting for browser login...")}</p>
                  <p className="text-xs text-gray-500 dark:text-gray-400 mb-4">
                    {t("Please open the following link in your browser to proceed:")}
                  </p>
                  <div className="flex items-center gap-2 mb-2 bg-gray-50 dark:bg-gray-800 p-2 rounded-lg border border-gray-200 dark:border-gray-700">
                    <input
                      type="text"
                      readOnly
                      value={authUrl}
                      className="flex-1 bg-transparent border-none text-xs text-gray-600 dark:text-gray-300 focus:outline-none focus:ring-0 truncate"
                    />
                    <button
                      onClick={() => {
                        void navigator.clipboard
                          .writeText(authUrl)
                          .then(() => {
                            setCopied(true);
                            setTimeout(() => setCopied(false), 2000);
                          })
                          .catch(() => {
                            setError(t("Clipboard unavailable. Copy the link manually."));
                          });
                      }}
                      className={`px-3 py-1.5 border rounded text-xs font-medium transition-colors shrink-0 
                        ${copied
                          ? "bg-green-50 dark:bg-green-900/30 border-green-200 dark:border-green-700 text-green-700 dark:text-green-300"
                          : "bg-white dark:bg-gray-900 border-gray-200 dark:border-gray-700 text-gray-700 dark:text-gray-200 hover:bg-gray-50 dark:hover:bg-gray-800"
                        }`}
                    >
                      {copied ? t("Copied!") : t("Copy")}
                    </button>
                    <button
                      onClick={() => {
                        void openExternalUrl(authUrl);
                      }}
                      className="px-3 py-1.5 bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 border border-gray-900 dark:border-gray-100 rounded text-xs font-medium text-white dark:text-gray-900 transition-colors shrink-0"
                    >
                      {t("Open")}
                    </button>
                  </div>
                  {!tauriRuntime && (
                    <p className="text-xs text-amber-600">
                      {t("Finish within five minutes. For Docker or a remote host, forward callback ports 1455 and 1457 to this browser’s machine.")}
                    </p>
                  )}
                </div>
              ) : (
                <p>
                  {t("Click the button below to generate a login link. You will need to open it in your browser to authenticate.")}
                </p>
              )}
            </div>
          )}

          {activeTab === "import" && (
            <div>
              <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                {t("Select one or more auth.json files")}
              </label>
              <div className="flex gap-2">
                <div className="flex-1 px-4 py-2.5 bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-sm text-gray-600 dark:text-gray-300 truncate">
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
              <p className="text-xs text-gray-400 dark:text-gray-500 mt-2">
                {batch ? t("Names are taken from each login. Duplicate names will be skipped.") : t("Import credentials from an existing Codex auth.json file")}
              </p>
            </div>
          )}

          {/* Error */}
          {error && (
            <div role="alert" className="p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-700 rounded-lg text-red-600 dark:text-red-300 text-sm">
              {t(error)}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="flex gap-3 p-5 border-t border-gray-100 dark:border-gray-800">
          <button
            onClick={handleClose}
            disabled={loading && activeTab === "import"}
            className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 transition-colors"
          >
            {t("Cancel")}
          </button>
          <button
            onClick={activeTab === "oauth" ? handleOAuthLogin : handleImportFile}
            disabled={isPrimaryDisabled}
            className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors disabled:opacity-50"
          >
            {loading
              ? t("Please wait...")
              : activeTab === "oauth"
                ? (reloginAccount ? t("Start re-login") : t("Generate Login Link"))
                : t("Import")}
          </button>
        </div>
      </div>
    </div>
  );
}
