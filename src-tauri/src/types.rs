//! Core types for Codex Switcher

use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The main storage structure for all accounts
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountsStore {
    /// Schema version for future migrations
    pub version: u32,
    /// List of all stored accounts
    pub accounts: Vec<StoredAccount>,
    /// Currently active account ID
    pub active_account_id: Option<String>,
    /// Set of account IDs that are masked (hidden)
    #[serde(default)]
    pub masked_account_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayDisplayMode {
    IconAndSession,
    #[default]
    ActiveUsageText,
    Hidden,
}

/// An app whose usage the text of the tray can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayApp {
    Codex,
    Claude,
    Antigravity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayLimits {
    /// As many as there is room for.
    #[default]
    Auto,
    Session,
    Week,
    Both,
}

/// What the text of the tray is about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayTitle {
    pub limits: TrayLimits,
    /// Only the app whose tab was selected last, whatever `hidden_apps` says.
    pub follows_tab: bool,
    /// Leaves out the name of the app whose tab is followed.
    pub hides_tab_name: bool,
    pub hidden_apps: Vec<TrayApp>,
}

impl TrayTitle {
    pub fn shows(&self, app: TrayApp, selected_tab: Option<TrayApp>) -> bool {
        if self.follows_tab {
            selected_tab == Some(app)
        } else {
            !self.hidden_apps.contains(&app)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockDisplayMode {
    #[default]
    ShowInDock,
    MenuBarOnly,
}

fn default_close_behavior_prompt_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub tray_display_mode: TrayDisplayMode,
    pub tray_title: TrayTitle,
    pub dock_display_mode: DockDisplayMode,
    #[serde(default = "default_close_behavior_prompt_enabled")]
    pub close_behavior_prompt_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            tray_display_mode: TrayDisplayMode::default(),
            tray_title: TrayTitle::default(),
            dock_display_mode: DockDisplayMode::default(),
            close_behavior_prompt_enabled: true,
        }
    }
}

impl Default for AccountsStore {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: Vec::new(),
            active_account_id: None,
            masked_account_ids: Vec::new(),
        }
    }
}

/// A stored account with all its metadata and credentials
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredAccount {
    /// Unique identifier (UUID)
    pub id: String,
    /// User-defined display name
    pub name: String,
    /// Email extracted from ID token (for ChatGPT auth)
    pub email: Option<String>,
    /// Plan type: free, plus, pro, team, business, enterprise, edu
    pub plan_type: Option<String>,
    /// Subscription expiration extracted from ChatGPT ID token, when available
    #[serde(default)]
    pub subscription_expires_at: Option<DateTime<Utc>>,
    /// Authentication mode
    pub auth_mode: AuthMode,
    /// Authentication credentials
    pub auth_data: AuthData,
    /// When the account was added
    pub created_at: DateTime<Utc>,
    /// Last time this account was used
    pub last_used_at: Option<DateTime<Utc>>,
    /// Last time these OAuth credentials were created or refreshed.
    ///
    /// This is intentionally separate from `last_used_at`: credential age is
    /// an authentication policy signal, while account use is only activity.
    #[serde(default)]
    pub last_refresh_at: Option<DateTime<Utc>>,
}

impl StoredAccount {
    fn resolved_name(
        name: String,
        email: Option<&String>,
        account_id: Option<&String>,
        kind: &str,
    ) -> String {
        if !name.trim().is_empty() {
            return name;
        }
        if let Some(email) = email.filter(|email| !email.trim().is_empty()) {
            return email.clone();
        }
        if let Some(account_id) = account_id.filter(|id| !id.trim().is_empty()) {
            let suffix: String = account_id
                .chars()
                .rev()
                .take(8)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return format!("{kind} account ({suffix})");
        }
        format!("{kind} account")
    }

    /// Create a new account with API key authentication
    pub fn new_api_key(name: String, api_key: String) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: Self::resolved_name(name, None, None, "API key"),
            email: None,
            plan_type: None,
            subscription_expires_at: None,
            auth_mode: AuthMode::ApiKey,
            auth_data: AuthData::ApiKey { key: api_key },
            created_at: Utc::now(),
            last_used_at: None,
            last_refresh_at: None,
        }
    }

    /// Create a new account with ChatGPT OAuth authentication
    pub fn new_chatgpt(
        name: String,
        email: Option<String>,
        plan_type: Option<String>,
        subscription_expires_at: Option<DateTime<Utc>>,
        id_token: String,
        access_token: String,
        refresh_token: String,
        account_id: Option<String>,
    ) -> Self {
        Self::new_chatgpt_with_refresh_at(
            name,
            email,
            plan_type,
            subscription_expires_at,
            id_token,
            access_token,
            refresh_token,
            account_id,
            Some(Utc::now()),
        )
    }

    /// Create a ChatGPT OAuth account with an explicit credential age.
    pub fn new_chatgpt_with_refresh_at(
        name: String,
        email: Option<String>,
        plan_type: Option<String>,
        subscription_expires_at: Option<DateTime<Utc>>,
        id_token: String,
        access_token: String,
        refresh_token: String,
        account_id: Option<String>,
        last_refresh_at: Option<DateTime<Utc>>,
    ) -> Self {
        let name = Self::resolved_name(name, email.as_ref(), account_id.as_ref(), "ChatGPT");
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            email,
            plan_type,
            subscription_expires_at,
            auth_mode: AuthMode::ChatGPT,
            auth_data: AuthData::ChatGPT {
                id_token,
                access_token,
                refresh_token,
                account_id,
            },
            created_at: Utc::now(),
            last_used_at: None,
            last_refresh_at,
        }
    }
}

#[cfg(test)]
mod account_name_tests {
    use super::StoredAccount;

    #[test]
    fn blank_name_defaults_to_email() {
        let account = StoredAccount::new_chatgpt(
            "".into(),
            Some("user@example.com".into()),
            None,
            None,
            "id".into(),
            "access".into(),
            "refresh".into(),
            Some("acct-12345678".into()),
        );
        assert_eq!(account.name, "user@example.com");
    }

    #[test]
    fn explicit_name_is_preserved() {
        let account = StoredAccount::new_chatgpt(
            "  My Account  ".into(),
            Some("user@example.com".into()),
            None,
            None,
            "id".into(),
            "access".into(),
            "refresh".into(),
            None,
        );
        assert_eq!(account.name, "  My Account  ");
    }

    #[test]
    fn missing_email_uses_account_id_suffix() {
        let account = StoredAccount::new_chatgpt(
            "".into(),
            None,
            None,
            None,
            "id".into(),
            "access".into(),
            "refresh".into(),
            Some("acct-12345678".into()),
        );
        assert_eq!(account.name, "ChatGPT account (12345678)");
    }

    #[test]
    fn missing_email_and_account_id_use_generic_fallback() {
        let account = StoredAccount::new_chatgpt(
            "".into(),
            None,
            None,
            None,
            "id".into(),
            "access".into(),
            "refresh".into(),
            None,
        );
        assert_eq!(account.name, "ChatGPT account");
    }
}

/// Authentication mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Using an OpenAI API key
    ApiKey,
    /// Using ChatGPT OAuth tokens
    #[serde(alias = "chat_gpt", alias = "chatgpt", alias = "chat_g_pt")]
    ChatGPT,
}

/// Authentication data (credentials)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuthData {
    /// API key authentication
    ApiKey {
        /// The API key
        key: String,
    },
    /// ChatGPT OAuth authentication
    #[serde(alias = "chat_gpt", alias = "chatgpt", alias = "chat_g_pt")]
    ChatGPT {
        /// JWT ID token containing user info
        id_token: String,
        /// Access token for API calls
        access_token: String,
        /// Refresh token for token renewal
        refresh_token: String,
        /// ChatGPT account ID
        account_id: Option<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ChatGptIdTokenClaims {
    pub subject: Option<String>,
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub account_id: Option<String>,
    pub subscription_expires_at: Option<DateTime<Utc>>,
}

pub fn parse_chatgpt_id_token_claims(id_token: &str) -> ChatGptIdTokenClaims {
    let parts: Vec<&str> = id_token.split('.').collect();
    if parts.len() != 3 {
        return ChatGptIdTokenClaims::default();
    }

    let payload = match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(parts[1]) {
        Ok(bytes) => bytes,
        Err(_) => return ChatGptIdTokenClaims::default(),
    };

    let json: serde_json::Value = match serde_json::from_slice(&payload) {
        Ok(value) => value,
        Err(_) => return ChatGptIdTokenClaims::default(),
    };

    let auth_claims = json.get("https://api.openai.com/auth");

    ChatGptIdTokenClaims {
        subject: json.get("sub").and_then(|v| v.as_str()).map(String::from),
        email: json.get("email").and_then(|v| v.as_str()).map(String::from),
        plan_type: auth_claims
            .and_then(|auth| auth.get("chatgpt_plan_type"))
            .and_then(|v| v.as_str())
            .map(String::from),
        account_id: auth_claims
            .and_then(|auth| auth.get("chatgpt_account_id"))
            .and_then(|v| v.as_str())
            .map(String::from),
        subscription_expires_at: auth_claims
            .and_then(|auth| auth.get("chatgpt_subscription_active_until"))
            .and_then(|v| v.as_str())
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc)),
    }
}

// ============================================================================
// Types for Codex's auth.json format (for compatibility)
// ============================================================================

/// The official Codex auth.json format
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthDotJson {
    /// OpenAI API key (for API key auth mode)
    #[serde(rename = "OPENAI_API_KEY", skip_serializing_if = "Option::is_none")]
    pub openai_api_key: Option<String>,
    /// OAuth tokens (for ChatGPT auth mode)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenData>,
    /// Last token refresh timestamp
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<DateTime<Utc>>,
}

/// Token data stored in auth.json
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenData {
    /// JWT ID token
    pub id_token: String,
    /// Access token
    pub access_token: String,
    /// Refresh token
    pub refresh_token: String,
    /// Account ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

// ============================================================================
// Types for frontend communication
// ============================================================================

/// Account info sent to the frontend (without sensitive data)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub subscription_expires_at: Option<DateTime<Utc>>,
    pub auth_mode: AuthMode,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl AccountInfo {
    pub fn from_stored(account: &StoredAccount, active_id: Option<&str>) -> Self {
        Self {
            id: account.id.clone(),
            name: account.name.clone(),
            email: account.email.clone(),
            plan_type: account.plan_type.clone(),
            // Subscription expiry is live account metadata. Stored values and
            // ID-token claims become stale and must not be used for display.
            subscription_expires_at: None,
            auth_mode: account.auth_mode,
            is_active: active_id == Some(&account.id),
            created_at: account.created_at,
            last_used_at: account.last_used_at,
        }
    }
}

/// A single rate-limit window (for providers with more than two)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageWindow {
    pub id: String,
    pub label: String,
    pub used_percent: f64,
    pub window_minutes: Option<i64>,
    pub resets_at: Option<i64>,
}

/// Usage information for an account
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageInfo {
    /// Account ID
    pub account_id: String,
    /// Plan type
    pub plan_type: Option<String>,
    /// Primary rate limit window usage (percentage 0-100)
    pub primary_used_percent: Option<f64>,
    /// Primary window duration in minutes
    pub primary_window_minutes: Option<i64>,
    /// Primary window reset timestamp (unix seconds)
    pub primary_resets_at: Option<i64>,
    /// Secondary rate limit window usage (percentage 0-100)
    pub secondary_used_percent: Option<f64>,
    /// Secondary window duration in minutes
    pub secondary_window_minutes: Option<i64>,
    /// Secondary window reset timestamp (unix seconds)
    pub secondary_resets_at: Option<i64>,
    /// Optional multi-window usage list (takes precedence in UI when non-empty)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<UsageWindow>>,
    /// Whether the account has credits
    pub has_credits: Option<bool>,
    /// Whether credits are unlimited
    pub unlimited_credits: Option<bool>,
    /// Credit balance string (e.g., "$10.50")
    pub credits_balance: Option<String>,
    /// Claude's resets. Those of Codex have a request of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<AccountResetCredits>,
    /// Error message if usage fetch failed
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountResetCredits {
    pub available_count: i64,
    pub next_expires_at: Option<String>,
    pub credits: Vec<AccountResetCredit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountResetCredit {
    pub id: String,
    pub reset_type: String,
    pub status: String,
    pub granted_at: Option<String>,
    pub expires_at: Option<String>,
    pub redeem_started_at: Option<String>,
    pub redeemed_at: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
}

impl UsageInfo {
    pub fn error(account_id: String, error: String) -> Self {
        Self {
            account_id,
            plan_type: None,
            primary_used_percent: None,
            primary_window_minutes: None,
            primary_resets_at: None,
            secondary_used_percent: None,
            secondary_window_minutes: None,
            secondary_resets_at: None,
            windows: None,
            has_credits: None,
            unlimited_credits: None,
            credits_balance: None,
            reset_credits: None,
            error: Some(error),
        }
    }

    /// Without the windows that have ended since. One without a reset time counts
    /// only while the reading `is_recent`.
    pub fn only_current(mut self, now: i64, is_recent: bool) -> Self {
        let has_ended = |resets_at: Option<i64>| resets_at.map_or(!is_recent, |at| at <= now);
        if has_ended(self.primary_resets_at) {
            self.primary_used_percent = None;
        }
        if has_ended(self.secondary_resets_at) {
            self.secondary_used_percent = None;
        }
        self
    }
}

/// Warm-up execution summary across accounts
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmupSummary {
    /// Number of accounts that were targeted
    pub total_accounts: usize,
    /// Number of accounts whose warm-up request succeeded
    pub warmed_accounts: usize,
    /// Account IDs whose warm-up request failed
    pub failed_account_ids: Vec<String>,
}

/// Import summary for account config import operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportAccountsSummary {
    /// Number of accounts found in the imported payload.
    pub total_in_payload: usize,
    /// Number of accounts actually imported.
    pub imported_count: usize,
    /// Number of accounts skipped because they already exist.
    pub skipped_count: usize,
}

/// OAuth login information returned to frontend
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthLoginInfo {
    /// The authorization URL to open in browser
    pub auth_url: String,
    /// The local callback port
    pub callback_port: u16,
}

// ============================================================================
// API Response types (from Codex backend)
// ============================================================================

/// Rate limit status from API
#[derive(Debug, Clone, Deserialize)]
pub struct RateLimitStatusPayload {
    pub plan_type: String,
    #[serde(default)]
    pub rate_limit: Option<RateLimitDetails>,
    #[serde(default)]
    pub credits: Option<CreditStatusDetails>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RateLimitDetails {
    pub primary_window: Option<RateLimitWindow>,
    pub secondary_window: Option<RateLimitWindow>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RateLimitWindow {
    pub used_percent: f64,
    pub limit_window_seconds: Option<i32>,
    pub reset_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreditStatusDetails {
    pub has_credits: bool,
    pub unlimited: bool,
    #[serde(default)]
    pub balance: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{
        parse_chatgpt_id_token_claims, AccountInfo, AppSettings, DockDisplayMode, StoredAccount,
        TrayDisplayMode, TrayTitle,
    };
    use base64::Engine;
    use chrono::{TimeZone, Utc};

    #[test]
    fn parses_subscription_expiry_from_realistic_id_token_claims() {
        let payload = r#"{"email":"user@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus","chatgpt_account_id":"acc_123","chatgpt_subscription_active_until":"2026-04-23T05:03:38+00:00"}}"#;
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
        let token = format!("header.{encoded}.signature");

        let claims = parse_chatgpt_id_token_claims(&token);

        assert_eq!(claims.email.as_deref(), Some("user@example.com"));
        assert_eq!(claims.plan_type.as_deref(), Some("plus"));
        assert_eq!(claims.account_id.as_deref(), Some("acc_123"));
        assert_eq!(
            claims
                .subscription_expires_at
                .map(|value| value.to_rfc3339()),
            Some("2026-04-23T05:03:38+00:00".to_string())
        );
    }

    #[test]
    fn stored_subscription_expiry_is_not_exposed_as_live_metadata() {
        let stored_expiry = Utc.with_ymd_and_hms(2026, 8, 27, 5, 23, 19).unwrap();
        let account = StoredAccount::new_chatgpt(
            "account".into(),
            None,
            Some("plus".into()),
            Some(stored_expiry),
            "header.payload.signature".into(),
            "access".into(),
            "refresh".into(),
            Some("account-id".into()),
        );

        let info = AccountInfo::from_stored(&account, None);

        assert_eq!(info.subscription_expires_at, None);
    }

    #[test]
    fn app_settings_default_missing_dock_display_mode_to_show_in_dock() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"tray_display_mode":"active_usage_text"}"#).unwrap();

        assert_eq!(settings.tray_display_mode, TrayDisplayMode::ActiveUsageText);
        assert_eq!(settings.dock_display_mode, DockDisplayMode::ShowInDock);
        assert_eq!(settings.tray_title, TrayTitle::default());
        assert!(settings.close_behavior_prompt_enabled);
    }
}

#[cfg(test)]
mod auth_deserialization_tests {
    use super::*;

    #[test]
    fn test_legacy_chatgpt_spellings_deserialize() {
        let legacy_spellings = ["chat_g_p_t", "chat_g_pt", "chat_gpt", "chatgpt"];

        for spelling in legacy_spellings {
            let mode_json = format!("\"{}\"", spelling);
            let mode: Result<AuthMode, _> = serde_json::from_str(&mode_json);
            assert_eq!(
                mode.expect(&format!("Failed to deserialize AuthMode for {}", spelling)),
                AuthMode::ChatGPT
            );

            let data_json = format!(
                r#"{{"type": "{}", "id_token": "id", "access_token": "acc", "refresh_token": "ref", "account_id": null}}"#,
                spelling
            );
            let data: Result<AuthData, _> = serde_json::from_str(&data_json);
            match data.expect(&format!("Failed to deserialize AuthData for {}", spelling)) {
                AuthData::ChatGPT {
                    id_token,
                    access_token,
                    refresh_token,
                    account_id,
                } => {
                    assert_eq!(id_token, "id");
                    assert_eq!(access_token, "acc");
                    assert_eq!(refresh_token, "ref");
                    assert!(account_id.is_none());
                }
                _ => panic!("Expected AuthData::ChatGPT"),
            }
        }
    }
}
