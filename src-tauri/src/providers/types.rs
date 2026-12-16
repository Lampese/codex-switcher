//! Core types for multi-provider account switching (Antigravity & Claude)

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Antigravity,
    Claude,
}

impl ProviderKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "Antigravity",
            ProviderKind::Claude => "Claude",
        }
    }

    pub fn store_filename(&self) -> &'static str {
        match self {
            ProviderKind::Antigravity => "antigravity_accounts.json",
            ProviderKind::Claude => "claude_accounts.json",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAccountsStore {
    pub version: u32,
    pub accounts: Vec<ProviderStoredAccount>,
    pub active_account_id: Option<String>,
}

impl Default for ProviderAccountsStore {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: Vec::new(),
            active_account_id: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderCredentials {
    Antigravity {
        /// Full JSON object from Keychain (`gemini`/`antigravity`) or `~/.gemini/jetski-standalone-oauth-token`
        payload: serde_json::Value,
    },
    Claude {
        /// Optional `claudeAiOauth` object from `~/.claude/.credentials.json` or Keychain `Claude Code-credentials`
        #[serde(default)]
        claude_ai_oauth: Option<serde_json::Value>,
        /// Optional `oauthAccount` object from `~/.claude.json`
        #[serde(default)]
        oauth_account: Option<serde_json::Value>,
        /// Optional Claude Desktop account UUID (`lastKnownAccountUuid` from `config.json`)
        #[serde(default)]
        desktop_account_uuid: Option<String>,
        /// Optional snapshot of Claude Desktop `config.json` auth fields (`oauth:tokenCache`, `bootSideSessions`, etc.)
        #[serde(default)]
        desktop_config_fields: Option<serde_json::Value>,
        /// Whether a Claude Desktop `Cookies` snapshot is stored under `~/.codex-switcher/claude_desktop_profiles/<id>/`
        #[serde(default)]
        has_desktop_cookies: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStoredAccount {
    pub id: String,
    pub provider: ProviderKind,
    pub name: String,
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
    pub email: Option<String>,
    pub plan_type: Option<String>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl ProviderAccountInfo {
    pub fn from_stored(account: &ProviderStoredAccount, active_id: Option<&str>) -> Self {
        Self {
            id: account.id.clone(),
            provider: account.provider,
            name: account.name.clone(),
            email: account.email.clone(),
            plan_type: account.plan_type.clone(),
            is_active: active_id == Some(&account.id),
            created_at: account.created_at,
            last_used_at: account.last_used_at,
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
