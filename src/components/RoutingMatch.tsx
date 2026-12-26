import { useSyncExternalStore } from "react";
import { outcome, type RoutingResult } from "../lib/modelVerification";

const key = "switcher.verification.v1";
type History = Record<string, RoutingResult[]>;
function load(): History {
  try {
    const data = JSON.parse(localStorage.getItem(key) ?? "{}");
    if (data && typeof data === "object" && Object.values(data).every(rows =>
      Array.isArray(rows) && rows.every(r => r?.reports && r.requested && Number.isFinite(r.time)))) return data;
  } catch { /* History is optional. */ }
  return {};
}
let history = load();
const listeners = new Set<() => void>();
export function saveResults(next: History) {
  history = next;
  listeners.forEach(notify => notify());
  try {
    if (Object.keys(next).length) localStorage.setItem(key, JSON.stringify(next));
    else localStorage.removeItem(key);
    return true;
  } catch { return false; }
}
export function subscribeResults(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}
export function readResults() { return history; }

export function RoutingMatch({ id, hideEmpty }: { id: string; hideEmpty?: boolean }) {
  const result = useSyncExternalStore(subscribeResults, () => history[id]?.[0]);
  if (!result) return hideEmpty ? null : <small className="sw-match">Diagnostics · Not checked</small>;
  const { text, status, partial } = outcome(result);
  return <small className="sw-match" data-status={status}
    title={result.requested + " · " + new Date(result.time).toLocaleString("en-US")}>
    {text}{partial && text !== "Check failed" && " · Partial"}
  </small>;
}
