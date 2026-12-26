import { useState } from "react";
import { invokeBackend } from "../lib/platform";
import type { RecoveryState } from "../lib/sessionRecovery";

export function SessionRecoveryPanel({ state, onDismiss }: {
  state: RecoveryState;
  onDismiss: () => void;
}) {
  const [openingId, setOpeningId] = useState<string | null>(null);
  const [openError, setOpenError] = useState<string | null>(null);
  const report = state.status === "complete" ? state.report : null;
  const unconfirmed = report?.unconfirmed ?? [];
  const notices = [...(report?.failed ?? []), ...unconfirmed];

  const openConversation = async (sessionId: string) => {
    setOpeningId(sessionId);
    setOpenError(null);
    try {
      await invokeBackend("open_codex_recovery_conversation", { sessionId });
    } catch (error) {
      setOpenError(`Could not open conversation ${sessionId}: ${String(error)}`);
    } finally {
      setOpeningId(null);
    }
  };

  return (
    <section aria-label="Conversation recovery">
      <div className="status-heading">
        <h2>Conversation recovery</h2>
        {state.status === "running" ? (
          <button onClick={() => void invokeBackend("stop_codex_session_recovery")
            .catch(error => setOpenError(String(error)))}>Stop recovery</button>
        ) : (
          <button onClick={onDismiss} aria-label="Dismiss recovery report">Dismiss</button>
        )}
      </div>
      <div role="status" aria-live="polite">
        {state.status === "running" && (
          <>
            <p>{state.progress.current_session_id
              ? `Checking ${state.progress.completed + 1} of ${state.progress.total} conversations…`
              : `${state.progress.completed} of ${state.progress.total} conversations checked…`}</p>
            <progress aria-label="Recovery progress" value={state.progress.completed} max={Math.max(1, state.progress.total)} />
            <p>Checks take up to two minutes. Queued messages may start later.</p>
          </>
        )}
        {state.status === "error" && <p className="text-red-600 dark:text-red-300">{state.message}</p>}
        {report && (
          <>
            <p>{report.resumed.length + report.skipped.length + notices.length === 0
              ? "No conversations needing recovery were found."
              : `Started continuation for ${report.resumed.length} conversation${report.resumed.length === 1 ? "" : "s"}. Skipped ${report.skipped.length}. ${report.failed.length} need attention.`}</p>
            {!!unconfirmed.length && <p className="mt-2 text-amber-700 dark:text-amber-300">Goal turn unconfirmed for {unconfirmed.length} conversation{unconfirmed.length === 1 ? "" : "s"}.</p>}
            {report.timed_out && <p className="mt-2 text-amber-700 dark:text-amber-300">The two-minute recovery limit was reached. Any pending messages and their receipts were kept; opening a conversation may start its queued continuation.</p>}
          </>
        )}
      </div>
      {!!notices.length && (
        <ul className="mt-3 max-h-72 space-y-3 overflow-y-auto">
          {notices.map((notice) => (
            <li key={notice.session_id} className="rounded-lg bg-gray-50 p-3 text-sm dark:bg-gray-800">
              <p className="break-all font-mono text-xs">{notice.session_id}</p>
              <p className="mt-1 whitespace-pre-wrap break-words text-gray-600 dark:text-gray-300">{notice.reason}</p>
              <button onClick={() => void openConversation(notice.session_id)} disabled={openingId !== null} className="mt-2 rounded-md border border-gray-300 px-3 py-1.5 font-medium hover:bg-gray-100 disabled:opacity-50 dark:border-gray-600 dark:hover:bg-gray-700">
                {openingId === notice.session_id ? "Opening…" : "Open conversation"}
              </button>
            </li>
          ))}
        </ul>
      )}
      {openError && <p role="alert" className="mt-3 break-words text-sm text-red-600 dark:text-red-300">{openError}</p>}
    </section>
  );
}
