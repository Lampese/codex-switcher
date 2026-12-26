import { useRef, useState } from "react";
import { getTimedWarmupLabel, normalizeTimedWarmupTimes } from "../lib/autoWarmup";
import { SwitcherIcon } from "./SwitcherIcon";

interface WarmupActionsProps {
  warmingAll: boolean;
  warmupDisabled: boolean;
  onWarmupAll: () => void;
  /** There is only one account to warm up. */
  isSingle?: boolean;
  autoLabel: string;
  autoEnabled: boolean;
  autoDisabled: boolean;
  autoTitle: string;
  onToggleAuto: () => void;
  timerEnabled: boolean;
  timerRunning: boolean;
  timerTimes: string[];
  onTimerEnabledChange: (enabled: boolean) => void;
  onTimerTimesChange: (times: string[]) => void;
}

/** Warm-up buttons of the selected provider. */
export function WarmupActions({
  warmingAll,
  warmupDisabled,
  onWarmupAll,
  isSingle = false,
  autoLabel,
  autoEnabled,
  autoDisabled,
  autoTitle,
  onToggleAuto,
  timerEnabled,
  timerRunning,
  timerTimes,
  onTimerEnabledChange,
  onTimerTimesChange,
}: WarmupActionsProps) {
  const timer = useRef<HTMLDialogElement>(null);
  const [draft, setDraft] = useState("");
  const [time] = normalizeTimedWarmupTimes([draft]);
  const canAdd = !!time && !timerTimes.includes(time);

  return (
    <>
      {!isSingle && (
        <div className="control-auto">
          <span className="setting-update" title={autoLabel}><SwitcherIcon name="bolt" />Auto warm-up</span>
          <button role="switch" aria-label="Auto warm-up for all accounts" aria-checked={autoEnabled}
            className="dash-toggle" disabled={autoDisabled} onClick={onToggleAuto} title={autoTitle} />
        </div>
      )}
      <div className="control-actions">
        {!isSingle && (
          <button onClick={onWarmupAll} disabled={warmingAll || warmupDisabled} title="Warm up all accounts">
            <SwitcherIcon name="bolt" />{warmingAll ? "Warming…" : "Warm up all"}
          </button>
        )}
        <button onClick={() => timer.current?.showModal()} aria-haspopup="dialog"
          data-active={timerEnabled && timerTimes.length > 0} title="Warm up at set times">
          <SwitcherIcon name="clock" />{getTimedWarmupLabel(timerEnabled, timerTimes, timerRunning)}
        </button>
        <dialog ref={timer} className="timer-dialog" aria-labelledby="timer-title"
          onClick={event => { if (event.target === event.currentTarget) timer.current?.close(); }}>
          <div className="sw-dialog-title">
            <h2 id="timer-title">Timed warm-up</h2>
            <button aria-label="Close timed warm-up" onClick={() => timer.current?.close()}>✕</button>
          </div>
          <div className="timer-content">
            <div className="control-auto">
              <strong className="setting-update"><SwitcherIcon name="clock" />Enable schedule</strong>
              <button role="switch" aria-label="Enable schedule" aria-checked={timerEnabled}
                className="dash-toggle" onClick={() => onTimerEnabledChange(!timerEnabled)} />
            </div>
            <p>Runs daily at the selected times in your local time zone.</p>
            <form onSubmit={event => {
              event.preventDefault();
              if (!canAdd) return;
              onTimerTimesChange(normalizeTimedWarmupTimes([...timerTimes, time]));
              setDraft("");
            }}>
              <input type="time" aria-label="Warm-up time" value={draft} onChange={event => setDraft(event.target.value)} />
              <button className="sw-primary" disabled={!canAdd}><SwitcherIcon name="plus" />Add time</button>
            </form>
            {!timerTimes.length && <p>No times added yet.</p>}
            {timerTimes.map(entry => (
              <div className="timer-entry" key={entry}>
                <span>{entry}</span>
                <button aria-label={`Remove ${entry}`} title={`Remove ${entry}`}
                  onClick={() => onTimerTimesChange(timerTimes.filter(item => item !== entry))}>
                  <SwitcherIcon name="trash" />
                </button>
              </div>
            ))}
          </div>
        </dialog>
      </div>
    </>
  );
}
