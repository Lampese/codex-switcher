import { lazy, Suspense, useLayoutEffect, useMemo, useSyncExternalStore, useRef, useState, type ComponentProps } from "react";
import { invokeBackend } from "../lib/platform";
import { SwitcherIcon } from "./SwitcherIcon";
import type { AccountInfo } from "../types";
import { saveResults, readResults, subscribeResults } from "./RoutingMatch";

type Stage = { percent: number; stage: string };
type Progress = Stage & { id: string; index: number; total: number };

import { budget, checks, errors, models, modes, outcome, percent, plan, type Mode, type Check, type RoutingResult, type Report } from "../lib/modelVerification";
import "./verification.css";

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

  const [mode, setMode] = useState<Mode>("Standard");
  const [expanded, setExpanded] = useState<string | null>(null);
  const [storageError, setStorageError] = useState(false);
  const tasks = plan(model, mode);
  const cost = budget(tasks);

  async function run(single?: AccountInfo, retry?: Check) {
    if (active.current) return;
    const queue = single ? [single] : targets;
    const selected = retry ? [retry] : tasks;
    setSummary("");
    let completed = 0;
    let stopped = false;
    try {
      for (const [index, account] of queue.entries()) {
        const previous = readResults()[account.id] ?? [];
        const reports: RoutingResult["reports"] = retry ? { ...previous[0]?.reports } : {};
        let done = 0;
        let halt = false;
        const position = { id: account.id, index: index + 1, total: queue.length };
        for (const part of selected) {
          const current = { checkId: crypto.randomUUID(), ready: false, stopped: false, finished: false };
          active.current = current;
          const update = ({ percent, stage }: Stage) => {
            const overall = Math.floor((done * 100 + percent * checks[part][1]) / budget(selected));
            setProgress({ ...position, percent: overall, stage });
          };
          update({ percent: 0, stage: checks[part][0] });
          try {
            const { Channel } = await import("@tauri-apps/api/core");
            if (current.stopped) return;
            const onProgress = new Channel<Stage>((stage) => {
              if (active.current !== current || current.finished) return;
              const first = !current.ready;
              current.ready = true;
              if (current.stopped) {
                if (first) cancel();
              } else update(stage);
            });
            reports[part] = await invokeBackend<Report>("check_routing", {
              accountId: account.id, model, part, checkId: current.checkId, onProgress,
            });
          } catch (error) {
            if (current.stopped || String(error) === "cancelled") { stopped = true; return; }
            reports[part] = { error: Object.prototype.hasOwnProperty.call(errors, String(error)) ? String(error) : "unknown" };
          }
          reports[part]!.checkedAt = Date.now();
          current.finished = true;
          if (current.stopped) return;
          const code = reports[part]?.error;
          halt = code === "setup" || code === "busy";
          if (halt || code === "auth" || code === "limit" || code === "network" ||
            (code === "unsupported" && part !== "audio")) break;
          done += checks[part][1];
        }
        for (const part of selected) reports[part] ??= { error: "skipped" };
        const result = { time: Date.now(), mode, requested: model, reports };
        const saved = saveResults({ ...readResults(), [account.id]: [result, ...previous.slice(0, 4)] });
        if (!saved) setStorageError(true);
        completed++;
        setProgress({ ...position, percent: 100, stage: outcome(result).text });
        if (halt) break;
        await new Promise(resolve => setTimeout(resolve, 350));
        if (active.current?.stopped) return;
      }
    } finally {
      const status = stopped || active.current?.stopped ? "Stopped" : "Finished";
      setSummary(`${status} · ${completed}/${queue.length} accounts processed`);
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
      <SwitcherIcon name="pulse" /> Model routing diagnostics <span>{progress ? `${progress.index}/${progress.total}` : "Open →"}</span>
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
            <h2 id="diagnostic-title">Model verification</h2>
            <button aria-label="Close diagnostics" onClick={() => onDiagnosticsChange(false)}>✕</button>
          </div>
          <div className="verify-controls">
            <div className="verify-row">
              <select aria-label="Model to check" value={model} disabled={!!progress}
                onChange={event => { setModel(event.target.value); setSummary(""); }}>
                {Object.entries(models).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
              </select>
              <div role="group" aria-label="Verification mode" className="verify-modes">
                {modes.map(m => <button key={m} disabled={!!progress} aria-pressed={mode === m}
                  onClick={() => { setMode(m); setSummary(""); }}>{m}</button>)}
              </div>
            </div>
            <p>{tasks.map(task => checks[task][0]).join(" · ")}</p>
            <p className="verify-note">{mode === "Quick"
              ? tasks[0] === "audio" ? "Checks sound recognition only. This cannot identify the model." : "One sample gives a ranking without a confidence score."
              : "Scores estimate similarity to reference models. They cannot prove which model answered."}</p>
            <div className="verify-row">
              <div className="verify-note">
                <strong>Uses subscription quota</strong>
                <div>Up to {cost} per account · {cost * targets.length} requests total</div>
              </div>
              <button className="sw-primary" data-stop={!!progress} disabled={progress ? stopping : !targets.length}
                onClick={progress ? cancel : () => void run()}>
                {progress ? stopping ? "Stopping…" : "Stop" : "Check all accounts"}
              </button>
            </div>
            {progress ? (
              <div className="verify-progress">
                <div className="verify-row">
                  <strong>Account {progress.index}/{progress.total}</strong>
                  <span className="truncate">{accountName}</span>
                  <span>{progress.percent}%</span>
                </div>
                <progress aria-label="Current account" value={progress.percent} max={100} />
                <span role="status">{stopping ? "Cancelling check…" : progress.stage}</span>
              </div>
            ) : <div className="verify-row verify-note">
              <span role="status">{summary || (targets.length ? "ChatGPT accounts only · Last 5 checks saved locally" : "No ChatGPT accounts available")}</span>
              {Object.keys(results).length > 0 && <button onClick={() => { setStorageError(!saveResults({})); setSummary(""); }}>Clear history</button>}
            </div>}
            {storageError && <p role="alert">Could not update local history.</p>}
          </div>
          <div className="sw-results verify-list" role="region" aria-label="Diagnostic results">
            {targets.map((account, index) => {
              const { id, name } = account;
              const rows = results[id] ?? [];
              const latest = rows[0];
              const compatible = latest?.requested === model && latest.mode === mode;
              const status = latest && outcome(latest);
              const label = masked.has(id) ? `Account ${index + 1}` : name;
              const visible = expanded === id;
              return <div key={id} className="verify-account">
                <button className="verify-row" aria-expanded={visible} onClick={() => setExpanded(visible ? null : id)}>
                  <span className="truncate">{label}</span>
                  <span className="verify-state" data-status={status?.status}>
                    {progress?.id === id ? "Checking…" : status ? (compatible ? "" : "Last · ") + status.text + (status.partial && status.text !== "Check failed" ? " · Partial" : "") : "Not checked"}
                  </span>
                  <span aria-hidden="true">{visible ? "−" : "+"}</span>
                </button>
                {visible && <section>
                  <div className="verify-row">
                    <span className="verify-note">{latest ? stamp(latest) : "This account only"}</span>
                    <button disabled={!!progress} onClick={() => void run(account)}>{compatible ? "Retest" : "Check"} · {cost}</button>
                  </div>
                  {latest && <Details result={latest} retry={compatible && !progress ? part => void run(account, part) : undefined} />}
                  {rows.slice(1).map(row => <details key={row.time}>
                    <summary>{stamp(row)} · {outcome(row).text}</summary>
                    <Details result={row} />
                  </details>)}
                </section>}
              </div>;
            })}
          </div>
        </dialog>
      )}
    </>
  );
}

function stamp(row: RoutingResult) {
  return `${row.requested} · ${row.mode} · ${new Date(row.time).toLocaleString("en-US")}`;
}
function Details({ result, retry }: { result: RoutingResult; retry?: (part: Check) => void }) {
  return <>{plan(result.requested, result.mode).map(part => {
    const report = result.reports[part];
    if (!report) return null;
    const { audio, error, ranking, aligned, metadata } = report;
    const audioLabels = { passed: "Correct sequence", mismatch: "Incorrect sequence", missing: "No audio reported", unreadable: "Unexpected reply" };
    return <div className="verify-check" key={part}>
      <div className="verify-row">
        <strong>{checks[part][0]}</strong>
        {retry && <button title={`Retry only this test · Up to ${checks[part][1]} requests`} onClick={() => retry(part)}>Retry · {checks[part][1]}</button>}
      </div>
      {error && <span className="sw-warning">{errors[error] ?? "Check failed"}
        {report.used != null && ` · ${report.used}/${checks[part][1]} valid samples`}</span>}
      {audio && <span className={audio === "passed" ? "sw-good" : "sw-warning"}>{audioLabels[audio]}</span>}
      {ranking && <>
        <span className="verify-note">{report.used}/{checks[part][1]} valid samples · {ranking[0].probability == null ? "Uncalibrated" : "Reference confidence"}</span>
        {ranking.map((candidate, i) => <div key={candidate.model} className="verify-row">
          <span>{i + 1}. {candidate.model}</span>
          <span>{candidate.probability == null ? "—" : percent(candidate.probability)}</span>
        </div>)}
      </>}
      {aligned != null && <p>{aligned}/10 within one token of o200k. Shared by multiple GPT models.</p>}
      {!!metadata?.length && <details>
        <summary>Response metadata · {metadata.length}</summary>
        {report.checkedAt && <p>{new Date(report.checkedAt).toLocaleString("en-US")}</p>}
        <p>Reported model, input tokens, reasoning tokens and buffering flag. These signals do not verify identity.</p>
        {metadata.map((m, i) => <div key={i}>
          #{i+1} · {m.echo == null ? "Unknown" : m.echo ? "Matches request" : "Different label"} · {m.input ?? "—"} in · {m.reasoning ?? "—"} reasoning · {m.buffered == null ? "No flag" : m.buffered ? "On" : "Off"}
        </div>)}
      </details>}
    </div>;
  })}</>;
}
