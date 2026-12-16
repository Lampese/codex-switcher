//! Claude Desktop & Claude Code CLI auth swapping, OAuth refresh, process control, quota & warmup

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::providers::storage::{
    load_provider_accounts, save_provider_accounts, update_provider_account_credentials,
};
use crate::providers::types::{
    KillProviderProcessesResult, ProviderCredentials, ProviderKind, ProviderProcessInfo,
    ProviderStoredAccount,
};
use crate::types::{UsageInfo, UsageWindow};

#[cfg(target_os = "macos")]
const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_OAUTH_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages?beta=true";
const CLAUDE_OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";
const CLAUDE_MESSAGES_BETA_HEADER: &str = "claude-code-20250219,oauth-2025-04-20";
const CLAUDE_USER_AGENT: &str = "claude-cli/2.1.329 (external, cli)";
const CLAUDE_WARMUP_MODELS: &[&str] = &[
    "claude-haiku-4-5-20251001",
    "claude-sonnet-4-5-20250929",
];

const DESKTOP_CONFIG_AUTH_KEYS: &[&str] = &[
    "lastKnownAccountUuid",
    "oauth:tokenCache",
    "bootSideSessions",
];
const DESKTOP_CONFIG_CLEAR_KEYS: &[&str] = &[
    "lastKnownAccountUuid",
    "oauth:tokenCache",
    "bootSideSessions",
    "windowSizeWasSignedIn",
];

fn claude_credentials_file() -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not find home directory")?;
    Ok(home.join(".claude").join(".credentials.json"))
}

fn claude_state_file() -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not find home directory")?;
    Ok(home.join(".claude.json"))
}

#[cfg(target_os = "macos")]
fn claude_desktop_support_dir() -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not find home directory")?;
    Ok(home
        .join("Library")
        .join("Application Support")
        .join("Claude"))
}

#[cfg(not(target_os = "macos"))]
fn claude_desktop_support_dir() -> Result<PathBuf> {
    let config = dirs::config_dir().context("Could not find config directory")?;
    Ok(config.join("Claude"))
}

/// Windows/Electron stores Cookies under `Network/Cookies`, while macOS/older builds
/// use `Cookies` directly in the Claude support directory.
fn desktop_cookies_path(support_dir: &Path) -> Option<PathBuf> {
    let network_cookies = support_dir.join("Network").join("Cookies");
    if network_cookies.exists() {
        return Some(network_cookies);
    }
    let root_cookies = support_dir.join("Cookies");
    if root_cookies.exists() {
        return Some(root_cookies);
    }
    None
}

fn desktop_profile_dir(account_id: &str) -> Result<PathBuf> {
    let home = dirs::home_dir().context("Could not find home directory")?;
    Ok(home
        .join(".codex-switcher")
        .join("claude_desktop_profiles")
        .join(account_id))
}

/// Remove stored Claude Desktop profile snapshot files for a deleted account.
pub fn cleanup_desktop_profile(account_id: &str) {
    if let Ok(dir) = desktop_profile_dir(account_id) {
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

/// Read Claude Desktop's `lastKnownAccountUuid` and auth-related fields from `config.json`.
fn read_desktop_config_auth() -> Result<(Option<String>, Option<Value>)> {
    let dir = claude_desktop_support_dir()?;
    let cfg_path = dir.join("config.json");
    if !cfg_path.exists() {
        return Ok((None, None));
    }
    let content = fs::read_to_string(&cfg_path)?;
    let root: Value = serde_json::from_str(&content)?;
    let Some(obj) = root.as_object() else {
        return Ok((None, None));
    };

    let uuid = obj
        .get("lastKnownAccountUuid")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut fields = serde_json::Map::new();
    for &key in DESKTOP_CONFIG_AUTH_KEYS {
        if let Some(val) = obj.get(key) {
            fields.insert(key.to_string(), val.clone());
        }
    }

    let snapshot = if fields.is_empty() {
        None
    } else {
        Some(Value::Object(fields))
    };

    Ok((uuid, snapshot))
}

/// Snapshot Claude Desktop's `Cookies` database into `~/.codex-switcher/claude_desktop_profiles/<account_id>/Cookies`.
fn snapshot_desktop_cookies(account_id: &str) -> Result<bool> {
    let src_dir = claude_desktop_support_dir()?;
    let Some(src_cookies) = desktop_cookies_path(&src_dir) else {
        return Ok(false);
    };

    let dst_dir = desktop_profile_dir(account_id)?;
    fs::create_dir_all(&dst_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dst_dir, fs::Permissions::from_mode(0o700));
    }

    let dst_cookies = dst_dir.join("Cookies");
    if let Err(err) = fs::copy(&src_cookies, &dst_cookies) {
        let is_locked = (cfg!(target_os = "windows") && err.raw_os_error() == Some(32))
            || !find_claude_processes()
                .map(|(pids, _)| pids)
                .unwrap_or_default()
                .is_empty();
        if is_locked {
            anyhow::bail!(
                "Claude Desktop is currently running and locks its Cookies file ({}). Close Claude Desktop briefly to snapshot your session.",
                src_cookies.display()
            );
        }
        return Err(err).with_context(|| {
            format!(
                "Failed to snapshot Claude Desktop cookies from {}",
                src_cookies.display()
            )
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dst_cookies, fs::Permissions::from_mode(0o600));
    }

    Ok(true)
}

/// Restore Claude Desktop's `Cookies` database and `config.json` auth fields for `account_id`.
fn restore_desktop_session(
    account_id: &str,
    desktop_config_fields: Option<&Value>,
    has_desktop_cookies: bool,
) -> Result<()> {
    let target_dir = claude_desktop_support_dir()?;
    if !target_dir.exists() {
        return Ok(());
    }

    if has_desktop_cookies {
        let src_cookies = desktop_profile_dir(account_id)?.join("Cookies");
        if src_cookies.exists() {
            let network_dir = target_dir.join("Network");
            let dst_cookies = if network_dir.exists() {
                network_dir.join("Cookies")
            } else {
                target_dir.join("Cookies")
            };
            let dst_parent = dst_cookies.parent().unwrap_or(&target_dir);
            for sidecar in ["Cookies-journal", "Cookies-wal", "Cookies-shm"] {
                let p = dst_parent.join(sidecar);
                if p.exists() {
                    let _ = fs::remove_file(&p);
                }
            }
            fs::copy(&src_cookies, &dst_cookies).with_context(|| {
                format!(
                    "Failed to restore Claude Desktop cookies to {}",
                    dst_cookies.display()
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&dst_cookies, fs::Permissions::from_mode(0o600));
            }
        }
    }

    if let Some(fields) = desktop_config_fields.and_then(|v| v.as_object()) {
        let cfg_path = target_dir.join("config.json");
        if cfg_path.exists() {
            if let Ok(content) = fs::read_to_string(&cfg_path) {
                if let Ok(mut root) = serde_json::from_str::<Value>(&content) {
                    if let Some(obj) = root.as_object_mut() {
                        for &key in DESKTOP_CONFIG_AUTH_KEYS {
                            if let Some(val) = fields.get(key) {
                                obj.insert(key.to_string(), val.clone());
                            } else {
                                obj.remove(key);
                            }
                        }
                        let tmp = cfg_path.with_extension("json.tmp");
                        if fs::write(&tmp, serde_json::to_string_pretty(&root)?).is_ok() {
                            let _ = fs::rename(&tmp, &cfg_path);
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Read live Claude Code CLI OAuth credentials from ~/.claude/.credentials.json and macOS Keychain,
/// returning whichever has the fresher `expiresAt` timestamp.
pub fn read_live_cli_credentials() -> Result<Option<(Value, Option<Value>)>> {
    let file_oauth = read_file_oauth().ok().flatten();
    #[cfg(target_os = "macos")]
    let keychain_oauth = read_keychain_oauth().ok().flatten();
    #[cfg(not(target_os = "macos"))]
    let keychain_oauth: Option<Value> = None;

    let best_oauth = match (file_oauth, keychain_oauth) {
        (Some(f), Some(k)) => {
            let f_exp = f.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(0);
            let k_exp = k.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(0);
            if k_exp > f_exp {
                Some(k)
            } else {
                Some(f)
            }
        }
        (Some(f), None) => Some(f),
        (None, Some(k)) => Some(k),
        (None, None) => None,
    };

    let Some(claude_ai_oauth) = best_oauth else {
        return Ok(None);
    };

    let oauth_account = read_claude_json_oauth_account().ok().flatten();
    Ok(Some((claude_ai_oauth, oauth_account)))
}

fn read_file_oauth() -> Result<Option<Value>> {
    let path = claude_credentials_file()?;
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)?;
    let parsed: Value = serde_json::from_str(&content)?;
    Ok(parsed.get("claudeAiOauth").cloned())
}

#[cfg(target_os = "macos")]
fn read_keychain_oauth() -> Result<Option<Value>> {
    let output = Command::new("security")
        .args(["find-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE, "-w"])
        .output()?;
    if !output.status.success() {
        return Ok(None);
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed: Value = serde_json::from_str(&raw)?;
    Ok(parsed.get("claudeAiOauth").cloned())
}

fn read_claude_json_oauth_account() -> Result<Option<Value>> {
    let path = claude_state_file()?;
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path)?;
    let parsed: Value = serde_json::from_str(&content)?;
    Ok(parsed.get("oauthAccount").cloned())
}

/// Write Claude Desktop session and/or Claude Code CLI credentials.
pub fn write_live_credentials(
    account_id: &str,
    claude_ai_oauth: Option<&Value>,
    oauth_account: Option<&Value>,
    desktop_config_fields: Option<&Value>,
    has_desktop_cookies: bool,
) -> Result<()> {
    if has_desktop_cookies || desktop_config_fields.is_some() {
        restore_desktop_session(account_id, desktop_config_fields, has_desktop_cookies)?;
    }

    if let Some(cli_oauth) = claude_ai_oauth {
        let cred_path = claude_credentials_file()?;
        if let Some(parent) = cred_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file_root = if cred_path.exists() {
            fs::read_to_string(&cred_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({}))
        } else {
            json!({})
        };
        if let Some(obj) = file_root.as_object_mut() {
            obj.insert("claudeAiOauth".to_string(), cli_oauth.clone());
        }
        fs::write(&cred_path, serde_json::to_string_pretty(&file_root)?)
            .with_context(|| format!("Failed to write {}", cred_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&cred_path, fs::Permissions::from_mode(0o600))?;
        }

        #[cfg(target_os = "macos")]
        {
            let mut kc_root = Command::new("security")
                .args(["find-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE, "-w"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({}));
            if let Some(obj) = kc_root.as_object_mut() {
                obj.insert("claudeAiOauth".to_string(), cli_oauth.clone());
            }
            let kc_payload = serde_json::to_string(&kc_root)?;
            let acct = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
            let status = Command::new("security")
                .args([
                    "add-generic-password",
                    "-U",
                    "-s",
                    CLAUDE_KEYCHAIN_SERVICE,
                    "-a",
                    &acct,
                    "-w",
                    &kc_payload,
                ])
                .status()
                .context("Failed to update Claude Keychain entry")?;
            if !status.success() {
                anyhow::bail!("macOS Keychain update for Claude failed");
            }
        }
    }

    if let Some(acct_val) = oauth_account {
        let state_path = claude_state_file()?;
        if state_path.exists() {
            if let Ok(content) = fs::read_to_string(&state_path) {
                if let Ok(mut root) = serde_json::from_str::<Value>(&content) {
                    if let Some(obj) = root.as_object_mut() {
                        obj.insert("oauthAccount".to_string(), acct_val.clone());
                        let tmp = state_path.with_extension("json.tmp");
                        if fs::write(&tmp, serde_json::to_string_pretty(&root)?).is_ok() {
                            let _ = fs::rename(&tmp, &state_path);
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn remove_json_keys_atomic(path: &Path, keys: &[&str]) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let mut root: Value = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse {}", path.display()))?;
    if let Some(obj) = root.as_object_mut() {
        let mut changed = false;
        for &key in keys {
            if obj.remove(key).is_some() {
                changed = true;
            }
        }
        if changed {
            let tmp = path.with_extension("json.tmp");
            fs::write(&tmp, serde_json::to_string_pretty(&root)?)
                .with_context(|| format!("Failed to write {}", tmp.display()))?;
            fs::rename(&tmp, path)
                .with_context(|| format!("Failed to replace {}", path.display()))?;
        }
    }
    Ok(())
}

fn clear_desktop_cookies_in(support_dir: &Path) -> Result<()> {
    let cookie_dirs = [support_dir.join("Network"), support_dir.to_path_buf()];
    for dir in cookie_dirs {
        if !dir.exists() {
            continue;
        }
        for filename in ["Cookies", "Cookies-journal", "Cookies-wal", "Cookies-shm"] {
            let path = dir.join(filename);
            if let Err(err) = fs::remove_file(&path) {
                if err.kind() == std::io::ErrorKind::NotFound {
                    continue;
                }
                if cfg!(target_os = "windows") && err.raw_os_error() == Some(32) {
                    anyhow::bail!(
                        "Claude Desktop is still locking its Cookies file ({}). Close or force-close Claude Desktop first.",
                        path.display()
                    );
                }
                return Err(err).with_context(|| format!("Failed to remove {}", path.display()));
            }
        }
    }
    Ok(())
}

/// Clear local Claude Desktop and Claude Code CLI auth files without calling
/// server sign-out / revoking saved sessions or refresh tokens.
pub fn clear_live_auth() -> Result<()> {
    // Clear Claude Desktop first so a locked Cookies file fails fast before touching CLI auth.
    if let Ok(support_dir) = claude_desktop_support_dir() {
        if support_dir.exists() {
            clear_desktop_cookies_in(&support_dir)?;
            remove_json_keys_atomic(&support_dir.join("config.json"), DESKTOP_CONFIG_CLEAR_KEYS)?;
        }
    }

    // Claude Code CLI credentials
    if let Ok(cred_path) = claude_credentials_file() {
        match fs::remove_file(&cred_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Failed to remove {}", cred_path.display()));
            }
        }
    }

    if let Ok(state_path) = claude_state_file() {
        remove_json_keys_atomic(&state_path, &["oauthAccount"])?;
    }

    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("security")
            .args(["delete-generic-password", "-s", CLAUDE_KEYCHAIN_SERVICE])
            .output();
    }

    let mut store = load_provider_accounts(ProviderKind::Claude)?;
    if store.active_account_id.is_some() {
        store.active_account_id = None;
        save_provider_accounts(ProviderKind::Claude, &store)?;
    }

    Ok(())
}

pub fn extract_email(oauth_account: Option<&Value>) -> Option<String> {
    oauth_account
        .and_then(|v| v.get("emailAddress"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn extract_cli_account_uuid(oauth_account: Option<&Value>) -> Option<String> {
    oauth_account
        .and_then(|v| v.get("accountUuid"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn extract_plan(claude_ai_oauth: Option<&Value>) -> Option<String> {
    let oauth = claude_ai_oauth?;
    let sub_type = oauth
        .get("subscriptionType")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let rate_tier = oauth
        .get("rateLimitTier")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    if let Some(idx) = rate_tier.find("max_") {
        let rest = &rate_tier[idx + 4..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest[digits.len()..].starts_with('x') {
            return Some(format!("max {digits}x"));
        }
    }
    sub_type
}

pub fn import_current_account(name: String) -> Result<ProviderStoredAccount> {
    let (desktop_uuid, desktop_config_fields) = read_desktop_config_auth().unwrap_or((None, None));
    let cli_creds = read_live_cli_credentials().ok().flatten();

    let desktop_cookies_exist = claude_desktop_support_dir()
        .map(|d| desktop_cookies_path(&d).is_some())
        .unwrap_or(false);

    if !desktop_cookies_exist && cli_creds.is_none() {
        anyhow::bail!("No active Claude Desktop session or Claude Code login found");
    }

    let (claude_ai_oauth, oauth_account) = match (desktop_uuid.as_deref(), cli_creds) {
        (Some(d_uuid), Some((cli_oauth, cli_acct))) => {
            let cli_uuid = extract_cli_account_uuid(cli_acct.as_ref());
            if cli_uuid.as_deref() == Some(d_uuid) {
                (Some(cli_oauth), cli_acct)
            } else {
                (None, None)
            }
        }
        (None, Some((cli_oauth, cli_acct))) => (Some(cli_oauth), cli_acct),
        (_, None) => (None, None),
    };

    let email = extract_email(oauth_account.as_ref()).or_else(|| {
        desktop_uuid
            .as_deref()
            .map(|u| format!("Desktop ({})", &u[..u.len().min(8)]))
    });
    let plan_type = extract_plan(claude_ai_oauth.as_ref())
        .or_else(|| if desktop_cookies_exist { Some("desktop".to_string()) } else { None });

    let mut account = ProviderStoredAccount::new(
        ProviderKind::Claude,
        name,
        email,
        plan_type,
        ProviderCredentials::Claude {
            claude_ai_oauth,
            oauth_account,
            desktop_account_uuid: desktop_uuid,
            desktop_config_fields,
            has_desktop_cookies: false,
        },
    );

    if desktop_cookies_exist {
        let copied = snapshot_desktop_cookies(&account.id)?;
        if let ProviderCredentials::Claude {
            ref mut has_desktop_cookies,
            ..
        } = account.credentials
        {
            *has_desktop_cookies = copied;
        }
    }

    Ok(account)
}

pub fn import_from_file(path: &str, name: String) -> Result<ProviderStoredAccount> {
    let raw = fs::read_to_string(path).with_context(|| format!("Failed to read {path}"))?;
    let parsed: Value =
        serde_json::from_str(raw.trim()).with_context(|| format!("Invalid JSON in {path}"))?;
    let claude_ai_oauth = parsed
        .get("claudeAiOauth")
        .cloned()
        .unwrap_or_else(|| parsed.clone());
    if claude_ai_oauth
        .get("accessToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .is_none()
    {
        anyhow::bail!("File does not contain valid Claude OAuth credentials");
    }
    let oauth_account = parsed.get("oauthAccount").cloned();
    let email = extract_email(oauth_account.as_ref());
    let plan_type = extract_plan(Some(&claude_ai_oauth));

    Ok(ProviderStoredAccount::new(
        ProviderKind::Claude,
        name,
        email,
        plan_type,
        ProviderCredentials::Claude {
            claude_ai_oauth: Some(claude_ai_oauth),
            oauth_account,
            desktop_account_uuid: None,
            desktop_config_fields: None,
            has_desktop_cookies: false,
        },
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn file_sha256_hex(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(sha256_hex(&bytes))
}

fn cli_oauth_checksums(oauth: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(rt) = oauth
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        out.push(format!("rt:{}", sha256_hex(rt.as_bytes())));
    }
    if let Some(at) = oauth
        .get("accessToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        out.push(format!("at:{}", sha256_hex(at.as_bytes())));
    }
    out
}

fn cli_oauth_matches(a: &Value, b: &Value) -> bool {
    let ca = cli_oauth_checksums(a);
    let cb = cli_oauth_checksums(b);
    ca.iter().any(|x| cb.contains(x))
}

fn live_cli_matches_account(
    account: &ProviderStoredAccount,
    live_oauth: &Value,
    live_acct: Option<&Value>,
) -> bool {
    let ProviderCredentials::Claude {
        claude_ai_oauth: ref stored_oauth,
        oauth_account: ref stored_acct,
        ref desktop_account_uuid,
        ..
    } = account.credentials
    else {
        return false;
    };

    if let Some(stored) = stored_oauth.as_ref() {
        if cli_oauth_matches(stored, live_oauth) {
            return true;
        }
    }

    let stored_uuid =
        extract_cli_account_uuid(stored_acct.as_ref()).or_else(|| desktop_account_uuid.clone());
    let live_uuid = extract_cli_account_uuid(live_acct);
    if let (Some(su), Some(lu)) = (stored_uuid.as_deref(), live_uuid.as_deref()) {
        return su == lu;
    }

    let stored_email = account
        .email
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let live_email = extract_email(live_acct).map(|s| s.to_ascii_lowercase());
    matches!((stored_email.as_deref(), live_email.as_deref()), (Some(se), Some(le)) if se == le)
}

/// Reconcile `active_account_id` in `claude_accounts.json` against the actual live Claude
/// Desktop session (Cookies SHA-256 + `lastKnownAccountUuid`) and Claude Code CLI token checksum.
///
/// - Clears `active_account_id` to `None` when signed out or signed into an unsaved account.
/// - Switches `active_account_id` to the matching stored account when switched externally.
pub fn reconcile_active_account() {
    let Ok(mut store) = load_provider_accounts(ProviderKind::Claude) else {
        return;
    };
    if store.accounts.is_empty() {
        return;
    }

    let (live_desktop_uuid, _) = read_desktop_config_auth().unwrap_or((None, None));
    let live_cookies_path = claude_desktop_support_dir()
        .ok()
        .and_then(|dir| desktop_cookies_path(&dir));
    let live_cookies_sha = live_cookies_path.as_deref().and_then(file_sha256_hex);
    let live_cli = read_live_cli_credentials().ok().flatten();

    let has_desktop_signal = live_desktop_uuid.is_some() || live_cookies_sha.is_some();
    let has_any_live_auth = has_desktop_signal || live_cli.is_some() || live_cookies_path.is_some();

    let matched_id = if !has_any_live_auth {
        None
    } else if has_desktop_signal {
        // Prefer exact Desktop Cookies SHA-256 match (when unlocked), then Desktop account UUID.
        let by_cookies = live_cookies_sha.as_deref().and_then(|live_hash| {
            store
                .accounts
                .iter()
                .find(|a| {
                    let ProviderCredentials::Claude {
                        has_desktop_cookies,
                        ..
                    } = a.credentials
                    else {
                        return false;
                    };
                    if !has_desktop_cookies {
                        return false;
                    }
                    desktop_profile_dir(&a.id)
                        .ok()
                        .and_then(|d| file_sha256_hex(&d.join("Cookies")))
                        .as_deref()
                        == Some(live_hash)
                })
                .map(|a| a.id.clone())
        });

        let by_desktop_uuid = live_desktop_uuid.as_deref().and_then(|live_uuid| {
            store
                .accounts
                .iter()
                .find(|a| {
                    let ProviderCredentials::Claude {
                        ref desktop_account_uuid,
                        ref oauth_account,
                        ..
                    } = a.credentials
                    else {
                        return false;
                    };
                    desktop_account_uuid.as_deref() == Some(live_uuid)
                        || extract_cli_account_uuid(oauth_account.as_ref()).as_deref()
                            == Some(live_uuid)
                })
                .map(|a| a.id.clone())
        });

        by_cookies.or(by_desktop_uuid)
    } else if let Some((ref live_oauth, ref live_acct)) = live_cli {
        store
            .accounts
            .iter()
            .find(|a| live_cli_matches_account(a, live_oauth, live_acct.as_ref()))
            .map(|a| a.id.clone())
    } else {
        // Desktop Cookies file exists but is currently locked by a running Claude Desktop process
        // and config.json has no lastKnownAccountUuid; preserve current active_account_id rather
        // than clearing falsely on a locked file.
        store.active_account_id.clone()
    };

    if store.active_account_id != matched_id {
        store.active_account_id = matched_id;
        let _ = save_provider_accounts(ProviderKind::Claude, &store);
    }
}

/// Sync any live rotated Claude Desktop cookies / CLI tokens back into the currently active stored account.
pub fn sync_active_account_from_live() {
    let Ok(mut store) = load_provider_accounts(ProviderKind::Claude) else {
        return;
    };
    let Some(active_id) = store.active_account_id.clone() else {
        return;
    };

    let (live_desktop_uuid, live_desktop_cfg) =
        read_desktop_config_auth().unwrap_or((None, None));
    let live_cli = read_live_cli_credentials().ok().flatten();

    if let Some(account) = store.accounts.iter_mut().find(|a| a.id == active_id) {
        let cli_matches = live_cli
            .as_ref()
            .is_some_and(|(o, acct)| live_cli_matches_account(account, o, acct.as_ref()));

        if let ProviderCredentials::Claude {
            ref mut claude_ai_oauth,
            ref mut oauth_account,
            ref mut desktop_account_uuid,
            ref mut desktop_config_fields,
            ref mut has_desktop_cookies,
        } = account.credentials
        {
            let desktop_matches = matches!(
                (desktop_account_uuid.as_deref(), live_desktop_uuid.as_deref()),
                (Some(su), Some(lu)) if su == lu
            );
            if desktop_matches {
                if let Ok(true) = snapshot_desktop_cookies(&active_id) {
                    *has_desktop_cookies = true;
                }
                if live_desktop_cfg.is_some() {
                    *desktop_config_fields = live_desktop_cfg;
                }
            }

            if cli_matches {
                if let Some((live_oauth, live_acct)) = live_cli {
                    *claude_ai_oauth = Some(live_oauth);
                    if live_acct.is_some() {
                        *oauth_account = live_acct;
                    }
                }
            }
        }
        let _ = save_provider_accounts(ProviderKind::Claude, &store);
    }
}

/// If the live Claude Code CLI credentials currently belong to `account` and have a
/// newer `expiresAt` (e.g. Claude Code rotated/renewed them in another terminal),
/// persist and return the refreshed account so we never reuse a rotated refresh token.
fn sync_account_with_live_if_matching(account: &ProviderStoredAccount) -> ProviderStoredAccount {
    let Ok(Some((live_oauth, live_acct))) = read_live_cli_credentials() else {
        return account.clone();
    };
    let ProviderCredentials::Claude {
        claude_ai_oauth: ref stored_oauth_opt,
        oauth_account: ref stored_acct_opt,
        ref desktop_account_uuid,
        ref desktop_config_fields,
        has_desktop_cookies,
    } = account.credentials
    else {
        return account.clone();
    };

    let stored_uuid = extract_cli_account_uuid(stored_acct_opt.as_ref())
        .or_else(|| desktop_account_uuid.clone());
    let live_uuid = extract_cli_account_uuid(live_acct.as_ref());
    let stored_email = account
        .email
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let live_email = extract_email(live_acct.as_ref()).map(|s| s.to_ascii_lowercase());

    let matches = match (stored_uuid.as_deref(), live_uuid.as_deref()) {
        (Some(su), Some(lu)) => su == lu,
        _ => matches!((stored_email.as_deref(), live_email.as_deref()), (Some(se), Some(le)) if se == le),
    };
    if !matches {
        return account.clone();
    }

    let live_exp = live_oauth
        .get("expiresAt")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let stored_exp = stored_oauth_opt
        .as_ref()
        .and_then(|v| v.get("expiresAt"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let live_token = live_oauth.get("accessToken").and_then(|v| v.as_str());
    let stored_token = stored_oauth_opt
        .as_ref()
        .and_then(|v| v.get("accessToken"))
        .and_then(|v| v.as_str());

    if live_exp <= stored_exp || live_token == stored_token {
        return account.clone();
    }

    let new_creds = ProviderCredentials::Claude {
        claude_ai_oauth: Some(live_oauth.clone()),
        oauth_account: live_acct.or_else(|| stored_acct_opt.clone()),
        desktop_account_uuid: desktop_account_uuid.clone(),
        desktop_config_fields: desktop_config_fields.clone(),
        has_desktop_cookies,
    };
    if let Ok(updated) = update_provider_account_credentials(
        ProviderKind::Claude,
        &account.id,
        new_creds,
        None,
        extract_plan(Some(&live_oauth)),
    ) {
        return updated;
    }

    account.clone()
}

fn parse_anthropic_error(body_text: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(body_text).ok()?;
    let message = val
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|v| v.as_str())
        .or_else(|| val.get("error_description").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let code = val
        .get("error")
        .and_then(|e| e.get("details"))
        .and_then(|d| d.get("error_code"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match code {
        Some(c) => Some(format!("{message} ({c})")),
        None => Some(message.to_string()),
    }
}

/// Refresh Claude OAuth tokens using the stored `refreshToken` and persist rotated tokens.
async fn refresh_claude_tokens(
    client: &reqwest::Client,
    account: &ProviderStoredAccount,
) -> Result<ProviderStoredAccount> {
    let ProviderCredentials::Claude {
        ref claude_ai_oauth,
        ref oauth_account,
        ref desktop_account_uuid,
        ref desktop_config_fields,
        has_desktop_cookies,
    } = account.credentials
    else {
        anyhow::bail!("Invalid credential type for Claude");
    };

    let Some(cli_oauth) = claude_ai_oauth.as_ref() else {
        anyhow::bail!("No Claude Code OAuth token stored for this account");
    };

    let refresh_token = cli_oauth
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .context("No refreshToken available for Claude account")?;

    let resp = client
        .post(CLAUDE_OAUTH_TOKEN_URL)
        .header("Content-Type", "application/json")
        .header("User-Agent", CLAUDE_USER_AGENT)
        .json(&json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": CLAUDE_OAUTH_CLIENT_ID
        }))
        .send()
        .await
        .context("Failed to send Claude OAuth refresh request")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        let detail = parse_anthropic_error(&err_body)
            .unwrap_or_else(|| status.to_string());
        if status == StatusCode::TOO_MANY_REQUESTS {
            anyhow::bail!("Claude OAuth refresh rate limited (429): {detail}. Try again in a minute.");
        }
        anyhow::bail!(
            "Claude token refresh failed ({status}): {detail}. Re-authenticate in Claude Code and re-import."
        );
    }

    let body: Value = resp.json().await.context("Invalid refresh token response")?;
    let new_access = body
        .get("access_token")
        .and_then(|v| v.as_str())
        .context("Refresh response missing access_token")?;
    let new_refresh = body
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or(refresh_token);
    let expires_in = body
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600);
    let new_expires_at_ms = (Utc::now().timestamp() + expires_in) * 1000;

    let mut updated_oauth = cli_oauth.clone();
    if let Some(obj) = updated_oauth.as_object_mut() {
        obj.insert("accessToken".to_string(), json!(new_access));
        obj.insert("refreshToken".to_string(), json!(new_refresh));
        obj.insert("expiresAt".to_string(), json!(new_expires_at_ms));
    }

    let new_creds = ProviderCredentials::Claude {
        claude_ai_oauth: Some(updated_oauth.clone()),
        oauth_account: oauth_account.clone(),
        desktop_account_uuid: desktop_account_uuid.clone(),
        desktop_config_fields: desktop_config_fields.clone(),
        has_desktop_cookies,
    };
    let updated = update_provider_account_credentials(
        ProviderKind::Claude,
        &account.id,
        new_creds,
        None,
        extract_plan(Some(&updated_oauth)),
    )?;

    // Only propagate rotated CLI tokens to live ~/.claude/.credentials.json if the live CLI
    // credentials ALREADY belong to this exact account (verified by token checksum / identity).
    // Never overwrite live CLI auth when the user signed out or switched externally.
    if let Ok(Some((live_oauth, live_acct))) = read_live_cli_credentials() {
        if live_cli_matches_account(account, &live_oauth, live_acct.as_ref()) {
            let _ = write_live_credentials(
                &account.id,
                Some(&updated_oauth),
                oauth_account.as_ref(),
                None,
                false,
            );
        }
    }

    Ok(updated)
}

async fn ensure_fresh_access_token(
    client: &reqwest::Client,
    account: &ProviderStoredAccount,
) -> Result<(ProviderStoredAccount, String, bool)> {
    let account = sync_account_with_live_if_matching(account);
    let ProviderCredentials::Claude {
        ref claude_ai_oauth,
        ..
    } = account.credentials
    else {
        anyhow::bail!("Invalid credential type for Claude");
    };

    let Some(cli_oauth) = claude_ai_oauth.as_ref() else {
        anyhow::bail!("Desktop-only session — sign in to Claude Code CLI to check quota or warm up.");
    };

    let expires_at_ms = cli_oauth
        .get("expiresAt")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let now_ms = Utc::now().timestamp_millis();

    let (working_account, refreshed_now) = if expires_at_ms > 0 && now_ms + 60_000 >= expires_at_ms
    {
        (refresh_claude_tokens(client, &account).await?, true)
    } else {
        (account, false)
    };

    let ProviderCredentials::Claude {
        ref claude_ai_oauth,
        ..
    } = working_account.credentials
    else {
        anyhow::bail!("Invalid credential type for Claude");
    };
    let token = claude_ai_oauth
        .as_ref()
        .and_then(|v| v.get("accessToken"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .context("Missing Claude accessToken")?
        .to_string();

    Ok((working_account, token, refreshed_now))
}

fn parse_claude_usage_payload(account_id: &str, plan_type: Option<String>, body: &Value) -> UsageInfo {
    let parse_window = |node: Option<&Value>| -> Option<(f64, Option<i64>)> {
        let obj = node?;
        let util = obj.get("utilization").and_then(|v| v.as_f64())?;
        if !util.is_finite() {
            return None;
        }
        let reset = obj
            .get("resets_at")
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());
        Some((util.clamp(0.0, 100.0), reset))
    };

    let five_hour = parse_window(body.get("five_hour"));
    let seven_day = parse_window(body.get("seven_day"));
    let seven_day_sonnet = parse_window(body.get("seven_day_sonnet"));
    let seven_day_opus = parse_window(body.get("seven_day_opus"));

    if five_hour.is_none()
        && seven_day.is_none()
        && seven_day_sonnet.is_none()
        && seven_day_opus.is_none()
    {
        return UsageInfo::error(
            account_id.to_string(),
            "Anthropic returned no usage windows for this account (Free plan or no active subscription)."
                .to_string(),
        );
    }

    let mut windows = Vec::new();
    if let Some((used, reset)) = five_hour {
        windows.push(UsageWindow {
            id: "five_hour".to_string(),
            label: "5h limit".to_string(),
            used_percent: used,
            window_minutes: Some(300),
            resets_at: reset,
        });
    }
    if let Some((used, reset)) = seven_day {
        windows.push(UsageWindow {
            id: "seven_day".to_string(),
            label: "7d limit".to_string(),
            used_percent: used,
            window_minutes: Some(10080),
            resets_at: reset,
        });
    }
    if let Some((used, reset)) = seven_day_sonnet {
        windows.push(UsageWindow {
            id: "seven_day_sonnet".to_string(),
            label: "7d Sonnet".to_string(),
            used_percent: used,
            window_minutes: Some(10080),
            resets_at: reset,
        });
    }
    if let Some((used, reset)) = seven_day_opus {
        windows.push(UsageWindow {
            id: "seven_day_opus".to_string(),
            label: "7d Opus".to_string(),
            used_percent: used,
            window_minutes: Some(10080),
            resets_at: reset,
        });
    }

    let has_model_specific = seven_day_sonnet.is_some() || seven_day_opus.is_some();

    UsageInfo {
        account_id: account_id.to_string(),
        plan_type,
        primary_used_percent: five_hour.map(|(u, _)| u),
        primary_window_minutes: five_hour.map(|_| 300),
        primary_resets_at: five_hour.and_then(|(_, r)| r),
        secondary_used_percent: seven_day.map(|(u, _)| u),
        secondary_window_minutes: seven_day.map(|_| 10080),
        secondary_resets_at: seven_day.and_then(|(_, r)| r),
        windows: if has_model_specific {
            Some(windows)
        } else {
            None
        },
        has_credits: None,
        unlimited_credits: None,
        credits_balance: None,
        error: None,
    }
}

/// Fetch Claude OAuth 5h and 7d quota remaining via `GET /api/oauth/usage`.
pub async fn get_usage(account: &ProviderStoredAccount) -> Result<UsageInfo> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let (mut working_account, access_token, refreshed_now) =
        match ensure_fresh_access_token(&client, account).await {
            Ok(res) => res,
            Err(e) => {
                return Ok(UsageInfo::error(account.id.clone(), e.to_string()));
            }
        };

    let mut resp = send_usage_request(&client, &access_token).await?;
    if resp.status() == StatusCode::UNAUTHORIZED && !refreshed_now {
        match refresh_claude_tokens(&client, &working_account).await {
            Ok(refreshed) => {
                working_account = refreshed;
                if let ProviderCredentials::Claude {
                    claude_ai_oauth: Some(ref cli_oauth),
                    ..
                } = working_account.credentials
                {
                    if let Some(tok) = cli_oauth.get("accessToken").and_then(|v| v.as_str()) {
                        resp = send_usage_request(&client, tok).await?;
                    }
                }
            }
            Err(e) => {
                return Ok(UsageInfo::error(account.id.clone(), e.to_string()));
            }
        }
    }

    let status = resp.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Ok(UsageInfo::error(
            account.id.clone(),
            "Rate limited (429) — try again in a minute.".to_string(),
        ));
    }
    if !status.is_success() {
        let err_body = resp.text().await.unwrap_or_default();
        let detail = parse_anthropic_error(&err_body)
            .unwrap_or_else(|| format!("Claude API error: {status}"));
        return Ok(UsageInfo::error(account.id.clone(), detail));
    }

    let body: Value = resp
        .json()
        .await
        .context("Failed to parse Claude usage response")?;

    let mut info = parse_claude_usage_payload(&account.id, working_account.plan_type.clone(), &body);
    if info.error.is_some() {
        info.plan_type = working_account.plan_type.clone();
    }
    Ok(info)
}

async fn send_usage_request(
    client: &reqwest::Client,
    access_token: &str,
) -> Result<reqwest::Response> {
    client
        .get(CLAUDE_USAGE_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", CLAUDE_OAUTH_BETA_HEADER)
        .header("User-Agent", CLAUDE_USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await
        .context("Failed to fetch Claude usage")
}

/// Send a minimal 1-token request to warm up the Claude account quota window.
pub async fn warmup(account: &ProviderStoredAccount) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let (working_account, mut access_token, refreshed_now) =
        ensure_fresh_access_token(&client, account).await?;

    let mut did_refresh = refreshed_now;
    let mut last_error = String::new();

    for &model in CLAUDE_WARMUP_MODELS {
        let mut resp = send_warmup_request(&client, &access_token, model).await?;
        if resp.status() == StatusCode::UNAUTHORIZED && !did_refresh {
            did_refresh = true;
            let refreshed = refresh_claude_tokens(&client, &working_account).await?;
            if let ProviderCredentials::Claude {
                claude_ai_oauth: Some(ref cli_oauth),
                ..
            } = refreshed.credentials
            {
                if let Some(tok) = cli_oauth.get("accessToken").and_then(|v| v.as_str()) {
                    access_token = tok.to_string();
                    resp = send_warmup_request(&client, &access_token, model).await?;
                }
            }
        }

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }

        let err_body = resp.text().await.unwrap_or_default();
        let detail = parse_anthropic_error(&err_body)
            .unwrap_or_else(|| format!("status {status}"));
        eprintln!("[claude] warmup ({model}) error ({status}): {err_body}");
        last_error = format!("Claude warm-up failed ({status}): {detail}");

        // Only retry with another model if the model ID itself wasn't found.
        if status != StatusCode::NOT_FOUND {
            anyhow::bail!("{last_error}");
        }
    }

    anyhow::bail!("{last_error}")
}

async fn send_warmup_request(
    client: &reqwest::Client,
    access_token: &str,
    model: &str,
) -> Result<reqwest::Response> {
    client
        .post(CLAUDE_MESSAGES_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", CLAUDE_MESSAGES_BETA_HEADER)
        .header("User-Agent", CLAUDE_USER_AGENT)
        .header("x-app", "cli")
        .json(&json!({
            "model": model,
            "max_tokens": 1,
            "system": [
                {
                    "type": "text",
                    "text": "You are Claude Code, Anthropic's official CLI for Claude."
                }
            ],
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .context("Failed to send Claude warm-up request")
}

// ============================================================================
// Process detection, close, and reopen
// ============================================================================

pub fn check_processes() -> Result<ProviderProcessInfo> {
    let (pids, background_count) = find_claude_processes()?;
    let count = pids.len();
    Ok(ProviderProcessInfo {
        count,
        background_count,
        can_switch: count == 0,
        pids,
    })
}

pub fn ensure_not_running() -> Result<(), String> {
    let (pids, _) = find_claude_processes().map_err(|e| e.to_string())?;
    if pids.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Cannot switch accounts while {} Claude process{} running",
        pids.len(),
        if pids.len() == 1 { " is" } else { "es are" }
    ))
}

fn find_claude_processes() -> Result<(Vec<u32>, usize)> {
    #[cfg(unix)]
    {
        let output = Command::new("ps")
            .args(["-axo", "pid=,tty=,command="])
            .output()
            .context("Failed to inspect processes")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut pids = Vec::new();
        let mut bg = 0usize;
        let my_pid = std::process::id();

        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(pid_str) = parts.next() else { continue };
            let Some(tty) = parts.next() else { continue };
            let cmd = parts.collect::<Vec<_>>().join(" ");
            let Ok(pid) = pid_str.parse::<u32>() else { continue };
            if pid == my_pid {
                continue;
            }
            let lower = cmd.to_ascii_lowercase();
            if lower.contains("codex-switcher") || lower.contains("claude code url handler") {
                continue;
            }

            let is_desktop =
                cmd.contains("/Claude.app/Contents/MacOS/Claude") && !cmd.contains("--type=");
            let first = cmd.split_whitespace().next().unwrap_or("");
            let is_cli = first == "claude" || first.ends_with("/claude");
            let has_tty = tty != "??" && tty != "?";

            if is_desktop || (is_cli && has_tty) {
                pids.push(pid);
            } else if is_cli {
                bg += 1;
            }
        }
        pids.sort_unstable();
        pids.dedup();
        Ok((pids, bg))
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let my_pid = std::process::id();
        if let Ok(procs) = crate::commands::windows_native::processes_named(&["claude.exe"]) {
            let mut pids: Vec<u32> = procs
                .into_iter()
                .filter(|p| p.process_id != my_pid && is_windows_claude_desktop_process(p))
                .map(|p| p.process_id)
                .collect();
            pids.sort_unstable();
            pids.dedup();
            return Ok((pids, 0));
        }

        let output = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("Failed to inspect Windows processes")?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut pids = Vec::new();

        for line in stdout.lines() {
            let cols: Vec<&str> = line.split("\",\"").collect();
            if cols.len() < 2 {
                continue;
            }
            let image = cols[0].trim_matches('"').to_ascii_lowercase();
            let pid_str = cols[1].trim_matches('"');
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if pid == my_pid {
                continue;
            }
            if image == "claude.exe" {
                pids.push(pid);
            }
        }
        pids.sort_unstable();
        pids.dedup();
        Ok((pids, 0))
    }

    #[cfg(all(not(unix), not(target_os = "windows")))]
    {
        Ok((Vec::new(), 0))
    }
}

pub fn kill_processes(force_close: bool) -> Result<KillProviderProcessesResult> {
    let (pids, _) = find_claude_processes()?;
    let targeted_count = pids.len();

    #[cfg(target_os = "macos")]
    {
        if !force_close && !pids.is_empty() {
            let _ = Command::new("/usr/bin/osascript")
                .args([
                    "-e",
                    r#"tell application id "com.anthropic.claudefordesktop" to quit"#,
                ])
                .status();
            wait_for_exit(&pids, Duration::from_secs(5));
        }

        let signal = if force_close { "-9" } else { "-TERM" };
        for &pid in &pids {
            if process_exists(pid) {
                let _ = Command::new("/bin/kill")
                    .args([signal, &pid.to_string()])
                    .status();
            }
        }
        wait_for_exit(&pids, Duration::from_secs(3));

        let killed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| !process_exists(*pid))
            .collect();
        let failed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| process_exists(*pid))
            .collect();

        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids,
            failed_pids,
        })
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        for &pid in &pids {
            let pid_arg = pid.to_string();
            let mut args = vec!["/PID", pid_arg.as_str()];
            if force_close {
                args.insert(0, "/F");
                args.insert(1, "/T");
            }
            let _ = Command::new("taskkill")
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        let wait_limit = if force_close {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(4)
        };
        let start = Instant::now();
        let mut remaining = find_claude_processes().map(|(p, _)| p).unwrap_or_default();
        while !remaining.is_empty() && start.elapsed() < wait_limit {
            std::thread::sleep(Duration::from_millis(150));
            remaining = find_claude_processes().map(|(p, _)| p).unwrap_or_default();
        }
        let killed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| !remaining.contains(pid))
            .collect();
        let failed_pids: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| remaining.contains(pid))
            .collect();

        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids,
            failed_pids,
        })
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids: Vec::new(),
            failed_pids: pids,
        })
    }
}

pub fn open_app() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if Command::new("open")
            .args(["-b", "com.anthropic.claudefordesktop"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        if Command::new("open")
            .args(["-a", "Claude"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        anyhow::bail!("Claude app is not installed or could not be opened");
    }

    #[cfg(target_os = "windows")]
    {
        let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let candidates = [
            PathBuf::from(&local_app)
                .join("AnthropicClaude")
                .join("claude.exe"),
            PathBuf::from(&local_app)
                .join("Programs")
                .join("claude-desktop")
                .join("Claude.exe"),
        ];
        for exe in candidates {
            if exe.exists() {
                Command::new(&exe)
                    .spawn()
                    .with_context(|| format!("Failed to launch {}", exe.display()))?;
                return Ok(());
            }
        }

        if let Some(app_id) = find_windows_claude_desktop_app_id() {
            let shell_target = format!("shell:AppsFolder\\{app_id}");
            match crate::commands::windows_native::shell_open(&shell_target) {
                crate::commands::windows_native::ShellOpen::Opened
                | crate::commands::windows_native::ShellOpen::TimedOut => return Ok(()),
                crate::commands::windows_native::ShellOpen::Failed => {}
            }

            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            let status = Command::new("powershell.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "$ErrorActionPreference = 'Stop'; Start-Process ('shell:AppsFolder\\' + $env:CODEX_SWITCHER_CLAUDE_APP_ID)",
                ])
                .env("CODEX_SWITCHER_CLAUDE_APP_ID", &app_id)
                .status()
                .context("Failed to launch Claude Desktop on Windows")?;
            if status.success() {
                return Ok(());
            }
        }

        anyhow::bail!("Claude Desktop app is not installed or could not be opened");
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        anyhow::bail!("Opening Claude is currently supported on macOS and Windows");
    }
}

#[cfg(target_os = "windows")]
fn is_windows_claude_desktop_process(proc: &crate::commands::windows_native::NativeProcess) -> bool {
    let exe_lower = proc.executable_path.to_ascii_lowercase();
    let cmd_lower = proc.command_line.to_ascii_lowercase();
    exe_lower.contains("\\windowsapps\\claude_")
        || exe_lower.contains("\\anthropicclaude\\")
        || exe_lower.contains("\\claude-desktop\\")
        || (cmd_lower.contains("--user-data-dir=") && cmd_lower.contains("\\claude"))
}

#[cfg(target_os = "windows")]
fn find_windows_claude_desktop_app_id() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let script = r#"
$ErrorActionPreference = 'Stop'
foreach ($pkg in (Get-AppxPackage -Name 'Claude*')) {
  foreach ($app in (Get-AppxPackageManifest -Package $pkg.PackageFullName).Package.Applications.Application) {
    if ($app.Id) {
      Write-Output ($pkg.PackageFamilyName + '!' + $app.Id)
      exit 0
    }
  }
}
$start = Get-StartApps | Where-Object { $_.AppID -like 'Claude_*!*' } | Select-Object -First 1
if ($start -and $start.AppID) {
  Write-Output $start.AppID
  exit 0
}
exit 1
"#;
    let output = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .ok()?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let valid = output.status.success()
        && !id.is_empty()
        && id.split('!').count() == 2
        && !id.ends_with('!')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-!".contains(c));
    valid.then_some(id)
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .any(|v| v == pid.to_string())
        })
        .unwrap_or(false)
}

#[cfg(unix)]
fn wait_for_exit(pids: &[u32], timeout: Duration) {
    let start = Instant::now();
    while pids.iter().any(|&p| process_exists(p)) && start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_max_multiplier_and_pro_plans() {
        assert_eq!(
            extract_plan(Some(&json!({
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_5x"
            }))),
            Some("max 5x".to_string())
        );
        assert_eq!(
            extract_plan(Some(&json!({
                "subscriptionType": "pro",
                "rateLimitTier": "default_claude_ai"
            }))),
            Some("pro".to_string())
        );
    }

    #[test]
    fn parses_claude_usage_windows_including_model_limits() {
        let body = json!({
            "five_hour": { "utilization": 12.0, "resets_at": "2026-12-13T18:00:00Z" },
            "seven_day": { "utilization": 45.0, "resets_at": "2026-12-19T00:00:00Z" },
            "seven_day_sonnet": { "utilization": 20.0, "resets_at": "2026-12-19T00:00:00Z" }
        });
        let info = parse_claude_usage_payload("acc-1", Some("pro".into()), &body);
        assert!(info.error.is_none());
        assert_eq!(info.primary_used_percent, Some(12.0));
        assert_eq!(info.secondary_used_percent, Some(45.0));
        assert_eq!(info.windows.as_ref().map(Vec::len), Some(3));
    }

    #[test]
    fn removes_claude_auth_keys_from_config_and_state_files_preserving_other_fields() {
        let dir = std::env::temp_dir().join(format!(
            "codex-switcher-claude-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();

        let desktop_cfg = dir.join("config.json");
        fs::write(
            &desktop_cfg,
            serde_json::to_string_pretty(&json!({
                "lastKnownAccountUuid": "uuid-123",
                "oauth:tokenCache": { "token": "secret" },
                "bootSideSessions": ["s1"],
                "windowSizeWasSignedIn": true,
                "theme": "system"
            }))
            .unwrap(),
        )
        .unwrap();

        remove_json_keys_atomic(&desktop_cfg, DESKTOP_CONFIG_CLEAR_KEYS).unwrap();

        let after_cfg: Value =
            serde_json::from_str(&fs::read_to_string(&desktop_cfg).unwrap()).unwrap();
        assert!(after_cfg.get("lastKnownAccountUuid").is_none());
        assert!(after_cfg.get("oauth:tokenCache").is_none());
        assert!(after_cfg.get("bootSideSessions").is_none());
        assert!(after_cfg.get("windowSizeWasSignedIn").is_none());
        assert_eq!(
            after_cfg.get("theme").and_then(Value::as_str),
            Some("system")
        );
        assert!(!desktop_cfg.with_extension("json.tmp").exists());

        let cli_state = dir.join(".claude.json");
        fs::write(
            &cli_state,
            serde_json::to_string_pretty(&json!({
                "oauthAccount": { "emailAddress": "alice@example.com" },
                "numStartups": 42
            }))
            .unwrap(),
        )
        .unwrap();

        remove_json_keys_atomic(&cli_state, &["oauthAccount"]).unwrap();

        let after_cli: Value =
            serde_json::from_str(&fs::read_to_string(&cli_state).unwrap()).unwrap();
        assert!(after_cli.get("oauthAccount").is_none());
        assert_eq!(
            after_cli.get("numStartups").and_then(Value::as_i64),
            Some(42)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clears_desktop_cookies_and_sidecars_in_network_and_root_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "codex-switcher-claude-cookies-test-{}",
            uuid::Uuid::new_v4()
        ));
        let net_dir = dir.join("Network");
        fs::create_dir_all(&net_dir).unwrap();

        for base in [&net_dir, &dir] {
            for name in ["Cookies", "Cookies-journal", "Cookies-wal", "Cookies-shm"] {
                fs::write(base.join(name), b"sqlite").unwrap();
            }
        }
        let unrelated = dir.join("Preferences");
        fs::write(&unrelated, b"{}").unwrap();

        clear_desktop_cookies_in(&dir).unwrap();

        for base in [&net_dir, &dir] {
            for name in ["Cookies", "Cookies-journal", "Cookies-wal", "Cookies-shm"] {
                assert!(!base.join(name).exists());
            }
        }
        assert!(unrelated.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
