// Types matching the Rust backend

export type AuthMode = "api_key" | "chat_g_p_t";
export type DockDisplayMode = "show_in_dock" | "menu_bar_only";

export interface AccountInfo {
  id: string;
  name: string;
  email: string | null;
  plan_type: string | null;
  subscription_expires_at: string | null;
  auth_mode: AuthMode;
  is_active: boolean;
  is_masked?: boolean;
  created_at: string;
  last_used_at: string | null;
}

export interface UsageWindow {
  id: string;
  label: string;
  used_percent: number;
  window_minutes: number | null;
  resets_at: number | null;
}

export interface UsageInfo {
  account_id: string;
  plan_type: string | null;
  primary_used_percent: number | null;
  primary_window_minutes: number | null;
  primary_resets_at: number | null;
  secondary_used_percent: number | null;
  secondary_window_minutes: number | null;
  secondary_resets_at: number | null;
  windows?: UsageWindow[] | null;
  has_credits: boolean | null;
  unlimited_credits: boolean | null;
  credits_balance: string | null;
  /** Claude only: Codex accounts load theirs with `get_account_reset_credits`. */
  reset_credits?: AccountResetCredits;
  error: string | null;
}

export interface AccountUsageSummary {
  lifetime_tokens: number | null;
  peak_daily_tokens: number | null;
  longest_task_seconds: number | null;
  current_streak_days: number | null;
  longest_streak_days: number | null;
}

export interface AccountUsageActivity {
  fast_mode_percent: number | null;
  reasoning_effort: string | null;
  reasoning_effort_percent: number | null;
  skills_explored: number | null;
  total_skills_used: number | null;
  total_threads: number | null;
}

export interface AccountDailyUsage {
  date: string;
  tokens: number;
}

export interface AccountTopInvocation {
  kind: string;
  display_name: string;
  usage_count: number;
  plugin_id: string | null;
  plugin_name: string | null;
  skill_id: string | null;
  skill_name: string | null;
}

export interface AccountResetCredit {
  id: string;
  reset_type: string;
  status: string;
  granted_at: string | null;
  expires_at: string | null;
  redeem_started_at: string | null;
  redeemed_at: string | null;
  title: string | null;
  description: string | null;
}

export interface AccountResetCredits {
  available_count: number;
  next_expires_at: string | null;
  credits: AccountResetCredit[];
}

export interface AccountUsageStats {
  account_id: string;
  available: boolean;
  source: string;
  generated_at: string | null;
  stats_as_of: string | null;
  summary: AccountUsageSummary;
  activity: AccountUsageActivity;
  daily: AccountDailyUsage[];
  top_invocations: AccountTopInvocation[];
  reset_credits: AccountResetCredits | null;
  error: string | null;
}

export interface OAuthLoginInfo {
  auth_url: string;
  callback_port: number;
}

export interface AccountWithUsage extends AccountInfo {
  usage?: UsageInfo;
  usageLoading?: boolean;
}

export interface CodexProcessInfo {
  count: number;
  background_count: number;
  can_switch: boolean;
  pids: number[];
}

export interface WarmupSummary {
  total_accounts: number;
  warmed_accounts: number;
  failed_account_ids: string[];
}

export interface ImportAccountsSummary {
  total_in_payload: number;
  imported_count: number;
  skipped_count: number;
  /** Why each account that could not be restored failed. */
  failures: string[];
}

// Providers besides Codex whose accounts can be switched
export type ExternalProvider = "claude";
export type ProviderTab = "codex" | "antigravity" | ExternalProvider;

/** The quota of the account signed in to Antigravity, as Google's agy tells it. */
export interface AntigravityQuota {
  email: string | null;
  read_at: number;
  windows: UsageWindow[];
}

export interface AntigravityAuto {
  enabled: boolean;
  /** The only account whose Claude and GPT models inside Antigravity may be used. */
  partner_email: string | null;
  /** The only account it warms up. */
  email: string | null;
  next_at: number | null;
  problem: string | null;
}

export interface AntigravityWarmup {
  quota: AntigravityQuota;
  groups: {
    group: string;
    outcome: "started" | "already_open" | "unconfirmed" | "skipped" | "failed";
    detail: string | null;
  }[];
}

export interface ProviderAccountInfo {
  id: string;
  provider: ExternalProvider;
  name: string;
  /** The name is a made-up one, because no email is known. */
  is_name_missing?: boolean;
  email: string | null;
  plan_type: string | null;
  is_active: boolean;
  created_at: string;
  last_used_at: string | null;
  /** Claude only: its desktop app and the terminal are signed in separately. */
  desktop?: SignInState;
  terminal?: SignInState;
}

export type SignInState = "active" | "saved" | "missing" | "unknown";
export type WarmupOutcome =
  | "started"
  | "already_open"
  | "open"
  | "unconfirmed"
  | "weekly_limit";

export interface ProviderWarmupSummary extends WarmupSummary {
  /** Sent, but Claude did not say that a window is open. */
  unconfirmed_accounts: number;
  /** Nothing was sent: the window was open already, or the week is used up. */
  skipped_accounts: number;
}

export interface ProviderAutoWarmup {
  enabled_all: boolean;
  account_ids: string[];
}

export interface ProviderAccountWithUsage extends ProviderAccountInfo {
  usage?: UsageInfo;
  usageLoading?: boolean;
}

export interface ProviderProcessInfo {
  count: number;
  background_count: number;
  can_switch: boolean;
  pids: number[];
}

export interface KillProviderProcessesResult {
  targeted_count: number;
  killed_pids: number[];
  failed_pids: number[];
}
