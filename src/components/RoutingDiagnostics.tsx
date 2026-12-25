import { lazy, Suspense, useLayoutEffect, useMemo, useSyncExternalStore, useRef, useState, type ComponentProps } from "react";
import { invokeBackend } from "../lib/platform";
import type { AccountInfo } from "../types";
import { publishResults, readResults, subscribeResults, type RoutingResult } from "./RoutingMatch";

type Stage = { percent: number; stage: string };
type Progress = Stage & { id: string; index: number; total: number };

const errors: Record<string, string> = {
  auth: "Sign in again",
  limit: "Rate limit reached",
  network: "Request failed",
  unsupported: "Request rejected or model unavailable",
  setup: "Requires Node.js 22+ and the local Dubias detector",
  busy: "Another check is running",
  inconclusive: "Inconclusive",
};

const SettingsModal = lazy(() => import("./SettingsModal").then(m => ({ default: m.SettingsModal })));

type SettingsProps = Omit<ComponentProps<typeof SettingsModal>, "routingDiagnostics"> & {
  open: boolean;
  diagnosticsOpen: boolean;
  onDiagnosticsChange: (open: boolean) => void;
  accounts: AccountInfo[];
  masked: Set<string>;
};

// Keep the queue alive when settings close without rendering App on every progress event.
export function SettingsWithDiagnostics({ open, diagnosticsOpen, onDiagnosticsChange, accounts, masked, ...props }: SettingsProps) {
  const targets = useMemo(() => accounts.filter((account) => account.auth_mode === "chat_g_p_t"), [accounts]);
  const [model, setModel] = useState("gpt-6.3-astra");
  const results = useSyncExternalStore(subscribeResults, readResults);
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const element = dialog.current;
    if (!element || !diagnosticsOpen) return;
    element.showModal();
    return () => element.close();
  }, [diagnosticsOpen]);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [summary, setSummary] = useState("");
  const [stopping, setStopping] = useState(false);
  const active = useRef<{ checkId: string; ready: boolean; stopped: boolean } | null>(null);

  function cancel() {
    const current = active.current;
    if (!current) return;
    current.stopped = true;
    setStopping(true);
    // The first event acknowledges that Rust registered the cancellation handle.
    if (current.ready) {
      void invokeBackend("stop_routing", { checkId: current.checkId }).catch(() => {
        if (active.current === current) {
          setStopping(false);
          setProgress((p) => p && { ...p, stage: "Could not interrupt request. Retry Stop." });
        }
      });
    }
  }

  async function run() {
    if (active.current) return;
    publishResults({});
    setSummary("");
    let completed = 0;
    try {
      for (const [index, account] of targets.entries()) {
        const current = { checkId: crypto.randomUUID(), ready: false, stopped: false, finished: false };
        active.current = current;
        const position = { id: account.id, index: index + 1, total: targets.length };
        setProgress({ ...position, percent: 0, stage: "Preparing check" });
        const result: RoutingResult = { time: "", requested: model };
        let halt = false;
        try {
          const { Channel } = await import("@tauri-apps/api/core");
          if (current.stopped) break;
          const onProgress = new Channel<Stage>((stage) => {
            if (active.current !== current || current.finished) return;
            const first = !current.ready;
            current.ready = true;
            if (current.stopped) {
              if (first) cancel();
              return;
            }
            setProgress({ ...position, ...stage });
          });
          result.match = await invokeBackend<RoutingResult["match"]>("check_routing", {
            accountId: account.id, model, checkId: current.checkId, onProgress,
          });
        } catch (error) {
          const code = String(error);
          if (current.stopped || code === "cancelled") break;
          result.error = errors[code] ?? "Check failed";
          halt = code === "setup" || code === "busy";
        }
        if (current.stopped) break;
        result.time = new Date().toLocaleTimeString("en-US");
        publishResults({ ...readResults(), [account.id]: result });
        completed++;
        if (halt) break;
        if (result.match || result.error === errors.inconclusive) {
          current.finished = true;
          setProgress({ ...position, percent: 100, stage: result.error ?? "Check complete" });
          await new Promise((resolve) => setTimeout(resolve, 400));
          if (current.stopped) break;
        }
      }
    } finally {
      const status = active.current?.stopped ? "Stopped" : "Finished";
      setSummary(`${status} · ${completed}/${targets.length} accounts processed`);
      active.current = null;
      setProgress(null);
      setStopping(false);
    }
  }

  if (!open && !diagnosticsOpen) return null;

  const accountName = progress && !masked.has(progress.id)
    ? targets.find((account) => account.id === progress.id)?.name
    : null;

  const shortcut = (
    <button className="sw-diagnostic-link" onClick={() => onDiagnosticsChange(true)}>
      Model routing diagnostics <span>{progress ? `${progress.index}/${progress.total}` : "Open →"}</span>
    </button>
  );

  return (
    <>
      {open && (
        <Suspense fallback={null}>
          <SettingsModal {...props} routingDiagnostics={shortcut} />
        </Suspense>
      )}
      {diagnosticsOpen && (
        <dialog ref={dialog} className="sw-diagnostics" aria-labelledby="diagnostic-title"
          onCancel={() => onDiagnosticsChange(false)}>
          <div className="sw-dialog-title">
            <h2 id="diagnostic-title">Model diagnostics</h2>
            <button aria-label="Close diagnostics" onClick={() => onDiagnosticsChange(false)}>✕</button>
          </div>
          <div className="sw-diagnostic-body">
            <p className="text-gray-500 dark:text-gray-400">
              Dubias compares three replies locally. A 99% match suggests a model but cannot prove which one answered.
            </p>
            <p className="text-amber-700 dark:text-amber-300">
              Uses subscription quota. Up to 3 requests per ChatGPT account ({targets.length * 3} total). API keys are skipped.
            </p>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <select aria-label="Model to check" value={model} disabled={!!progress}
                onChange={(event) => { setModel(event.target.value); publishResults({}); setSummary(""); }}
                className="rounded-lg border border-gray-300 bg-white p-2 dark:border-gray-600 dark:bg-gray-800 dark:text-white">
                <option value="gpt-6.3-astra">GPT-6.3 Astra</option>
                <option value="gpt-6.2-sol">GPT-6.2 Sol</option>
              </select>
              <button type="button" disabled={progress ? stopping : !targets.length}
                onClick={progress ? cancel : run}
                className={`rounded-lg px-4 py-2 font-medium text-white disabled:opacity-50 ${progress
                  ? "bg-red-600 hover:bg-red-700" : "bg-orange-600 hover:bg-orange-700"}`}>
                {progress ? (stopping ? "Stopping…" : "Stop") : "Check all accounts"}
              </button>
            </div>
            {progress ? (
              <div className="space-y-2 rounded-xl bg-gray-50 p-3 dark:bg-gray-800">
                <div className="flex items-center gap-2 font-medium text-gray-900 dark:text-gray-100">
                  <span className="shrink-0 tabular-nums">Account {progress.index}/{progress.total}</span>
                  <span className="truncate">{accountName}</span>
                  <span className="ml-auto tabular-nums">{progress.percent}%</span>
                </div>
                <div role="progressbar" aria-label="Current account" aria-valuenow={progress.percent}
                  className="h-1.5 overflow-hidden rounded-full bg-gray-200 dark:bg-gray-700">
                  <div key={progress.id} className="h-full rounded-full bg-orange-500 motion-safe:transition-[width]"
                    style={{ width: `${progress.percent}%` }} />
                </div>
                <p role="status" className="text-xs text-gray-500 dark:text-gray-400">
                  {stopping ? "Cancelling check…" : progress.stage}
                </p>
              </div>
            ) : <p role="status" className="text-xs text-gray-500 dark:text-gray-400">{summary}</p>}
          </div>
          <div className="sw-results" tabIndex={0} role="region" aria-label="Diagnostic results">
            <div className="sw-result"><span>Account</span><span>Estimated match</span></div>
            {targets.map(({ id, name }, index) => {
              const result = results[id];
              const label = masked.has(id) ? `Account ${index + 1}` : name;
              if (!result) return (
                <div className="sw-result" key={id}>
                  <span className="truncate">{label}</span>
                  <span>{progress?.id === id ? "Checking…" : progress ? "Waiting" : "Not checked"}</span>
                </div>
              );
              const { match } = result;
              const mismatch = match && match.model !== result.requested;
              return (
                <div key={id} className="sw-result">
                  <div className="grid min-w-0">
                    <span className="truncate">{label}</span>
                    <time className="shrink-0 text-xs">{result.time}</time>
                  </div>
                  <span className={mismatch ? "sw-warning" : match ? "sw-good" : ""}>
                    {match ? `${mismatch ? "Possible rerouting" : "Consistent"} · ${match.model} · ${(match.probability * 100).toFixed(2)}%` : result.error}
                  </span>
                </div>
              );
            })}
          </div>
        </dialog>
      )}
    </>
  );
}
