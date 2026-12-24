import { useSyncExternalStore } from "react";
import { SwitcherIcon } from "./SwitcherIcon";

export type RoutingResult = {
  time: string;
  requested: string;
  match?: { model: string; probability: number };
  error?: string;
};

// One session in the main window. Progress events never notify account cards.
let results: Record<string, RoutingResult> = {};
const listeners = new Set<() => void>();

export function publishResults(next: Record<string, RoutingResult>) {
  results = next;
  listeners.forEach((notify) => notify());
}

export function subscribeResults(notify: () => void) {
  listeners.add(notify);
  return () => { listeners.delete(notify); };
}

export function readResults() {
  return results;
}

export function RoutingMatch({ id, hideEmpty }: { id: string; hideEmpty?: boolean }) {
  const result = useSyncExternalStore(subscribeResults, () => results[id]);
  if (!result) return hideEmpty ? null : <small className="sw-match">Diagnostics · Not checked</small>;
  const { match, requested, time } = result;
  const mismatch = match && match.model !== requested;
  const label = match?.model.replace(/^gpt-([\d.]+)-(\w)(\w*)$/, (_, version, first, rest) =>
    `${first.toUpperCase()}${rest} ${version}`
  );
  return (
    <small className="sw-match" data-status={match ? mismatch ? "warning" : "ok" : ""}
      title={`${requested} · ${time} · ${match?.model ?? result.error}`}>
      {match ? (
        <>
          <SwitcherIcon name={mismatch ? "alert" : "check"} />
          {label} · {(match.probability * 100).toFixed(2)}%
        </>
      ) : result.error}
    </small>
  );
}
