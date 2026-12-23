import assert from "node:assert/strict";
import test from "node:test";
import {
  automaticUsageAccounts,
  checkQuotaAutoSwitch,
  createAccountUsageReader,
  type AuthFailureObservation,
  applyAccountMetadata,
  createAccountCatalogue,
  type SwitchOutcome,
  observeAccountUsage,
  type AutoSwitchPool,
  quotaState,
  readAutoSwitchEnabled,
  runAutomaticDesktopSwitch,
} from "../src/lib/quotaAutoSwitch.ts";
import type { RecoveryProgress, RecoveryState } from "../src/lib/sessionRecovery.ts";
import type { AccountInfo, CodexProcessInfo, UsageInfo } from "../src/types/index.ts";

const account = (id: string, api = false) => ({
  id, auth_mode: api ? "api_key" : "chat_g_p_t",
  credential_revision: api ? null : `revision-${id}`,
  last_used_at: null,
} as AccountInfo);
const usage = (primary: number | null, secondary: number | null = 0, extra = {}) => ({
  primary_used_percent: primary, secondary_used_percent: secondary, error: null, ...extra,
} as UsageInfo);

test("only confirmed exhausted quota triggers; unknown values and credits remain safe", () => {
  assert.equal(readAutoSwitchEnabled(), false);
  for (const value of [usage(100), usage(0, 100), usage(101)]) assert.equal(quotaState(value), "exhausted");
  for (const value of [usage(99.9), usage(0), usage(100, 100, { has_credits: true }), usage(100, 100, { unlimited_credits: true })]) assert.equal(quotaState(value), "available");
  for (const value of [usage(null, null), usage(NaN), usage(-1), usage(0, null, { secondary_window_minutes: 100 }), usage(100, 0, { error: "offline" })]) assert.equal(quotaState(value), "unknown");
});

function fixture(options: {
  quotas?: Record<string, UsageInfo>;
  targetUsage?: (index: number) => UsageInfo;
  duringUsage?: (id: string) => Promise<void>;
  displayed?: (id: string) => AccountInfo;
  desktop?: ReturnType<typeof desktopFixture>;
  sourceUsage?: (index: number) => UsageInfo;
  usageErrors?: Record<string, string | Error>;
  activeId?: string | null;
  candidateLastUsedAt?: string;
  allowQuotaSwitch?: boolean;
  running?: boolean;
  processCount?: number;
  desktopCount?: number;
  activeCount?: number;
  unsupported?: boolean;
  changed?: boolean;
  generationChanged?: boolean;
  processBlocker?: string;
  reset?: boolean;
  cancel?: boolean;
  cancelDuringUsage?: string;
  beforePreflight?: () => Promise<void>;
  fail?: boolean;
} = {}) {
  const calls: string[] = [];
  const switched: string[] = [];
  let activeReads = 0;
  let sourceReads = 0;
  let targetReads = 0;
  let attempts = 0;
  let now = 0;
  let cancelled = false;
  const pool: AutoSwitchPool = new Map();
  const observation: AuthFailureObservation = { current: null };
  const invoke = async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
    calls.push(`${command}:${args?.accountId ?? ""}`);
    let value: unknown;
    const activeId = options.activeId === undefined ? "source" : options.activeId;
    if (command === "get_auto_switch_source") {
      const read = activeReads++;
      const id = options.changed && read > 0 ? "other" : activeId;
      value = id && { account: account(id, id === "api"), terminal_auth_failure: false,
        live_revision: options.generationChanged && read > 0 ? "different-live" : `live-${id}`,
      };
    }
    else if (command === "list_accounts") {
      value = [account("before"), account("source"), account("api", true), account("bad"), {
        ...account("next"),
        last_used_at: options.candidateLastUsedAt ?? null,
      }];
    }
    else if (command === "get_usage") {
      const id = args!.accountId as string;
      await options.duringUsage?.(id);
      if (id === "next" && options.targetUsage) return options.targetUsage(targetReads++) as T;
      if (options.cancelDuringUsage === id) cancelled = true;
      if (options.usageErrors && id in options.usageErrors) throw options.usageErrors[id];
      if (id === "bad") throw new Error("Expired credentials");
      value = (id === activeId && options.sourceUsage ? options.sourceUsage(sourceReads++) : options.quotas?.[id]) ??
        (id === activeId ? usage(options.reset && sourceReads++ > 0 ? 0 : 100) : usage(0));
    } else if (command === "check_codex_processes") {
      const count = options.processCount ?? (options.running ? 1 : 0);
      value = { count, can_switch: count === 0 && !options.processBlocker, blocked_reason: options.processBlocker ?? null };
    } else if (command === "get_codex_reopen_info") {
      value = {
        supported: !options.unsupported,
        desktop_count: options.desktopCount ?? (options.unsupported ? 0 : 1),
        active_count: options.activeCount ?? options.processCount ?? (options.running ? 1 : 0),
      };
    } else if (command === "preflight_auto_switch") {
      await options.beforePreflight?.();
      assert.equal(typeof args?.expectedSourceRevision, "string");
      assert.equal(typeof args?.expectedTargetRevision, "string");
    } else throw new Error(command);
    return value as T;
  };
  const reader = createAccountUsageReader({
    context: () => ({ pool, mounted: true, observation }),
    resolveAccount: options.displayed ?? (() => undefined),
    removalVersion: () => 0,
    started: () => {},
    published: () => {},
    discarded: () => {},
    fromError: (_, error) => usage(null, null, { error: error instanceof Error ? error.message : String(error) }),
    now: () => now,
  });
  const readCard = (id: string, data: UsageInfo) =>
    reader(account(id), async <T>() => data as T, () => false, false);
  const run = () => checkQuotaAutoSwitch({
    invoke,
    pool, observation,
    active: () => !options.cancel && !cancelled,
    readUsage: reader,
    onAttempt: () => { attempts++; },
    now: () => now,
    allowQuotaSwitch: options.allowQuotaSwitch,
    cancelled: () => !!options.cancel || cancelled,
    switchAccount: async (target, selection, reopen, _reason, validate) => {
      if (options.desktop) {
        options.desktop.options.accountId = target.id;
        options.desktop.options.validate = validate;
        return options.desktop.run();
      }
      const ready = await validate();
      ready?.();
      if (options.fail) throw new Error("Close failed");
      switched.push(`${selection.expectedActiveId}->${target.id}:${reopen}`);
      return { switched: true, message: "Switched" };
    },
  });
  return { run, calls, switched, pool, readCard, attempts: () => attempts, setTime: (time: number) => { now = time; } };
}

test("checks fresh quota, skips API keys and failed requests, selects next saved account", async () => {
  const f = fixture({ running: true });
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.switched, ["source->next:true"]);
  assert.equal(f.calls.filter(c => c === "get_usage:source").length, 3);
  assert.ok(!f.calls.includes("get_usage:api"));
});

test("a revoked active login switches immediately to the next eligible account", async () => {
  const f = fixture({ quotas: { source: usage(null, null, { error: "Token refresh failed: refresh_token_invalidated" }) } });
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.switched, ["source->next:false"]);
  assert.equal(f.calls.filter(c => c === "get_usage:source").length, 3);
});

test("terminal Tauri string and Error rejections bypass the quota cooldown", async () => {
  for (const error of ["Token refresh failed: refresh_token_invalidated", new Error("Token refresh failed: refresh_token_reused")]) {
    const f = fixture({ usageErrors: { source: error }, allowQuotaSwitch: false });
    assert.equal((await f.run()).switched, true);
    assert.deepEqual(f.switched, ["source->next:false"]);
  }

  const exhausted = fixture({ allowQuotaSwitch: false });
  assert.equal((await exhausted.run()).switched, false);
  assert.equal(exhausted.calls.includes("list_accounts:"), false);
});

test("access failures require independent checks a minute apart for the same login", async () => {
  for (const error of [
    "API error: 401 Unauthorized",
    "Access token expired. Select this account or renew its Codex sign-in before polling again",
  ]) {
    const f = fixture({ quotas: { source: usage(null, null, { error }) }, running: true });
    assert.equal((await f.run()).switched, false);
    assert.equal((await f.run()).switched, false);
    f.setTime(59_999);
    assert.equal((await f.run()).switched, false);
    assert.ok(!f.calls.includes("check_codex_processes:"));
    f.setTime(60_000);
    assert.equal((await f.run()).switched, true);
    assert.deepEqual(f.switched, ["source->next:true"]);
  }

  for (const recovered of [usage(0), usage(null, null, { error: "API error: 503 Service Unavailable" })]) {
    const f = fixture({
      sourceUsage: index => index < 2 ? usage(null, null, { error: "API error: 401 Unauthorized" }) : recovered,
      running: true,
    });
    assert.equal((await f.run()).switched, false);
    f.setTime(60_000);
    assert.equal((await f.run()).switched, false);
    assert.equal(f.calls.includes("check_codex_processes:"), false);
  }

  const uncertain = fixture({
    quotas: { source: usage(null, null, { error: "Refresh outcome is uncertain. Switcher paused retries for this saved login" }) },
    running: true,
  });
  assert.equal((await uncertain.run()).switched, false);
  uncertain.setTime(120_000);
  assert.equal((await uncertain.run()).switched, false);
  assert.ok(!uncertain.calls.includes("check_codex_processes:"));
});

test("an intervening ordered card read clears the same revision's recoverable grace", async () => {
  const failed = usage(null, null, { error: "API error: 401 Unauthorized" });
  for (const intervening of [
    usage(0),
    usage(null, null, { error: "Refresh outcome is uncertain. Switcher paused retries for this saved login" }),
    usage(0, 0, { credential_revision: "newly-observed-revision" }),
  ]) {
    const f = fixture({ quotas: { source: failed }, running: true });
    assert.equal((await f.run()).switched, false);
    f.setTime(30_000);
    await f.readCard("source", intervening);
    f.setTime(61_000);
    assert.equal((await f.run()).switched, false);
    assert.ok(!f.calls.includes("check_codex_processes:"));
    f.setTime(121_000);
    assert.equal((await f.run()).switched, true);
  }
});

test("a recovered source during final preflight invalidates the confirmed grace", async () => {
  const f = fixture({
    quotas: { source: usage(null, null, { error: "API error: 401 Unauthorized" }) },
    running: true,
    beforePreflight: async () => { await f.readCard("source", usage(0)); },
  });
  assert.equal((await f.run()).switched, false);
  f.setTime(61_000);
  await assert.rejects(f.run(), /no longer confirmed/i);
  assert.deepEqual(f.switched, []);
});

test("generic usage and storage errors leave the active account alone", async () => {
  for (const error of [
    "Quota check timed out",
    "API error: 429 Too Many Requests",
    "API error: 403 Forbidden",
    "API error: 503 Service Unavailable",
    "Codex credential update is pending. Switch to the account again to finish it",
    "Switcher could not determine which Codex credentials are current",
    "Account 401 was not found",
  ]) {
    const f = fixture({ usageErrors: { source: error } });
    assert.equal((await f.run()).switched, false);
    assert.equal(f.calls.includes("list_accounts:"), false);
  }
});

test("temporary failures back off, are probed on schedule, and recover without switching back", async () => {
  const options = {
    activeId: "source",
    quotas: {
      source: usage(null, null, { error: "API error: 401 Unauthorized" }),
      next: usage(0),
      before: usage(100),
    },
  };
  const f = fixture(options);
  assert.equal((await f.run()).switched, false);
  f.setTime(60_000);
  assert.equal((await f.run()).switched, true);
  options.activeId = "next";
  f.calls.length = 0;

  f.setTime(120_000);
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.includes("get_usage:source"), false);
  f.setTime(180_000);
  assert.equal((await f.run()).switched, false);
  assert.ok(f.calls.includes("get_usage:bad"));
  f.setTime(300_000);
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.filter(c => c === "get_usage:source").length, 1);

  f.calls.length = 0;
  options.quotas.source = usage(0);
  f.setTime(720_000);
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.includes("get_usage:source"), false);
  f.setTime(780_000);
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.filter(c => c === "get_usage:source").length, 1);
  assert.deepEqual(f.switched, ["source->next:false"]);

  options.quotas.next = usage(100);
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.switched, ["source->next:false", "next->source:false"]);
});

test("a known working candidate takes precedence over due recovery probes", async () => {
  const quotas = {
    before: usage(100),
    next: usage(null, null, { error: "API error: 503 Service Unavailable" }),
  };
  const f = fixture({ quotas });
  assert.equal((await f.run()).switched, false);

  f.setTime(120_000);
  f.calls.length = 0;
  quotas.before = usage(0);
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.switched, ["source->before:false"]);
  assert.equal(f.calls.includes("get_usage:next"), false);
  assert.equal(f.calls.includes("get_usage:bad"), false);
});

test("automatic account-card polling leaves excluded accounts to recovery probes", () => {
  const pool: AutoSwitchPool = new Map();
  const active = { ...account("source"), is_active: true };
  const transient = { ...account("temporary"), is_active: false };
  const revoked = { ...account("revoked"), is_active: false, last_used_at: null };
  const unclassified = { ...account("new"), is_active: false };
  const accounts = [active, transient, revoked, unclassified];
  const unavailable = usage(null, null, { error: "API error: 503 Service Unavailable" });
  const terminal = usage(null, null, { error: "Token refresh failed: refresh_token_invalidated" });

  observeAccountUsage(pool, transient, unavailable, 0);
  observeAccountUsage(pool, revoked, terminal, 0);
  assert.deepEqual(automaticUsageAccounts(accounts, pool), [active, unclassified]);
  assert.deepEqual(automaticUsageAccounts(accounts), accounts);

  observeAccountUsage(pool, transient, unavailable, 60_000);
  assert.equal(pool.get(transient.id)?.retryAt, 120_000);
  observeAccountUsage(pool, transient, usage(0), 120_000);
  assert.deepEqual(automaticUsageAccounts(accounts, pool), [active, transient, unclassified]);

  const afterManualSelection = { ...revoked, last_used_at: "2026-11-30T18:00:00Z" };
  assert.deepEqual(automaticUsageAccounts([afterManualSelection], pool), [afterManualSelection]);
  assert.deepEqual(automaticUsageAccounts([{ ...revoked, is_active: true }], pool), [{ ...revoked, is_active: true }]);
});

test("terminal candidates are excluded until a new login revision or a bounded passive probe", async () => {
  const options = {
    quotas: {
      next: usage(null, null, { error: "Token refresh failed: refresh_token_invalidated" }),
      before: usage(100),
    },
    candidateLastUsedAt: undefined as string | undefined,
  };
  const f = fixture(options);
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.includes("get_usage:next"), true);

  f.calls.length = 0;
  f.setTime(599_999);
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.includes("get_usage:next"), false);

  options.candidateLastUsedAt = "2026-11-30T18:00:00Z";
  options.quotas.next = usage(0);
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.switched, ["source->next:false"]);
});

test("auth failover stops if the source changes or the check is cancelled", async () => {
  for (const options of [{ changed: true }, { generationChanged: true }, { cancel: true }, { cancelDuringUsage: "next" }]) {
    const f = fixture({
      ...options,
      usageErrors: { source: "Token refresh failed: refresh_token_invalidated" },
    });
    assert.equal((await f.run()).switched, false);
    assert.equal(f.calls.includes("check_codex_processes:"), false);
  }
});

test("wraps saved order and switches without reopening when Codex is closed", async () => {
  const f = fixture({ quotas: { next: usage(0, 100) } });
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.switched, ["source->before:false"]);
  assert.ok(!f.calls.includes("get_codex_reopen_info:"));
});

test("no capacity, unknown quota, source changes, resets, disabling and unsupported desktops never switch", async () => {
  for (const options of [
    { quotas: { next: usage(100), before: usage(null, null) } },
    { quotas: { source: usage(null, null) } },
    { quotas: { source: usage(99.9) } },
    { changed: true }, { reset: true }, { cancel: true }, { running: true, unsupported: true },
  ]) {
    const f = fixture(options);
    assert.equal((await f.run()).switched, false);
    assert.deepEqual(f.switched, []);
  }
});

test("mixed desktop and terminal CLI sessions pause automatic switching", async () => {
  for (const options of [
    { running: true, processCount: 2, desktopCount: 1 },
    { running: true, processCount: 1, desktopCount: 1, activeCount: 2 },
  ]) {
    const f = fixture(options);
    const outcome = await f.run();
    assert.equal(outcome.switched, false);
    assert.match(outcome.message, /cannot be reopened automatically/);
    assert.deepEqual(f.switched, []);
  }

  const independent = fixture({ running: true, processBlocker: "Close the independent IDE app-server" });
  assert.equal((await independent.run()).message, "Close the independent IDE app-server");
  assert.ok(!independent.calls.includes("get_codex_reopen_info:"));

  const allDesktops = fixture({ running: true, processCount: 2, desktopCount: 2, activeCount: 2 });
  assert.equal((await allDesktops.run()).switched, true);
  assert.deepEqual(allDesktops.switched, ["source->next:true"]);
});

test("switch failures propagate to pause automatic retries rather than report success", async () => {
  const f = fixture({ fail: true });
  await assert.rejects(f.run(), /Close failed/);
  assert.deepEqual(f.switched, []);
});

function desktopFixture(activeId = "target") {
  const events: string[] = [];
  const states: RecoveryState[] = [];
  const reopenArgs: unknown[] = [];
  const idle = { count: 0, background_count: 0, can_switch: true, blocked_reason: null, pids: [] } as CodexProcessInfo;
  const options: Parameters<typeof runAutomaticDesktopSwitch>[0] = {
    accountId: "target",
    forceClose: false,
    autoResumeSessions: true,
    isAutoSwitchEnabled: () => true,
    validate: async () => { events.push("validate"); },
    invoke: async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
      events.push(command);
      if (command === "get_auto_switch_source") return { account: { id: activeId } } as T;
      if (command === "prepare_codex_session_recovery") return 2 as T;
      if (command === "reopen_closed_codex_desktop") {
        assert.equal(args?.token, "reopen-1");
        reopenArgs.push(args);
        return undefined as T;
      }
      if (command === "cancel_codex_session_recovery") return undefined as T;
      if (command === "resume_codex_session_recovery") {
        const send = args?.onProgress as (progress: RecoveryProgress) => void;
        send({ completed: 1, total: 2, current_session_id: "s1" });
        return { resumed: ["s1", "s2"], skipped: [], failed: [], timed_out: false } as T;
      }
      throw new Error(command);
    },
    closeProcesses: async (reopen, force, requireAllDesktops) => {
      events.push(`close:${reopen}:${force}:${requireAllDesktops}`);
      return { processInfo: idle, failedPids: [] as number[], reopenToken: "reopen-1" };
    },
    switchAccount: async () => {
      events.push("switch");
      return { status: "committed" };
    },
    onRecoveryStateChange: state => states.push(state),
    showToast: () => {},
    formatError: error => error instanceof Error ? error.message : String(error),
    createProgressChannel: async onMessage => onMessage,
  };
  return { options, events, states, reopenArgs, run: () => runAutomaticDesktopSwitch(options) };
}

test("automatic desktop switch preserves recovery after a committed switch", async (t) => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, "window", previous);
    else Reflect.deleteProperty(globalThis, "window");
  });
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: { localStorage: { getItem: (key: string) => key === "desktop-reopen-keep-minimized" ? "true" : null } },
  });
  const f = desktopFixture();
  assert.equal((await f.run()).switched, true);
  assert.deepEqual(f.events, [
    "prepare_codex_session_recovery", "validate", "close:true:false:true", "validate",
    "switch", "reopen_closed_codex_desktop", "get_auto_switch_source", "resume_codex_session_recovery",
  ]);
  assert.deepEqual(f.reopenArgs, [{ token: "reopen-1", keepMinimized: true }]);
  assert.deepEqual(f.states, [
    { status: "running", progress: { completed: 0, total: 2, current_session_id: null } },
    { status: "running", progress: { completed: 1, total: 2, current_session_id: "s1" } },
    { status: "complete", report: { resumed: ["s1", "s2"], skipped: [], failed: [], timed_out: false } },
  ]);
});

test("a tray switch before the desktop is back is kept and stops conversation recovery", async () => {
  const f = desktopFixture();
  f.options.accountId = "original-target";
  const result = await f.run();
  assert.deepEqual(f.reopenArgs, [{ token: "reopen-1", keepMinimized: false }]);
  assert.equal(result.switched, true);
  assert.match(result.message, /active account changed/);
  assert.equal(f.events.at(-1), "cancel_codex_session_recovery");
  assert.ok(!f.events.includes("resume_codex_session_recovery"));
  assert.equal(f.events.filter(event => event === "reopen_closed_codex_desktop").length, 1);
});

test("disabling or changing the source while recovery prepares never closes Codex", async () => {
  for (const disable of [true, false]) {
    const f = desktopFixture();
    let enabled = true;
    let sameSource = true;
    f.options.isAutoSwitchEnabled = () => enabled;
    const prepare = f.options.invoke;
    f.options.invoke = async <T,>(command: string, args?: Record<string, unknown>) => {
      const value = await prepare<T>(command, args);
      if (command === "prepare_codex_session_recovery") {
        if (disable) enabled = false;
        else sameSource = false;
      }
      return value;
    };
    f.options.validate = async () => {
      if (!sameSource) throw new Error("The active login changed");
    };
    assert.equal((await f.run()).switched, false);
    assert.deepEqual(f.events, ["prepare_codex_session_recovery", "cancel_codex_session_recovery"]);
  }
});

test("close rejection cancels recovery without reporting a completed switch", async () => {
  const f = desktopFixture();
  f.options.closeProcesses = async (_reopen, _force, requireAllDesktops) => {
    assert.equal(requireAllDesktops, true);
    throw new Error("Running Codex processes cannot be reopened automatically");
  };
  assert.match((await f.run()).message, /cannot be reopened automatically/);
  assert.deepEqual(f.events, ["prepare_codex_session_recovery", "validate", "cancel_codex_session_recovery"]);
});

test("a remaining helper blocks activation even when the desktop root exited", async () => {
  const f = desktopFixture();
  const close = f.options.closeProcesses;
  f.options.closeProcesses = async (...args) => {
    const result = await close(...args);
    assert.ok(result?.processInfo?.can_switch);
    return { ...result, failedPids: [102] };
  };
  const result = await f.run();
  assert.equal(result.switched, false);
  assert.match(result.message, /Codex reopened/);
  assert.deepEqual(f.reopenArgs, [{ token: "reopen-1", keepMinimized: false }]);
  assert.deepEqual(f.events, [
    "prepare_codex_session_recovery", "validate", "close:true:false:true",
    "reopen_closed_codex_desktop", "cancel_codex_session_recovery",
  ]);
});

test("after closing, opt-out, changed source, and definite write rejection reopen exactly once", async () => {
  for (const reason of ["disable", "changed", "rejected"]) {
    const f = desktopFixture();
    let closed = false;
    const close = f.options.closeProcesses;
    f.options.closeProcesses = async (...args) => {
      const result = await close(...args);
      closed = true;
      return result;
    };
    f.options.isAutoSwitchEnabled = () => !(reason === "disable" && closed);
    f.options.validate = async () => {
      if (closed && reason === "changed") throw new Error("The active login changed");
    };
    f.options.switchAccount = async () => {
      f.events.push("switch");
      return { status: "rejected", message: "The target changed" };
    };
    const result = await f.run();
    assert.equal(result.switched, false);
    assert.match(result.message, /Codex reopened/);
    assert.equal(f.events.filter(event => event === "switch").length, reason === "rejected" ? 1 : 0);
    assert.equal(f.events.filter(event => event === "reopen_closed_codex_desktop").length, 1);
    assert.equal(f.events.at(-1), "cancel_codex_session_recovery");
  }
});

test("rejected switch reports recovery cancellation failure without losing the reopen ticket", async () => {
  const f = desktopFixture();
  const invoke = f.options.invoke;
  f.options.invoke = async <T,>(command: string, args?: Record<string, unknown>) => {
    if (command === "cancel_codex_session_recovery") throw new Error("Recovery busy");
    return invoke<T>(command, args);
  };
  f.options.switchAccount = async () => ({ status: "rejected", message: "The target changed" });
  const result = await f.run();
  assert.equal(result.switched, false);
  assert.match(result.message, /The target changed/);
  assert.match(result.message, /Could not cancel session recovery: Recovery busy/);
  assert.equal(f.events.filter(event => event === "reopen_closed_codex_desktop").length, 1);
  assert.ok(!f.events.includes("resume_codex_session_recovery"));
});

test("write uncertainty cancels conversation recovery and leaves reopening to the user", async () => {
  for (const errorResponse of [true, false]) {
    const f = desktopFixture();
    f.options.switchAccount = async (): Promise<SwitchOutcome> => {
      if (errorResponse) throw new Error("IPC reply lost");
      return { status: "pending", message: "A credential write is pending" };
    };
    const result = await f.run();
    assert.equal(result.switched, false);
    assert.match(result.message, /could not be confirmed/);
    assert.ok(!f.events.includes("reopen_closed_codex_desktop"));
    assert.equal(f.events.at(-1), "cancel_codex_session_recovery");
  }
});

test("failed reopen after a committed write remains a successful account change", async () => {
  const f = desktopFixture();
  const invoke = f.options.invoke;
  f.options.invoke = async <T,>(command: string, args?: Record<string, unknown>) => {
    if (command === "reopen_closed_codex_desktop") {
      f.events.push(command);
      throw new Error("Desktop launch failed");
    }
    return invoke<T>(command, args);
  };
  const result = await f.run();
  assert.equal(result.switched, true);
  assert.match(result.message, /Account switched/);
  assert.equal(f.events.filter(event => event === "reopen_closed_codex_desktop").length, 1);
  assert.equal(f.events.at(-1), "cancel_codex_session_recovery");
});

test("a passive retry can restore a card even with an API key or no active account", async () => {
  for (const activeId of ["api", null]) {
    const f = fixture({ activeId });
    const read = f.run;
    // First establish an inactive exclusion using a regular card result.
    f.pool.set("next", { status: "terminal", revision: "revision-next", lastUsedAt: null, delay: 600_000, retryAt: 600_000 });
    f.setTime(600_000);
    assert.equal((await read()).switched, false);
    assert.ok(f.calls.includes("get_usage:next"));
    assert.equal(f.pool.has("next"), false);
  }
});

test("the shared usage reader rejects stale card/probe completions and enable epochs", async () => {
  let finishCard!: () => void;
  const oldPool: AutoSwitchPool = new Map();
  const cards = new Map<string, UsageInfo>();
  const item = account("older");
  const other = account("independent");
  let enabledPool = oldPool;
  let currentItem = item;
  let mounted = true;
  const reader = createAccountUsageReader({
    context: () => ({ pool: enabledPool, mounted }),
    resolveAccount: id => id === item.id ? currentItem : other,
    removalVersion: () => 0,
    started: () => {},
    published: (account, result) => { cards.set(account.id, result); },
    discarded: (account, _current, clear) => { if (clear) cards.delete(account.id); },
    fromError: () => usage(null, null, {error: "unavailable"}),
    now: () => 0,
  });
  const read = (account: AccountInfo, result: UsageInfo, gate = Promise.resolve(), probe = false) =>
    reader(account, async <T>() => { await gate; return result as T; }, () => false, probe);
  const stale = read(item, usage(0), new Promise(resolve => { finishCard = resolve; }));
  await read(other, usage(10));
  const terminal = usage(null, null, { error: "Token refresh failed: refresh_token_invalidated" });
  await read(item, terminal, Promise.resolve(), true);
  finishCard();
  assert.equal(await stale, null);
  assert.equal(cards.get(item.id), terminal);
  assert.equal(cards.get(other.id)?.primary_used_percent, 10);
  assert.equal(oldPool.get(item.id)?.status, "terminal");

  const beforeToggle = read(item, terminal, new Promise(resolve => { finishCard = resolve; }));
  enabledPool = new Map();
  finishCard();
  assert.equal(await beforeToggle, null);
  assert.equal(enabledPool.size, 0);
  await read(item, usage(0));
  assert.equal(cards.get(item.id)?.error, null);

  const beforeReauth = read(item, terminal, new Promise(resolve => { finishCard = resolve; }));
  currentItem = { ...item, credential_revision: "renewed" };
  finishCard();
  assert.equal(await beforeReauth, null);
  const healthy = usage(2, 0, { credential_revision: "renewed" });
  await read(currentItem, healthy, Promise.resolve(), true);
  assert.equal(cards.get(item.id), healthy);

  const beforeDispose = read(currentItem, terminal, new Promise(resolve => { finishCard = resolve; }));
  mounted = false;
  finishCard();
  assert.equal(await beforeDispose, null);
  assert.equal(cards.get(item.id), healthy);
  assert.equal(oldPool.get(item.id)?.status, "terminal");
});

test("a confirmed deletion drops a deferred usage read while hydration can publish", async () => {
  const deleted = account("removed");
  const hydrated = account("hydrating");
  const nativeOnly = account("native-only");
  const published: string[] = [];
  const pool: AutoSwitchPool = new Map();
  const catalogue = createAccountCatalogue();
  catalogue.replace([deleted]);
  const reader = createAccountUsageReader({
    context: () => ({ pool, mounted: true }),
    resolveAccount: catalogue.current,
    removalVersion: catalogue.removalVersion,
    started: () => {},
    published: entry => published.push(entry.id),
    discarded: () => {},
    fromError: () => usage(null, null, { error: "offline" }),
  });
  let finish!: () => void;
  const actual = reader(deleted, async <T>() => {
    await new Promise<void>(resolve => { finish = resolve; });
    return usage(null, null, { error: "Token refresh failed: refresh_token_invalidated" }) as T;
  }, () => false, true);
  catalogue.replace([]);
  finish();
  assert.equal(await actual, null);
  assert.equal(pool.has(deleted.id), false);
  assert.deepEqual(published, []);

  const immediate = async <T>() => usage(0) as T;
  assert.equal(await reader(deleted, immediate, () => false, true), null);
  assert.ok(await reader(hydrated, immediate, () => false, false));
  assert.ok(await reader(nativeOnly, immediate, () => false, true));
  assert.deepEqual(published, [hydrated.id, nativeOnly.id]);
});

test("late account metadata cannot change a card for a renewed login", async () => {
  const requested = { ...account("metadata"), plan_type: "team", subscription_expires_at: "old-expiry" };
  const latest = { ...requested, credential_revision: "renewed", plan_type: "plus", subscription_expires_at: "new-expiry" };
  let complete!: (metadata: AccountInfo) => void;
  const response = new Promise<AccountInfo>(resolve => { complete = resolve; });
  let visible = requested;
  const apply = response.then(metadata => { visible = applyAccountMetadata(visible, requested, metadata); });
  visible = latest;
  complete({ ...requested, plan_type: "pro", subscription_expires_at: "stale-expiry" });
  await apply;
  assert.deepEqual(visible, latest);
  assert.equal(applyAccountMetadata(visible, latest, { ...latest, plan_type: "pro" }).plan_type, "pro");
  assert.equal(applyAccountMetadata(visible, latest, requested), visible);
});

test("concurrent card refresh during quota or target validation retries just once", async () => {
  for (const [id, overlap] of [["source", 1], ["source", 3], ["next", 2]] as const) {
    let reads = 0;
    const f = fixture({ duringUsage: async current => {
      if (current === id && ++reads === overlap) await f.readCard(id, usage(id === "source" ? 100 : 0));
    } });
    assert.equal((await f.run()).switched, true);
    assert.equal(reads, id === "source" ? 4 : 3);
  }
  const f = fixture({ duringUsage: async id => { await f.readCard(id, usage(0)); } });
  assert.equal((await f.run()).switched, false);
  assert.equal(f.calls.filter(call => call === "get_usage:source").length, 2);
});

test("native revisions can lead displayed cards but mismatched usage is never trusted", async () => {
  for (const matches of [true, false]) {
    const f = fixture({
      displayed: id => ({ ...account(id), credential_revision: "stale" }),
      sourceUsage: () => usage(100, 0, { credential_revision: "revision-source" }),
      targetUsage: () => usage(0, 0, { credential_revision: matches ? "revision-next" : "other" }),
      quotas: { before: usage(100) },
    });
    assert.equal((await f.run()).switched, matches);
  }
});

test("only pre-close target failures allow another destination", async () => {
  for (const lossAt of [1, 2]) {
    const desktop = desktopFixture("before");
    const f = fixture({ running: true, desktop, targetUsage: n => usage(n >= lossAt ? 100 : 0) });
    const result = await f.run();
    assert.equal(result.switched, lossAt === 1);
    assert.equal(f.attempts(), 1);
    assert.equal(f.calls.includes("get_usage:before"), lossAt === 1);
    assert.equal(desktop.events.filter(e => e.startsWith("close:")).length, 1);
    assert.equal(desktop.events.filter(e => e === "cancel_codex_session_recovery").length, 1);
    assert.equal(desktop.events.filter(e => e === "switch").length, lossAt === 1 ? 1 : 0);
  }
  const closed = fixture({ targetUsage: n => n ? usage(null, null) : usage(0) });
  await closed.run();
  assert.deepEqual(closed.switched, ["source->before:false"]);
});

test("preflight-only misses do not trigger the failed-switch cooldown", async () => {
  const f = fixture({ targetUsage: n => n ? usage(100) : usage(0), quotas: { before: usage(100) } });
  assert.equal((await f.run()).switched, false);
  assert.equal(f.attempts(), 0);
  const failed = fixture({ fail: true });
  await assert.rejects(failed.run(), /Close failed/);
  assert.equal(failed.attempts(), 1);
});
