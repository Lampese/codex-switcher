import { t } from "../i18n";
import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { isTauriRuntime } from "../lib/platform";
import { syncThemeFromStorage } from "../lib/theme";
import { openWebSession } from "../lib/webSession";

type Props = { children: ReactNode };

export function WebAuthGate({ children }: Props) {
  return isTauriRuntime() ? children : <BrowserGate>{children}</BrowserGate>;
}

function BrowserGate({ children }: Props) {
  const [stage, setStage] = useState<"checking" | "locked" | "open" | "offline">("checking");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    syncThemeFromStorage();
    const controller = new AbortController();
    const { signal } = controller;
    openWebSession("", () => setStage("locked"), signal)
      .then((ok) => { if (!signal.aborted) setStage(ok ? "open" : "locked"); })
      .catch(() => { if (!signal.aborted) setStage("offline"); });
    return () => controller.abort();
  }, []);

  async function unlock(event: FormEvent) {
    event.preventDefault();
    if (busy || !input.current) return;
    const token = input.current.value.trim();
    input.current.value = "";
    setError("");
    setBusy(true);
    try {
      if (token && await openWebSession(token, () => setStage("locked"))) {
        setStage("open");
      } else {
        setError(t("Incorrect web token. Try again."));
      }
    } catch {
      setError(t("Couldn’t verify the token. Check your connection and try again."));
    } finally {
      setBusy(false);
      input.current?.focus();
    }
  }

  if (stage === "open") return children;

  const button = "w-full rounded-lg bg-gray-900 px-4 py-2.5 text-sm font-medium text-white hover:bg-gray-700 disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900 dark:hover:bg-gray-300";
  return (
    <main className="grid min-h-screen place-items-center bg-gray-50 px-5 py-10 text-gray-900 dark:bg-gray-950 dark:text-gray-100">
      <section className="w-full max-w-sm rounded-2xl border border-gray-200 bg-white p-6 shadow-sm dark:border-gray-800 dark:bg-gray-900 sm:p-8">
        <div className="mb-5 flex items-center gap-2 text-sm font-medium text-gray-600 dark:text-gray-300">
          <svg aria-hidden="true" className="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
            <rect x="4" y="10" width="16" height="11" rx="3" />
            <path d="M7 10V7a5 5 0 0 1 10 0v3M12 14v3" />
          </svg>
          Codex Switcher
        </div>
        {stage === "checking" ? (
          <p role="status">{t("Checking dashboard access…")}</p>
        ) : stage === "offline" ? (
          <>
            <p role="alert" className="mb-4 text-sm">{t("Couldn’t verify dashboard access. Check your connection and the Web server address.")}</p>
            <button className={button} onClick={() => window.location.reload()}>{t("Retry")}</button>
          </>
        ) : (
          <form method="post" onSubmit={unlock}>
            <h1 className="text-xl font-semibold tracking-tight">{t("Unlock dashboard")}</h1>
            <p className="mt-2 text-sm text-gray-600 dark:text-gray-400">
              {t("Enter the access token configured on the server.")}
              <code className="mt-1 block text-xs [overflow-wrap:anywhere]">CODEX_SWITCHER_WEB_TOKEN</code>
            </p>
            <label htmlFor="web-token" className="mt-6 block text-sm font-medium">{t("Web token")}</label>
            <input
              ref={input}
              id="web-token"
              type="password"
              autoComplete="off"
              autoFocus
              required
              readOnly={busy}
              aria-invalid={Boolean(error)}
              aria-describedby={error ? "web-token-error" : undefined}
              className="mt-1.5 w-full rounded-lg border border-gray-300 bg-transparent px-3 py-2 outline-none focus:border-gray-600 focus:ring-2 focus:ring-gray-200 dark:border-gray-600 dark:focus:border-gray-300 dark:focus:ring-gray-700"
            />
            {error && <p id="web-token-error" role="alert" className="mt-2 text-sm text-red-600 dark:text-red-400">{error}</p>}
            <div className="mt-4">
              <button className={button} type="submit" disabled={busy}>{busy ? t("Checking…") : t("Unlock")}</button>
            </div>
            <p className="mt-4 text-xs leading-relaxed text-gray-500 dark:text-gray-400">
              {t("Lock or reload this tab to clear the token.")}
              {!window.isSecureContext && t(" Only continue over HTTPS or an encrypted tunnel.")}
            </p>
          </form>
        )}
      </section>
    </main>
  );
}
