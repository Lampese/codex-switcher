import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import { formatScheduleTime } from "../lib/clockFormat";
import { nextWarmupTime, normalizeTimedWarmupTimes, readTimedWarmupTimes } from "../lib/autoWarmup";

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
  hostSchedule?: { hostTime: string; timeZone: string };
  timerDisabled?: boolean;
  timerEnabled: boolean;
  timerRunning: boolean;
  timerTimes: string[];
  onTimerEnabledChange: (enabled: boolean) => void;
  onTimerTimesChange: (times: string[]) => void;
}

const BUTTON =
  "min-h-9 w-full md:w-auto rounded-lg px-1 py-1 min-[540px]:px-2 sm:px-3 text-sm font-medium transition-colors disabled:opacity-50";
const OFF =
  "bg-gray-100 text-gray-700 hover:bg-gray-200 dark:bg-gray-800 dark:text-gray-200 dark:hover:bg-gray-700";
const ON =
  "bg-emerald-50 text-emerald-700 hover:bg-emerald-100 dark:bg-emerald-900/30 dark:text-emerald-300 dark:hover:bg-emerald-900/50";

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
  hostSchedule,
  timerDisabled,
  timerRunning,
  timerTimes,
  onTimerEnabledChange,
  onTimerTimesChange,
}: WarmupActionsProps) {
  const [isTimerOpen, setIsTimerOpen] = useState(false);
  const [draft, setDraft] = useState("");
  const legacyTimes = hostSchedule && isTimerOpen && !timerTimes.length ? readTimedWarmupTimes() : [];
  const nextTime = timerEnabled ? nextWarmupTime(timerTimes, hostSchedule?.hostTime) : undefined;
  const timerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!isTimerOpen) return;

    const handleClickOutside = (event: MouseEvent) => {
      if (!timerRef.current?.contains(event.target as Node)) setIsTimerOpen(false);
    };

    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, [isTimerOpen]);

  const addTime = () => {
    const [time] = normalizeTimedWarmupTimes([draft]);
    if (!time) return;
    onTimerTimesChange(normalizeTimedWarmupTimes([...timerTimes, time]));
    setDraft("");
  };

  return (
    <>
      <button
        type="button"
        onClick={onWarmupAll}
        disabled={warmingAll || warmupDisabled}
        className={`${BUTTON} bg-amber-50 text-amber-700 hover:bg-amber-100 dark:bg-amber-900/20 dark:text-amber-300 dark:hover:bg-amber-900/40`}
        title={warmingAll
          ? (isSingle ? t("Warming this account") : t("Warming all accounts"))
          : (isSingle ? t("Warm up this account") : t("Warm up all accounts"))}
      >
        <span className={warmingAll ? "animate-pulse" : ""}>{isSingle ? t("⚡ Warm up") : t("⚡ Warm up all")}</span>
      </button>
      <button
        type="button"
        onClick={onToggleAuto}
        disabled={autoDisabled}
        aria-pressed={autoEnabled}
        className={`${BUTTON} ${autoEnabled ? ON : OFF}`}
        title={autoTitle}
      >
        {autoLabel}
      </button>
      <div className="min-[480px]:relative" ref={timerRef}>
        <button
          type="button"
          onClick={() => setIsTimerOpen((prev) => !prev)}
          aria-expanded={isTimerOpen}
          disabled={timerDisabled}
          className={`${BUTTON} ${timerEnabled && timerTimes.length > 0 ? ON : OFF}`}
          title={t("Warm up at set times")}
        >
          {timerRunning ? t("Timed warming...") : nextTime ? t("Timed: {0}", formatScheduleTime(nextTime)) : t("Timed: off")}
        </button>
        {isTimerOpen && (
          <div className="absolute left-0 min-[480px]:left-auto min-[480px]:right-0 z-50 mt-2 max-h-[min(22rem,calc(100dvh-14rem))] min-h-28 w-64 overflow-y-auto overscroll-contain rounded-lg border border-gray-200 bg-white p-3 shadow-lg dark:border-gray-700 dark:bg-gray-900">
            <label className="flex items-center justify-between text-sm font-medium text-gray-800 dark:text-gray-100">
              <span>{t("Timed warm-up")}</span>
              <input
                type="checkbox"
                checked={timerEnabled}
                disabled={timerDisabled}
                onChange={(e) => onTimerEnabledChange(e.target.checked)}
                className="h-4 w-4 accent-emerald-600"
              />
            </label>
            {hostSchedule && (
              <p className="mt-1 text-xs text-gray-500 dark:text-gray-400">
                {t("Runs on the host at the selected times ({0}).", hostSchedule.timeZone)}
              </p>
            )}
            {legacyTimes.length > 0 && (
              <button className="mt-2 text-xs underline" disabled={timerDisabled} onClick={() => onTimerTimesChange(legacyTimes)}>
                {t("Use previous times ({0})", legacyTimes.join(", "))}
              </button>
            )}
            <div className="mt-3 space-y-1">
              {timerTimes.length === 0 ? (
                <p className="text-xs italic text-gray-400 dark:text-gray-500">{t("No times added yet.")}</p>
              ) : (
                timerTimes.map((time) => (
                  <div
                    key={time}
                    className="flex items-center justify-between rounded-md bg-gray-50 px-2 py-1 text-sm dark:bg-gray-800"
                  >
                    <span className="font-mono text-gray-800 dark:text-gray-100">{formatScheduleTime(time)}</span>
                    <button
                      type="button"
                      disabled={timerDisabled}
                      onClick={() => onTimerTimesChange(timerTimes.filter((entry) => entry !== time))}
                      className="text-gray-400 transition-colors hover:text-red-500"
                      title={t("Remove {0}", formatScheduleTime(time))}
                    >
                      ✕
                    </button>
                  </div>
                ))
              )}
            </div>
            <div className="mt-3 flex items-center gap-2">
              <input
                type="time"
                aria-label={t("Warm-up time")}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") addTime();
                }}
                className="h-8 flex-1 rounded-md border border-gray-300 bg-white px-2 text-sm text-gray-800 dark:border-gray-600 dark:bg-gray-800 dark:text-gray-100"
              />
              <button
                type="button"
                onClick={addTime}
                disabled={!draft || timerDisabled}
                className="h-8 rounded-md bg-gray-900 px-3 text-xs font-semibold text-white transition-colors hover:bg-gray-800 disabled:opacity-50 dark:bg-black dark:hover:bg-neutral-900"
              >
                {t("Add")}
              </button>
            </div>
          </div>
        )}
      </div>
    </>
  );
}
