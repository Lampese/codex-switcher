import { dayKey, formatTokens } from "../lib/usageFormat";
import { createPortal } from "react-dom";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  AccountDailyUsage,
  AccountTopInvocation,
  AccountUsageStats as AccountUsageStatsInfo,
  UsageInfo,
} from "../types";
import { invokeBackend } from "../lib/platform";

interface AccountUsageStatsProps {
  chart?: HTMLDivElement | null;
  onManage: () => void;
  accountId: string;
  enabled: boolean;
  open: boolean;
  usage?: UsageInfo;
  usageLoading?: boolean;
}

function emptyStats(accountId: string, error: string): AccountUsageStatsInfo {
  return {
    account_id: accountId,
    available: false,
    source: "Codex usage stats via ChatGPT backend",
    generated_at: null,
    stats_as_of: null,
    summary: {
      lifetime_tokens: null,
      peak_daily_tokens: null,
      longest_task_seconds: null,
      current_streak_days: null,
      longest_streak_days: null,
    },
    activity: {
      fast_mode_percent: null,
      reasoning_effort: null,
      reasoning_effort_percent: null,
      skills_explored: null,
      total_skills_used: null,
      total_threads: null,
    },
    daily: [],
    top_invocations: [],
    reset_credits: null,
    error,
  };
}

let numberFormatter: Intl.NumberFormat | undefined;
let dayFormatter: Intl.DateTimeFormat | undefined;

function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "--";
  numberFormatter ??= new Intl.NumberFormat("en-US");
  return numberFormatter.format(value);
}

function formatPercent(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "--";
  return `${Math.round(value)}%`;
}

function formatDuration(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return "--";
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
}

function formatDateLabel(date: string): string {
  const parsed = new Date(`${date}T12:00:00`);
  if (Number.isNaN(parsed.getTime())) return date;
  return shortDate(parsed);
}

function shortDate(date: Date): string {
  dayFormatter ??= new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });
  return dayFormatter.format(date);
}

function formatGeneratedAt(value: string | null): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  const diff = Date.now() - date.getTime();
  if (diff < 60_000) return "just now";
  if (diff < 60 * 60_000) return `${Math.floor(diff / 60_000)}m ago`;
  if (diff < 24 * 60 * 60_000) return `${Math.floor(diff / (60 * 60_000))}h ago`;
  return shortDate(date);
}

function sumDays(daily: AccountDailyUsage[], days: number): number | null {
  const keys = new Set(Array.from({ length: days }, (_, index) => dayKey(index)));
  const total = daily.reduce((sum, day) => keys.delete(day.date) ? sum + day.tokens : sum, 0);
  return keys.size ? null : total;
}

type ActivityRange = 30 | 90 | 180 | "all";

const ACTIVITY_RANGE_OPTIONS: { value: ActivityRange; label: string }[] = [
  { value: 30, label: "30d" },
  { value: 90, label: "3 mo" },
  { value: 180, label: "6 mo" },
  { value: "all", label: "All" },
];

function activityRangeDays(range: ActivityRange, daily: AccountDailyUsage[]): number {
  if (range !== "all") return range;
  return Math.max(30, daily.length);
}

function activityRangeLabel(range: ActivityRange): string {
  switch (range) {
    case 30:
      return "Last 30 days";
    case 90:
      return "Last 3 months";
    case 180:
      return "Last 6 months";
    case "all":
      return "All reported";
  }
}

function recentDailyBars(daily: AccountDailyUsage[], range: ActivityRange) {
  if (range === "all") {
    return [...daily].sort((a, b) => a.date.localeCompare(b.date));
  }

  const byDate = new Map(daily.map((day) => [day.date, day.tokens]));
  return Array.from({ length: range }, (_, index) => {
    const date = dayKey(range - index - 1);
    return { date, tokens: byDate.get(date) ?? 0, missing: !byDate.has(date) };
  });
}

function StatTile({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div className="min-w-0 rounded-lg border border-gray-200 bg-gray-50 px-3 py-2 dark:border-gray-800 dark:bg-gray-950/50">
      <div className="truncate text-[11px] font-medium text-gray-500 dark:text-gray-400">
        {label}
      </div>
      <div className="mt-1 truncate text-sm font-semibold text-gray-900 dark:text-gray-100">
        {value}
      </div>
      {sub && (
        <div className="mt-0.5 truncate text-[11px] text-gray-500 dark:text-gray-400">
          {sub}
        </div>
      )}
    </div>
  );
}

function TokenActivity({ daily }: { daily: AccountDailyUsage[] }) {
  const [range, setRange] = useState<ActivityRange>(30);
  const [hoveredDate, setHoveredDate] = useState<string | null>(null);
  const bars = useMemo(() => recentDailyBars(daily, range), [daily, range]);
  const rangeDays = activityRangeDays(range, daily);
  const maxTokens = Math.max(1, ...bars.map((day) => day.tokens));

  if (bars.length === 0 || !daily.length) {
    return (
      <div className="flex h-14 items-center justify-center rounded-lg border border-dashed border-gray-200 text-[11px] text-gray-400 dark:border-gray-800 dark:text-gray-500">
        Daily activity unavailable
      </div>
    );
  }

  return (
    <div className="rounded-lg border border-gray-200 bg-white px-3 pb-3 pt-2 dark:border-gray-800 dark:bg-gray-950/40">
      <div className="mb-2 flex items-center justify-between text-[11px]">
        <span className="font-medium text-gray-600 dark:text-gray-300">Token activity</span>
        <div className="flex items-center gap-2">
          <span className="text-gray-400 dark:text-gray-500">{activityRangeLabel(range)}</span>
          <select
            value={range}
            onChange={(event) => {
              const value = event.target.value;
              setRange(value === "all" ? "all" : (Number(value) as ActivityRange));
            }}
            className="h-6 rounded-md border border-gray-200 bg-gray-50 px-1.5 text-[11px] text-gray-600 outline-none dark:border-gray-800 dark:bg-gray-900 dark:text-gray-300"
            aria-label="Token activity range"
          >
            {ACTIVITY_RANGE_OPTIONS.map((option) => (
              <option key={option.label} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
        </div>
      </div>
      <div
        className="relative grid h-14 grid-flow-col auto-cols-fr items-end gap-px sm:gap-1"
        onMouseLeave={() => setHoveredDate(null)}
      >
        {bars.map((day) => {
          const height = day.tokens > 0 ? Math.max(8, Math.round((day.tokens / maxTokens) * 52)) : 3;
          const missing = "missing" in day && day.missing;
          const isEmpty = day.tokens === 0;
          const maxWidth = rangeDays > 90 ? "max-w-1.5" : rangeDays > 45 ? "max-w-2" : "max-w-3";
          const isHovered = hoveredDate === day.date;
          return (
            <div
              key={day.date}
              className="relative flex h-14 items-end justify-center"
              onMouseEnter={() => setHoveredDate(day.date)}
            >
              {isHovered && (
                <div className="pointer-events-none absolute bottom-full left-1/2 z-10 mb-2 min-w-max -translate-x-1/2 rounded-md bg-gray-950 px-2 py-1 text-[11px] text-white shadow-lg dark:bg-gray-100 dark:text-gray-950">
                  {formatDateLabel(day.date)} · {missing ? "No data" : formatTokens(day.tokens)}
                </div>
              )}
              <div
                className={`w-full ${maxWidth} rounded-t transition-colors ${
                  isEmpty
                    ? "bg-gray-200 dark:bg-gray-800"
                    : "bg-blue-500 hover:bg-blue-400"
                }`}
                style={{ height, visibility: missing ? "hidden" : undefined }}
              />
            </div>
          );
        })}
      </div>
    </div>
  );
}

function DetailPanel({
  activity,
  thirtyDayTokens,
  summary,
  topInvocations,
}: {
  activity: AccountUsageStatsInfo["activity"];
  thirtyDayTokens: number | null;
  summary: AccountUsageStatsInfo["summary"];
  topInvocations: AccountTopInvocation[];
}) {
  const hasActivity =
    activity.fast_mode_percent !== null ||
    activity.reasoning_effort !== null ||
    activity.skills_explored !== null ||
    activity.total_threads !== null;
  const [open, setOpen] = useState(false);

  return (
    <details
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
      className="rounded-lg border border-gray-200 bg-gray-50 transition-colors dark:border-gray-800 dark:bg-gray-950/50"
    >
      <summary className="flex cursor-pointer list-none items-center justify-between rounded-lg px-3 py-2 text-[12px] font-semibold text-gray-700 transition-colors hover:bg-gray-100 dark:text-gray-200 dark:hover:bg-gray-900">
        More usage details
        <span className="flex h-6 w-6 items-center justify-center rounded-md bg-white text-gray-500 transition-colors dark:bg-gray-900 dark:text-gray-400">
          <svg
            className={`h-3.5 w-3.5 transition-transform ${open ? "rotate-180" : ""}`}
            viewBox="0 0 20 20"
            fill="currentColor"
            aria-hidden="true"
          >
            <path
              fillRule="evenodd"
              d="M5.23 7.21a.75.75 0 011.06.02L10 11.17l3.71-3.94a.75.75 0 111.08 1.04l-4.25 4.5a.75.75 0 01-1.08 0l-4.25-4.5a.75.75 0 01.02-1.06z"
              clipRule="evenodd"
            />
          </svg>
        </span>
      </summary>
      <div className="grid gap-3 border-t border-gray-200 p-3 dark:border-gray-800 sm:grid-cols-2">
        <div className="grid grid-cols-3 gap-2 sm:col-span-2">
          <StatTile label="Last 30 days" value={formatTokens(thirtyDayTokens)} sub="reported" />
          <StatTile label="Longest task" value={formatDuration(summary.longest_task_seconds)} />
          <StatTile label="Longest streak" value={`${formatNumber(summary.longest_streak_days)} days`} />
        </div>

        {hasActivity && (
          <div className="space-y-1.5">
            <div className="mb-1 text-[11px] font-semibold text-gray-600 dark:text-gray-300">
              Activity insights
            </div>
            <div className="flex justify-between gap-2 text-[11px]">
              <span className="text-gray-500 dark:text-gray-400">Fast mode</span>
              <span className="text-gray-800 dark:text-gray-100">{formatPercent(activity.fast_mode_percent)}</span>
            </div>
            <div className="flex justify-between gap-2 text-[11px]">
              <span className="text-gray-500 dark:text-gray-400">Reasoning</span>
              <span className="text-gray-800 dark:text-gray-100">
                {activity.reasoning_effort ?? "--"}
                {activity.reasoning_effort_percent !== null && ` · ${formatPercent(activity.reasoning_effort_percent)}`}
              </span>
            </div>
            <div className="flex justify-between gap-2 text-[11px]">
              <span className="text-gray-500 dark:text-gray-400">Skills explored</span>
              <span className="text-gray-800 dark:text-gray-100">{formatNumber(activity.skills_explored)}</span>
            </div>
            <div className="flex justify-between gap-2 text-[11px]">
              <span className="text-gray-500 dark:text-gray-400">Total threads</span>
              <span className="text-gray-800 dark:text-gray-100">{formatNumber(activity.total_threads)}</span>
            </div>
          </div>
        )}

        {topInvocations.length > 0 && (
          <div className="space-y-1.5">
            <div className="mb-1 text-[11px] font-semibold text-gray-600 dark:text-gray-300">
              Most used plugins
            </div>
            {topInvocations.slice(0, 5).map((invocation) => (
              <InvocationRow
                key={`${invocation.kind}-${invocation.display_name}-${invocation.usage_count}`}
                invocation={invocation}
              />
            ))}
          </div>
        )}
      </div>
    </details>
  );
}

function InvocationRow({ invocation }: { invocation: AccountTopInvocation }) {
  const prefix = invocation.kind === "plugin" ? "@" : "$";
  return (
    <div className="flex items-center justify-between gap-2 text-[11px]">
      <span className="min-w-0 truncate text-gray-700 dark:text-gray-200">
        {prefix}{invocation.display_name}
      </span>
      <span className="shrink-0 text-gray-500 dark:text-gray-400">
        {formatNumber(invocation.usage_count)} runs
      </span>
    </div>
  );
}

export function UsageChart({ stats, enabled, onManage }: {
  stats: Pick<AccountUsageStatsInfo, "available" | "daily" | "error"> | null;
  enabled: boolean;
  onManage: () => void;
}) {
  const [days, setDays] = useState(7);
  const [pinned, setPinned] = useState<number | null>(null);
  const [preview, setPreview] = useState<number | null>(null);
  const [compare, setCompare] = useState(false);
  const history = useMemo(() => {
    if (!stats?.available || !stats.daily.length) return null;
    const amounts = new Map(stats.daily.map(day => [day.date, day.tokens]));
    const dates = Array.from({ length: days * 2 }, (_, i) => dayKey(days * 2 - i - 1));
    const values = dates.map(date => amounts.get(date));
    function sum(start: number, count: number) {
      let total = 0, reported = 0;
      for (let i = start; i < start + count; i++) {
        const value = values[i];
        if (value == null) continue;
        total += value;
        reported++;
      }
      return { tokens: reported ? total : null, reported };
    }
    const step = days === 7 ? 1 : 5;
    const bars = Array.from({ length: days / step }, (_, i) => {
      const start = days + i * step;
      const label = formatDateLabel(dates[start]);
      const span = step === 1 ? label : label + " – " + formatDateLabel(dates[start + step - 1]);
      const current = sum(start, step);
      const previous = sum(start - days, step);
      return { label, span, ...current, prior: previous.reported === step ? previous.tokens : null };
    });
    const { tokens: total, reported } = sum(days, days);
    if (total === null) return null;
    const previous = sum(0, days);
    const change = reported === days && previous.reported === days && previous.tokens
      ? Math.round((total / previous.tokens - 1) * 100) : null;
    const lastReported = bars.reduce((last, bar, i) => bar.tokens === null ? last : i, 0);
    const latest = bars.reduce((last, bar, i) => bar.tokens ? i : last, lastReported);
    return { bars, total, reported, change, latest, step };
  }, [stats, days]);
  const { bars, total, reported, change, latest, step } = history ??
    { bars: [], total: 0, reported: 0, change: null, latest: 0, step: 1 };
  const hasPrior = bars.some(b => b.prior !== null);
  const comparing = compare && hasPrior;
  const peak = Math.max(4, ...bars.map(b => Math.max(b.tokens ?? 0, comparing ? b.prior ?? 0 : 0)));
  const unit = 10 ** Math.floor(Math.log10(peak / 4));
  const max = 4 * Math.ceil(peak / (4 * unit)) * unit;
  const index = preview ?? pinned ?? latest;
  const selected = bars[index];
  const describe = (value: number | null) => value === null ? "no data" : formatNumber(value) + " tokens";

  return <>
    <div className="dash-split">
      <h2>Usage</h2>
      <select aria-label="Usage period" value={days} onChange={e => {
        setDays(Number(e.target.value));
        setPinned(null);
        setPreview(null);
      }}>
        <option value="7">7 days</option>
        <option value="30">30 days</option>
      </select>
    </div>
    {!history ? (
      <div className="dash-empty">
        <p>{!enabled ? "Token history is unavailable for API keys." : !stats ? "Waiting for usage data…" : stats.error || "No daily usage reported yet."}</p>
        <button onClick={onManage}>Manage account</button>
      </div>
    ) : <>
      <div className="dash-summary">
        {!change ? `${formatTokens(total)} tokens used`
          : `You used ${Math.abs(change)}% ${change < 0 ? "fewer" : "more"} tokens`}
        <small>{reported < days ? `Data for ${reported} of ${days} days` : change === null ? `in the last ${days} days` : change === 0 ? "about the same as last period" :
          days === 7 ? "than last week" : "than the previous 30 days"}</small>
      </div>
      <div className="dash-legend">
        <span>{days === 7 ? "Daily" : "5-day totals"}</span>
        {hasPrior && <button aria-pressed={comparing} onClick={() => setCompare(!comparing)}
          title="Compare with the previous period">{comparing ? "Previous period" : "Compare"}</button>}
      </div>
      <div className="dash-graph" data-compare={comparing} role="group"
        aria-label={comparing ? "Token usage compared with previous period" : "Token usage"}
        onPointerLeave={() => setPreview(null)}>
        {[0, 25, 50, 75, 100].map(tick => (
          <span className="dash-tick" key={tick} style={{ bottom: tick + "%" }}>
            <span>{formatTokens(Math.round(max * tick / 100))}</span>
          </span>
        ))}
        {bars.map((bar, i) => {
          const coverage = bar.reported && bar.reported < step ? ` (${bar.reported}/${step} days)` : "";
          const label = `${bar.span} · ${describe(bar.tokens)}${coverage} · Previous period ${describe(bar.prior)}`;
          return <button key={i} className="dash-day" aria-pressed={i === (pinned ?? latest)}
            data-preview={i === index} aria-label={label} title={label}
            onPointerEnter={() => setPreview(i)}
            onClick={() => { setPinned(i); setPreview(null); }}
            onFocus={e => { if (e.currentTarget.matches(":focus-visible")) setPreview(i); }}
            onBlur={() => setPreview(null)}
            onKeyDown={e => {
              if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
              e.preventDefault();
              const next = (i + (e.key === "ArrowRight" ? 1 : -1) + bars.length) % bars.length;
              setPinned(next);
              e.currentTarget.parentElement?.querySelectorAll("button")[next].focus();
            }}>
            {comparing && <span className="dash-prior" style={{ height: bar.prior ? `max(2px, ${bar.prior / max * 100}%)` : 0 }} />}
            {bar.tokens === null ? <span className="dash-missing" /> :
              <span className="dash-fill" style={{ height: bar.tokens ? `max(2px, ${bar.tokens / max * 100}%)` : 0 }}>
                {i === index && bar.tokens / max > .15 && <><i/><i/><i/></>}
              </span>}
            <small>{bar.label}</small>
          </button>;
        })}
      </div>
      <div className="dash-readout" aria-live="polite">
        <span>{selected.span}</span>
        <b>{selected.tokens === null ? "No data" : formatTokens(selected.tokens)}</b>
        {selected.reported > 0 && selected.reported < step && <span>{selected.reported}/{step} days</span>}
        {comparing && selected.reported === step && selected.prior !== null && <span>vs {formatTokens(selected.prior)}</span>}
      </div>
    </>}
  </>;
}

export function AccountUsageStats({
  chart,
  onManage,
  accountId,
  enabled,
  open,
  usage,
  usageLoading = false,
}: AccountUsageStatsProps) {
  const [stats, setStats] = useState<AccountUsageStatsInfo | null>(null);
  const [loading, setLoading] = useState(false);
  const requestSeq = useRef(0);
  const backgroundInFlight = useRef(false);
  const lastObservedUsage = useRef<UsageInfo | undefined>(usage);

  const loadStats = useCallback(async (background = false) => {
    if (background && backgroundInFlight.current) return;
    const requestId = ++requestSeq.current;

    if (!enabled) {
      if (background) return;
      const next = emptyStats(accountId, "Usage stats are available for ChatGPT accounts only.");
      setStats(next);
      setLoading(false);
      return;
    }

    if (background) {
      backgroundInFlight.current = true;
    } else {
      setLoading(true);
    }
    try {
      const next = await invokeBackend<AccountUsageStatsInfo>("get_account_usage_stats", {
        accountId,
      });
      if (requestId !== requestSeq.current) return;
      if (background && (!next.available || next.error)) {
        setStats(previous => previous?.available ? previous : next);
        return;
      }
      setStats(next);
    } catch (err) {
      if (requestId !== requestSeq.current) return;
      const next = emptyStats(accountId, err instanceof Error ? err.message : String(err));
      setStats(previous => background && previous?.available ? previous : next);
    } finally {
      if (background) {
        backgroundInFlight.current = false;
      } else if (requestId === requestSeq.current) {
        setLoading(false);
      }
    }
  }, [accountId, enabled]);

  useEffect(() => {
    requestSeq.current += 1;
    // Also a card that opens with a known usage, after another tab, loads its stats
    lastObservedUsage.current = undefined;
    backgroundInFlight.current = false;
    setStats(null);
    setLoading(false);
  }, [accountId]);

  useEffect(() => {
    if (!enabled || (!open && !chart) || usageLoading || !usage || usage.error) return;
    if (usage === lastObservedUsage.current) return;
    lastObservedUsage.current = usage;
    void loadStats(true);
  }, [enabled, loadStats, chart, open, usage, usageLoading]);

  if (!open && !chart) return null;

  const currentStats = stats?.account_id === accountId ? stats : null;
  const overview = chart && createPortal(
    <UsageChart stats={currentStats ?? (usage?.error ? emptyStats(accountId, "Usage unavailable. Check account details.") : null)} enabled={enabled} onManage={onManage} />, chart
  );
  if (!open) return overview;
  const generatedAt = currentStats ? formatGeneratedAt(currentStats.generated_at) : "";
  const todayTokens = currentStats ? sumDays(currentStats.daily, 1) : null;
  const sevenDayTokens = currentStats ? sumDays(currentStats.daily, 7) : null;
  const thirtyDayTokens = currentStats ? sumDays(currentStats.daily, 30) : null;

  return (
    <>{overview}
    <div className="sw-wide border-t border-gray-200 pt-3 dark:border-gray-800">
      <div>
        <div className="mb-3 flex items-center justify-between gap-3">
          <p className="truncate text-[11px] text-gray-500 dark:text-gray-400">
            {currentStats?.stats_as_of ? `Stats as of ${currentStats.stats_as_of}` : currentStats?.source ?? "ChatGPT backend"}
            {generatedAt && ` · updated ${generatedAt}`}
          </p>
          <button
            onClick={() => void loadStats()}
            disabled={loading || !enabled}
            className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-gray-100 text-gray-600 transition-colors hover:bg-gray-200 disabled:opacity-50 dark:bg-gray-800 dark:text-gray-300 dark:hover:bg-gray-700"
            title="Refresh usage stats"
          >
            <span className={loading ? "inline-block animate-spin" : ""}>↻</span>
          </button>
        </div>

        {loading && !currentStats ? (
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
            {[0, 1, 2, 3, 4].map((item) => (
              <div key={item} className="h-16 animate-pulse rounded-lg bg-gray-100 dark:bg-gray-800" />
            ))}
          </div>
        ) : currentStats?.available ? (
          <div className="space-y-3">
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
              <StatTile label="Lifetime" value={formatTokens(currentStats.summary.lifetime_tokens)} sub="tokens" />
              <StatTile label="Today" value={formatTokens(todayTokens)} sub="reported" />
              <StatTile label="Last 7 days" value={formatTokens(sevenDayTokens)} sub="reported" />
              <StatTile label="Current streak" value={`${formatNumber(currentStats.summary.current_streak_days)} days`} />
              <StatTile label="Peak day" value={formatTokens(currentStats.summary.peak_daily_tokens)} sub="tokens" />
            </div>

            <TokenActivity daily={currentStats.daily} />

            <DetailPanel
              activity={currentStats.activity}
              thirtyDayTokens={thirtyDayTokens}
              summary={currentStats.summary}
              topInvocations={currentStats.top_invocations}
            />
          </div>
        ) : (
          <div className="rounded-lg border border-dashed border-gray-200 px-3 py-3 text-xs text-gray-500 dark:border-gray-800 dark:text-gray-400">
            {currentStats?.error ?? "Usage stats unavailable."}
          </div>
        )}
      </div>
    </div>
    </>
  );
}
