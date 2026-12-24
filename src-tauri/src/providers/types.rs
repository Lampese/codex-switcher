//! Core types for account switching of providers besides Codex

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Claude,
}

impl ProviderKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            ProviderKind::Claude => "Claude",
        }
    }

    pub fn store_filename(&self) -> &'static str {
        match self {
            ProviderKind::Claude => "claude_accounts.json",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAccountsStore {
    pub version: u32,
    pub accounts: Vec<ProviderStoredAccount>,
    pub active_account_id: Option<String>,
    /// Accounts the user removed. They are not picked up again on their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<String>,
}

impl Default for ProviderAccountsStore {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: Vec::new(),
            active_account_id: None,
            dismissed: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderCredentials {
    Claude {
        /// Claude Code's credential entries of this account (`claudeAiOauth` and related keys)
        #[serde(default)]
        terminal: Option<serde_json::Map<String, serde_json::Value>>,
        /// `oauthAccount` object from `~/.claude.json`
        #[serde(default)]
        oauth_account: Option<serde_json::Value>,
        /// Newer terminal sign-ins found under this account's name, the newest
        /// last, of which Claude did not say yet whose they are. Until then
        /// nothing is signed in with them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unconfirmed: Vec<crate::providers::claude::SignIn>,
        /// Whether `terminal` has to be renewed before Claude Code is signed in
        /// with it, because Claude refused it or a newer one.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_unproven: bool,
        /// Whether Claude Desktop was signed in with this account. Its sign-in is
        /// kept in `~/.codex-switcher/claude_desktop_profiles/<id>/`.
        #[serde(default)]
        desktop: bool,
        account_uuid: String,
        organization_uuid: String,
        /// Hashes of refresh tokens this app used up. Claude Code may still hold
        /// one of them; it must not replace the newer sign-in saved here.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        spent_refresh_tokens: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStoredAccount {
    pub id: String,
    pub provider: ProviderKind,
    pub name: String,
    /// The user gave the name, so an email found later does not replace it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_name_chosen: bool,
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub credentials: ProviderCredentials,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl ProviderStoredAccount {
    pub fn new(
        provider: ProviderKind,
        name: String,
        email: Option<String>,
        plan_type: Option<String>,
        credentials: ProviderCredentials,
    ) -> Self {
        let resolved_name = if !name.trim().is_empty() {
            name.trim().to_string()
        } else if let Some(ref e) = email.as_ref().filter(|e| !e.trim().is_empty()) {
            (*e).clone()
        } else {
            format!("{} account", provider.display_name())
        };

        Self {
            id: Uuid::new_v4().to_string(),
            provider,
            name: resolved_name,
            is_name_chosen: false,
            email,
            plan_type,
            credentials,
            created_at: Utc::now(),
            last_used_at: None,
        }
    }
}

/// Safe account DTO returned to the frontend (no secrets)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAccountInfo {
    pub id: String,
    pub provider: ProviderKind,
    pub name: String,
    /// The name is a made-up one, because no email is known.
    #[serde(default)]
    pub is_name_missing: bool,
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    /// Claude keeps one sign-in for its desktop app and one for the terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<SignInState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<SignInState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    Active,
    /// Saved and ready to switch to.
    Saved,
    /// Known, but it has to be signed in once more before it can be switched to.
    Missing,
    /// Claude's sign-in could not be read, so this is not known right now.
    Unknown,
}

/// What a warm-up did to the account's session window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarmupOutcome {
    /// The window was closed before and is open now.
    Started,
    AlreadyOpen,
    /// The window is open; whether this warm-up opened it is not known.
    Open,
    /// The message was accepted, but nothing says that a window is open.
    Unconfirmed,
    /// Nothing was sent: the week is used up.
    WeeklyLimit,
}

impl ProviderAccountInfo {
    pub fn from_stored(account: &ProviderStoredAccount, active_id: Option<&str>) -> Self {
        Self {
            id: account.id.clone(),
            provider: account.provider,
            name: account.name.clone(),
            is_name_missing: false,
            email: account.email.clone(),
            plan_type: account.plan_type.clone(),
            is_active: active_id == Some(&account.id),
            created_at: account.created_at,
            last_used_at: account.last_used_at,
            desktop: None,
            terminal: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderProcessInfo {
    pub count: usize,
    pub background_count: usize,
    pub can_switch: bool,
    pub pids: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KillProviderProcessesResult {
    pub targeted_count: usize,
    pub killed_pids: Vec<u32>,
    pub failed_pids: Vec<u32>,
}
