import { useEffect, useLayoutEffect, useRef, useState } from "react";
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
  timerError?: string | null;
  timerEnabled: boolean;
  timerRunning: boolean;
  timerTimes: string[];
  onTimerEnabledChange: (enabled: boolean) => void;
  onTimerTimesChange: (times: string[]) => void | Promise<boolean>;
}

const BUTTON =
  "min-h-9 w-full md:w-auto rounded-lg px-1 py-1 min-[540px]:px-2 sm:px-3 text-sm min-[480px]:max-[540px]:text-xs font-medium transition-colors disabled:opacity-50";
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
  timerError,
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
  const triggerRef = useRef<HTMLButtonElement>(null);
  const repeated = timerTimes.includes(draft);
  const panelRef = useRef<HTMLDivElement>(null);

  // The toolbar wraps on small windows. Measure its real edge, and keep the
  // time input reachable even with a long list or an on-screen keyboard.
  useLayoutEffect(() => {
    const panel = panelRef.current;
    if (!panel || !isTimerOpen) return;
    const viewport = window.visualViewport;
    const fit = () => {
      const anchor = panel.offsetParent?.getBoundingClientRect();
      if (!anchor) return;
      const top = viewport?.offsetTop ?? 0;
      const below = top + (viewport?.height ?? window.innerHeight) - anchor.bottom;
      const above = anchor.top - top;
      const flip = below < 200 && above > below;
      panel.style.top = flip ? "auto" : "100%";
      panel.style.bottom = flip ? "100%" : "auto";
      panel.style.maxHeight = `min(22rem, ${Math.max(80, (flip ? above : below) - 16)}px)`;
    };
    fit();
    window.addEventListener("resize", fit);
    window.addEventListener("scroll", fit);
    viewport?.addEventListener("resize", fit);
    return () => {
      window.removeEventListener("resize", fit);
      window.removeEventListener("scroll", fit);
      viewport?.removeEventListener("resize", fit);
    };
  }, [isTimerOpen]);

  useEffect(() => {
    if (!isTimerOpen) return;

    const handleClickOutside = (event: MouseEvent) => {
      if (!timerRef.current?.contains(event.target as Node)) setIsTimerOpen(false);
    };

    const handleKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setIsTimerOpen(false);
      triggerRef.current?.focus();
    };
    document.addEventListener("mousedown", handleClickOutside);
    document.addEventListener("keydown", handleKey);
    return () => {
      document.removeEventListener("mousedown", handleClickOutside);
      document.removeEventListener("keydown", handleKey);
    };
  }, [isTimerOpen]);

  const addTime = async () => {
    if (timerDisabled || repeated) return;
    const [time] = normalizeTimedWarmupTimes([draft]);
    if (!time) return;
    const saved = await onTimerTimesChange(normalizeTimedWarmupTimes([...timerTimes, time]));
    if (saved !== false) setDraft(current => current === draft ? "" : current);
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
          ref={triggerRef}
          aria-expanded={isTimerOpen}
          disabled={timerDisabled && !isTimerOpen}
          className={`${BUTTON} ${timerEnabled && timerTimes.length > 0 ? ON : OFF}`}
          title={t("Warm up at set times")}
        >
          {timerRunning ? t("Timed warming...")
            : nextTime ? t("Timed: {0}", formatScheduleTime(nextTime))
            : timerEnabled ? t("Set a time") : t("Timed: off")}
        </button>
        {isTimerOpen && (
          <div
            ref={panelRef}
            className="absolute left-0 min-[480px]:left-auto min-[480px]:right-0 z-50 my-2 flex w-64 flex-col overflow-y-auto overscroll-contain rounded-lg border border-gray-200 bg-white p-3 shadow-lg dark:border-gray-700 dark:bg-gray-900 [@media(max-height:24rem)]:py-1.5"
          >
            <label className="flex items-center justify-between text-sm font-medium text-gray-800 dark:text-gray-100">
              <span>
                {t("Timed warm-up")}
                {timerTimes.length > 1 && <span aria-hidden="true" className="ml-1.5 text-xs text-gray-500 dark:text-gray-400">({timerTimes.length})</span>}
              </span>
              <input
                type="checkbox"
                checked={timerEnabled}
                disabled={timerDisabled}
                onChange={(e) => onTimerEnabledChange(e.target.checked)}
                className="h-4 w-4 accent-emerald-600"
              />
            </label>
            {hostSchedule && (
              <p className="mt-1 flex flex-wrap items-baseline gap-x-1.5 text-xs text-gray-600 dark:text-gray-300">
                <span>{t("Host time")}</span>
                <span className="whitespace-nowrap tabular-nums">{formatScheduleTime(hostSchedule.hostTime)}</span>
                <span className="whitespace-nowrap">{hostSchedule.timeZone}</span>
              </p>
            )}
            {timerError && <p role="alert" className="mt-2 shrink-0 text-xs text-red-700 dark:text-red-300">{timerError}</p>}
            {legacyTimes.length > 0 && (
              <button type="button" className="mt-2 max-h-20 shrink-0 overflow-y-auto text-left text-xs text-blue-700 underline dark:text-blue-300" disabled={timerDisabled} onClick={() => onTimerTimesChange(legacyTimes)}>
                {t("Use previous times ({0})", legacyTimes.map(time => formatScheduleTime(time)).join(", "))}
              </button>
            )}
            <div className="mt-2 min-h-8 space-y-1 overflow-y-auto">
              {timerTimes.length === 0 ? (
                <p className="text-xs text-gray-600 dark:text-gray-300">
                  {timerEnabled ? t("Add a time to begin.") : t("No times added yet.")}
                </p>
              ) : (
                timerTimes.map((time) => (
                  <div
                    key={time}
                    className="flex items-center justify-between rounded-md bg-gray-50 px-2 py-1 text-sm dark:bg-gray-800"
                  >
                    <span className="tabular-nums text-gray-800 dark:text-gray-100">{formatScheduleTime(time)}</span>
                    <button
                      type="button"
                      disabled={timerDisabled}
                      onClick={() => onTimerTimesChange(timerTimes.filter((entry) => entry !== time))}
                      aria-label={t("Remove {0}", formatScheduleTime(time))}
                      className="h-6 w-6 rounded text-gray-500 transition-colors hover:text-red-600 dark:text-gray-400 dark:hover:text-red-300"
                      title={t("Remove {0}", formatScheduleTime(time))}
                    >
                      ✕
                    </button>
                  </div>
                ))
              )}
            </div>
            <div className="mt-2 flex shrink-0 items-center gap-2">
              <input
                type="time"
                aria-label={t("Warm-up time")}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void addTime();
                }}
                className="h-8 min-w-0 flex-1 rounded-md border border-gray-300 bg-white px-2 text-sm text-gray-800 dark:border-gray-600 dark:bg-gray-800 dark:text-gray-100"
              />
              <button
                type="button"
                onClick={addTime}
                disabled={!draft || repeated || timerDisabled}
                className="h-8 rounded-md bg-gray-900 px-3 text-xs font-semibold text-white transition-colors hover:bg-gray-800 disabled:opacity-50 dark:bg-gray-100 dark:text-gray-900 dark:hover:bg-white"
              >
                {t("Add")}
              </button>
            </div>
            {repeated && <p role="status" className="mt-1 text-xs text-gray-600 dark:text-gray-300">{t("This time is already scheduled.")}</p>}
          </div>
        )}
      </div>
    </>
  );
}
