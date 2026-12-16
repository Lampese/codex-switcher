import { useEffect, useState } from "react";
import type { AccountInfo, CodexProcessInfo, KillCodexProcessesResult } from "../types";
import {
  describeFileSource,
  isTauriRuntime,
  openExternalUrl,
  pickAuthJsonFile,
  type FileSource,
} from "../lib/platform";

interface AddAccountModalProps {
  isOpen: boolean;
  onClose: () => void;
  processInfo: CodexProcessInfo | null;
  onImportFile: (source: FileSource, name: string) => Promise<void>;
  onImportCurrent: (name: string) => Promise<AccountInfo>;
  onClearCodexAuth: () => Promise<void>;
  onCheckProcesses: () => Promise<CodexProcessInfo | null>;
  onKillProcesses: (
    reopenDesktop: boolean,
    forceClose: boolean
  ) => Promise<KillCodexProcessesResult>;
  onReopenClosedDesktop: (token: string) => Promise<void>;
  onOpenCodexApp: () => Promise<void>;
  onStartOAuth: (name: string) => Promise<{ auth_url: string }>;
  onCompleteOAuth: () => Promise<unknown>;
  onCancelOAuth: () => Promise<void>;
}

type Tab = "oauth" | "current" | "fresh" | "import";

const TABS: Array<{ id: Tab; label: string }> = [
  { id: "oauth", label: "ChatGPT Login" },
  { id: "current", label: "Current Session" },
  { id: "fresh", label: "Fresh Sign-In" },
  { id: "import", label: "Import File" },
];

export function AddAccountModal({
  isOpen,
  onClose,
  processInfo,
  onImportFile,
  onImportCurrent,
  onClearCodexAuth,
  onCheckProcesses,
  onKillProcesses,
  onReopenClosedDesktop,
  onOpenCodexApp,
  onStartOAuth,
  onCompleteOAuth,
  onCancelOAuth,
}: AddAccountModalProps) {
  const [activeTab, setActiveTab] = useState<Tab>("oauth");
  const [name, setName] = useState("");
  const [fileSource, setFileSource] = useState<FileSource | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [oauthPending, setOauthPending] = useState(false);
  const [authUrl, setAuthUrl] = useState<string>("");
  const [copied, setCopied] = useState<boolean>(false);
  const [forceClose, setForceClose] = useState(false);
  const [reopenAfterClear, setReopenAfterClear] = useState(true);
  const [clearedReady, setClearedReady] = useState(false);
  const isPrimaryDisabled = loading || (activeTab === "oauth" && oauthPending);
  const tauriRuntime = isTauriRuntime();
  const runningCount = processInfo?.count ?? 0;

  useEffect(() => {
    if (isOpen && activeTab === "fresh") {
      void onCheckProcesses();
    }
  }, [activeTab, isOpen, onCheckProcesses]);

  const fmtErr = (err: unknown) =>
    err instanceof Error ? err.message : typeof err === "string" ? err : JSON.stringify(err);

  const resetForm = () => {
    setName("");
    setFileSource(null);
    setError(null);
    setLoading(false);
    setOauthPending(false);
    setAuthUrl("");
    setCopied(false);
    setForceClose(false);
    setReopenAfterClear(true);
    setClearedReady(false);
  };

  const handleClose = () => {
    if (oauthPending) {
      void onCancelOAuth();
    }
    resetForm();
    onClose();
  };

  const handleOAuthLogin = async () => {
    try {
      setLoading(true);
      setError(null);
      const info = await onStartOAuth(name.trim());
      setAuthUrl(info.auth_url);
      setOauthPending(true);
      setLoading(false);

      // Wait for completion
      await onCompleteOAuth();
      handleClose();
    } catch (err) {
      setError(fmtErr(err));
      setLoading(false);
      setOauthPending(false);
    }
  };

  const handleImportCurrent = async () => {
    try {
      setLoading(true);
      setError(null);
      await onImportCurrent(name.trim());
      handleClose();
    } catch (err) {
      setError(fmtErr(err));
      setLoading(false);
    }
  };

  const handleFreshClear = async () => {
    try {
      setLoading(true);
      setError(null);

      const shouldReopen = reopenAfterClear && tauriRuntime;
      const latest = await onCheckProcesses();
      let reopenToken: string | null = null;

      if (latest && !latest.can_switch) {
        const killResult = await onKillProcesses(shouldReopen, forceClose);
        reopenToken = killResult.reopen_token ?? null;
        const after = await onCheckProcesses();
        if (!after || !after.can_switch) {
          setError(
            "Codex is still running. Enable Force close and try again."
          );
          return;
        }
      }

      await onClearCodexAuth();
      setClearedReady(true);

      if (shouldReopen) {
        try {
          if (reopenToken) {
            await onReopenClosedDesktop(reopenToken);
          } else {
            await onOpenCodexApp();
          }
        } catch (reopenErr) {
          setError(
            `Local auth was cleared, but opening Codex failed: ${fmtErr(reopenErr)}. Open Codex manually, sign in, then click Save Signed-In Account below.`
          );
        }
      }
    } catch (err) {
      setError(fmtErr(err));
    } finally {
      setLoading(false);
    }
  };

  const handleSelectFile = async () => {
    try {
      const selected = await pickAuthJsonFile();
      if (selected) setFileSource(selected);
    } catch (err) {
      console.error("Failed to open file dialog:", err);
    }
  };

  const handleImportFile = async () => {
    if (!fileSource) {
      setError("Please select an auth.json file");
      return;
    }

    try {
      setLoading(true);
      setError(null);
      await onImportFile(fileSource, name.trim());
      handleClose();
    } catch (err) {
      setError(fmtErr(err));
      setLoading(false);
    }
  };

  const handlePrimaryAction = () => {
    if (activeTab === "oauth") {
      void handleOAuthLogin();
    } else if (activeTab === "current") {
      void handleImportCurrent();
    } else if (activeTab === "fresh") {
      if (clearedReady) {
        void handleImportCurrent();
      } else {
        void handleFreshClear();
      }
    } else {
      void handleImportFile();
    }
  };

  const primaryButtonLabel = (() => {
    if (activeTab === "oauth") {
      return loading ? "Adding..." : "Generate Login Link";
    }
    if (activeTab === "current") {
      return loading ? "Saving..." : "Save Current Session";
    }
    if (activeTab === "fresh") {
      if (clearedReady) {
        return loading ? "Saving..." : "Save Signed-In Account";
      }
      if (loading) return "Clearing...";
      const willReopen = reopenAfterClear && tauriRuntime;
      if (runningCount > 0) {
        return willReopen ? "Quit, Clear Auth & Reopen Codex" : "Quit & Clear Auth";
      }
      return willReopen ? "Clear Auth & Open Codex" : "Clear Local Auth";
    }
    return loading ? "Adding..." : "Import";
  })();

  if (!isOpen) return null;

  return (
    <div className="fixed inset-0 bg-black/40 flex items-center justify-center z-50">
      <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-2xl w-full max-w-lg mx-4 shadow-xl">
        {/* Header */}
        <div className="flex items-center justify-between p-5 border-b border-gray-100 dark:border-gray-800">
          <h2 className="text-lg font-semibold text-gray-900 dark:text-gray-100">Add Account</h2>
          <button
            onClick={handleClose}
            className="text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 transition-colors"
          >
            ✕
          </button>
        </div>

        {/* Tabs */}
        <div className="flex border-b border-gray-100 dark:border-gray-800">
          {TABS.map((tab) => (
            <button
              key={tab.id}
              onClick={() => {
                if (tab.id !== "oauth" && oauthPending) {
                  void onCancelOAuth().catch((err) => {
                    console.error("Failed to cancel login:", err);
                  });
                  setOauthPending(false);
                  setLoading(false);
                }
                setActiveTab(tab.id);
                setError(null);
              }}
              className={`flex-1 px-2.5 py-3 text-xs sm:text-sm font-medium whitespace-nowrap transition-colors ${activeTab === tab.id
                  ? "text-gray-900 dark:text-gray-100 border-b-2 border-gray-900 dark:border-gray-100 -mb-px"
                  : "text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300"
                }`}
            >
              {tab.label}
            </button>
          ))}
        </div>

        {/* Content */}
        <div className="p-5 space-y-4">
          {/* Account name is optional; the backend derives one when blank. */}
          <div>
            <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
              Account Name (optional)
            </label>
            <input
              type="text"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Leave blank to use email"
              className="w-full px-4 py-2.5 bg-white dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-gray-900 dark:text-gray-100 placeholder-gray-400 dark:placeholder-gray-500 focus:outline-none focus:border-gray-400 dark:focus:border-gray-500 focus:ring-1 focus:ring-gray-400 dark:focus:ring-gray-500 transition-colors"
            />
          </div>

          {/* Tab-specific content */}
          {activeTab === "oauth" && (
            <div className="text-sm text-gray-500 dark:text-gray-400">
              {oauthPending ? (
                <div className="text-center py-4">
                  <div className="animate-spin h-8 w-8 border-2 border-gray-900 dark:border-gray-100 border-t-transparent rounded-full mx-auto mb-3"></div>
                  <p className="text-gray-700 dark:text-gray-300 font-medium mb-2">Waiting for browser login...</p>
                  <p className="text-xs text-gray-500 dark:text-gray-400 mb-4">
                    Please open the following link in your browser to proceed:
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
                            setError("Clipboard unavailable. Copy the link manually.");
                          });
                      }}
                      className={`px-3 py-1.5 border rounded text-xs font-medium transition-colors shrink-0 
                        ${copied
                          ? "bg-green-50 dark:bg-green-900/30 border-green-200 dark:border-green-700 text-green-700 dark:text-green-300"
                          : "bg-white dark:bg-gray-900 border-gray-200 dark:border-gray-700 text-gray-700 dark:text-gray-200 hover:bg-gray-50 dark:hover:bg-gray-800"
                        }`}
                    >
                      {copied ? "Copied!" : "Copy"}
                    </button>
                    <button
                      onClick={() => {
                        void openExternalUrl(authUrl);
                      }}
                      className="px-3 py-1.5 bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 border border-gray-900 dark:border-gray-100 rounded text-xs font-medium text-white dark:text-gray-900 transition-colors shrink-0"
                    >
                      Open
                    </button>
                  </div>
                  {!tauriRuntime && (
                    <p className="text-xs text-amber-600">
                      OAuth login must finish on the same host machine because the callback
                      redirects to `localhost`.
                    </p>
                  )}
                </div>
              ) : (
                <p>
                  Click the button below to generate a login link.
                  You will need to open it in your browser to authenticate.
                </p>
              )}
            </div>
          )}

          {activeTab === "current" && (
            <div className="text-sm text-gray-500 dark:text-gray-400">
              <p>
                Saves your currently active Codex login from <code className="text-xs px-1 py-0.5 rounded bg-gray-100 dark:bg-gray-800 text-gray-700 dark:text-gray-300">~/.codex/auth.json</code> into Codex Switcher.
              </p>
            </div>
          )}

          {activeTab === "fresh" && (
            <div className="space-y-3 text-sm">
              <p className="text-gray-500 dark:text-gray-400">
                Deletes only the local <code className="text-xs px-1 py-0.5 rounded bg-gray-100 dark:bg-gray-800 text-gray-700 dark:text-gray-300">~/.codex/auth.json</code> without calling server sign-out, so previously saved tokens remain valid. Any rotated tokens on your active saved account are backed up first.
              </p>

              {clearedReady ? (
                <div className="p-3.5 rounded-lg bg-emerald-50 dark:bg-emerald-900/20 border border-emerald-200 dark:border-emerald-800 space-y-2">
                  <p className="font-medium text-emerald-800 dark:text-emerald-200">
                    Local Codex auth cleared
                  </p>
                  <p className="text-xs text-emerald-700 dark:text-emerald-300">
                    Sign into your new account inside Codex, then click{" "}
                    <span className="font-semibold">Save Signed-In Account</span> below to import it.
                  </p>
                  <button
                    type="button"
                    onClick={() => {
                      setClearedReady(false);
                      setError(null);
                      void onCheckProcesses();
                    }}
                    disabled={loading}
                    className="text-xs font-medium text-emerald-700 dark:text-emerald-300 underline hover:text-emerald-900 dark:hover:text-emerald-100 disabled:opacity-50"
                  >
                    Clear Again
                  </button>
                </div>
              ) : (
                <>
                  <div
                    className={`p-3 rounded-lg border text-xs ${
                      runningCount > 0
                        ? "bg-amber-50 dark:bg-amber-900/20 border-amber-200 dark:border-amber-800 text-amber-800 dark:text-amber-200"
                        : "bg-gray-50 dark:bg-gray-800 border-gray-200 dark:border-gray-700 text-gray-600 dark:text-gray-300"
                    }`}
                  >
                    {runningCount > 0 ? (
                      <span>
                        {runningCount} Codex {runningCount === 1 ? "process is" : "processes are"}{" "}
                        currently running and will be closed before clearing auth.
                      </span>
                    ) : (
                      <span>0 Codex processes currently running.</span>
                    )}
                  </div>

                  <div className="space-y-2 rounded-lg bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 p-3">
                    {tauriRuntime && (
                      <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                        <input
                          type="checkbox"
                          checked={reopenAfterClear}
                          onChange={(e) => setReopenAfterClear(e.target.checked)}
                          disabled={loading}
                          className="h-4 w-4 accent-emerald-600"
                        />
                        Reopen Codex after clearing
                      </label>
                    )}
                    <label className="flex items-center gap-2 text-sm text-gray-700 dark:text-gray-200">
                      <input
                        type="checkbox"
                        checked={forceClose}
                        onChange={(e) => setForceClose(e.target.checked)}
                        disabled={loading}
                        className="h-4 w-4 accent-red-600"
                      />
                      Force close
                    </label>
                  </div>
                </>
              )}
            </div>
          )}

          {activeTab === "import" && (
            <div>
              <label className="block text-sm font-medium text-gray-700 dark:text-gray-300 mb-2">
                Select auth.json file
              </label>
              <div className="flex gap-2">
                <div className="flex-1 px-4 py-2.5 bg-gray-50 dark:bg-gray-800 border border-gray-200 dark:border-gray-700 rounded-lg text-sm text-gray-600 dark:text-gray-300 truncate">
                  {describeFileSource(fileSource)}
                </div>
                <button
                  onClick={handleSelectFile}
                  className="px-4 py-2.5 bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 border border-gray-200 dark:border-gray-700 rounded-lg text-sm font-medium text-gray-700 dark:text-gray-200 transition-colors whitespace-nowrap"
                >
                  Browse...
                </button>
              </div>
              <p className="text-xs text-gray-400 dark:text-gray-500 mt-2">
                Import credentials from an existing Codex auth.json file
              </p>
            </div>
          )}

          {/* Error */}
          {error && (
            <div className="p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-700 rounded-lg text-red-600 dark:text-red-300 text-sm">
              {error}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="flex gap-3 p-5 border-t border-gray-100 dark:border-gray-800">
          <button
            onClick={handleClose}
            disabled={loading && activeTab !== "oauth"}
            className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-100 hover:bg-gray-200 dark:bg-gray-800 dark:hover:bg-gray-700 text-gray-700 dark:text-gray-200 transition-colors disabled:opacity-50"
          >
            Cancel
          </button>
          <button
            onClick={handlePrimaryAction}
            disabled={isPrimaryDisabled}
            className="flex-1 px-4 py-2.5 text-sm font-medium rounded-lg bg-gray-900 hover:bg-gray-800 dark:bg-gray-100 dark:hover:bg-gray-200 text-white dark:text-gray-900 transition-colors disabled:opacity-50"
          >
            {primaryButtonLabel}
          </button>
        </div>
      </div>
    </div>
  );
}
