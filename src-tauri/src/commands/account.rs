//! Account management Tauri commands

use crate::auth::{
    acquire_auth_operation_lock, create_chatgpt_account_from_refresh_token,
    ensure_chatgpt_tokens_fresh_locked, get_active_account, import_from_auth_json,
    import_from_auth_json_contents, live_auth_matches_account, load_accounts, mutate_accounts,
    mutate_accounts_with_auth, read_current_auth, remove_account, switch_to_account,
    sync_active_account_tokens, validate_imported_store,
};
use crate::types::{AccountInfo, AccountsStore, AuthData, ImportAccountsSummary, StoredAccount};

#[cfg(not(test))]
use super::process::ensure_codex_not_running;

use anyhow::Context;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use futures::{stream, StreamExt};
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use sha2::Sha256;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};

const SLIM_EXPORT_PREFIX: &str = "css1.";
const SLIM_FORMAT_VERSION: u8 = 1;
const SLIM_AUTH_API_KEY: u8 = 0;
const SLIM_AUTH_CHATGPT: u8 = 1;

const FULL_FILE_MAGIC: &[u8; 4] = b"CSWF";
const FULL_FILE_VERSION: u8 = 2;
const FULL_SALT_LEN: usize = 16;
const FULL_NONCE_LEN: usize = 24;
const FULL_KDF_ITERATIONS: u32 = 210_000;
const LEGACY_V1_PASSPHRASE: &str = "gT7kQ9mV2xN4pL8sR1dH6zW3cB5yF0uJ_aE7nK2tP9vM4rX1";

const MAX_IMPORT_JSON_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const MAX_IMPORT_FILE_BYTES: u64 = 8 * 1024 * 1024;
const SLIM_IMPORT_CONCURRENCY: usize = 6;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SlimPayload {
    #[serde(rename = "v")]
    version: u8,
    #[serde(rename = "a", skip_serializing_if = "Option::is_none")]
    active_name: Option<String>,
    #[serde(rename = "c")]
    accounts: Vec<SlimAccountPayload>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SlimAccountPayload {
    #[serde(rename = "n")]
    name: String,
    #[serde(rename = "t")]
    auth_type: u8,
    #[serde(rename = "k", skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(rename = "r", skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
}

/// List all accounts with their info
#[tauri::command]
pub async fn list_accounts() -> Result<Vec<AccountInfo>, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    let masked: HashSet<_> = store.masked_account_ids.iter().collect();
    let accounts: Vec<AccountInfo> = store
        .accounts
        .iter()
        .map(|a| {
            let mut info = AccountInfo::from_stored(a, active_id);
            info.is_masked = Some(masked.contains(&a.id));
            super::usage::apply_cached_account_metadata(&mut info);
            info
        })
        .collect();

    Ok(accounts)
}

#[tauri::command]
pub async fn preview_account_recovery(
) -> Result<Option<crate::auth::recovery::RecoveryPreview>, String> {
    crate::auth::recovery::preview_recovery().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn restore_account_list(revision: String) -> Result<(), String> {
    let _auth_guard = acquire_auth_operation_lock()
        .await
        .map_err(|e| e.to_string())?;
    crate::auth::recovery::restore_confirmed(&revision).map_err(|e| e.to_string())
}

/// Get the currently active account
#[tauri::command]
pub async fn get_active_account_info() -> Result<Option<AccountInfo>, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    if let Some(active) = get_active_account().map_err(|e| e.to_string())? {
        let mut info = AccountInfo::from_stored(&active, active_id);
        super::usage::apply_cached_account_metadata(&mut info);
        Ok(Some(info))
    } else {
        Ok(None)
    }
}

/// The active account, only while Codex is really signed in to it. Automatic
/// switching must not act on a saved account that is not the live login.
#[tauri::command]
pub async fn get_live_active_account_info() -> Result<Option<AccountInfo>, String> {
    let live = read_current_auth().map_err(|e| e.to_string())?;
    let active = get_active_account().map_err(|e| e.to_string())?;
    match (active, live) {
        (Some(active), Some(live)) if live_auth_matches_account(&active, &live) => {
            Ok(Some(AccountInfo::from_stored(&active, Some(&active.id))))
        }
        _ => Ok(None),
    }
}

/// Add an account from an auth.json file
#[tauri::command]
pub async fn add_account_from_file(
    path: String,
    name: String,
    skip_duplicate: Option<bool>,
) -> Result<super::AccountAddition, String> {
    let account = import_from_auth_json(&path, name).map_err(|e| e.to_string())?;
    super::replacement::add_or_confirm(account, skip_duplicate.unwrap_or(false))
}

pub async fn add_account_from_auth_json_text(
    name: String,
    contents: String,
    skip_duplicate: Option<bool>,
) -> Result<super::AccountAddition, String> {
    let account = import_from_auth_json_contents(&contents, name).map_err(|e| e.to_string())?;
    super::replacement::add_or_confirm(account, skip_duplicate.unwrap_or(false))
}

/// Switch to a different account
#[tauri::command]
pub async fn switch_account(account_id: String) -> Result<(), String> {
    switch_account_by_id(&account_id).await
}

#[tauri::command]
pub async fn switch_account_if_current(
    account_id: String,
    expected_active_id: Option<String>,
) -> Result<(), String> {
    switch_account_checked(
        &account_id,
        SwitchGuard::Current(expected_active_id.as_deref()),
    )
    .await
}

pub async fn switch_account_by_id(account_id: &str) -> Result<(), String> {
    switch_account_checked(account_id, SwitchGuard::Manual).await
}

#[derive(Clone, Copy)]
enum SwitchGuard<'a> {
    Manual,
    // A first switch can also be retried when both stored and live logins are absent.
    Current(Option<&'a str>),
}

async fn switch_account_checked(account_id: &str, guard: SwitchGuard<'_>) -> Result<(), String> {
    let _auth_guard = acquire_auth_operation_lock()
        .await
        .map_err(|e| e.to_string())?;
    let store = load_accounts().map_err(|e| e.to_string())?;
    // Check under the same auth lock used by native tray switches.
    if matches!(guard, SwitchGuard::Current(expected) if store.active_account_id.as_deref() != expected)
    {
        return Err("The active account changed; automatic switch cancelled".into());
    }

    let target_index = store
        .accounts
        .iter()
        .position(|account| account.id == account_id)
        .ok_or_else(|| format!("Account not found: {account_id}"))?;

    // Healthy active account clicks (including native tray clicks) must stay a
    // no-op. Read auth before process checks: no write, process interruption,
    // token refresh or last-used update is needed when it already matches.
    let already_active = store.active_account_id.as_deref() == Some(account_id);
    let live_auth = read_current_auth().map_err(|e| e.to_string())?;
    if let SwitchGuard::Current(source) = guard {
        let signed_in = match (source, live_auth.as_ref()) {
            (None, None) => true,
            (Some(id), Some(live)) => store
                .accounts
                .iter()
                .find(|account| account.id == id)
                .is_some_and(|account| live_auth_matches_account(account, live)),
            _ => false,
        };
        if !signed_in {
            return Err(
                "Codex is signed in to a different account; automatic switch cancelled".into(),
            );
        }
        #[cfg(not(test))]
        super::process::ensure_no_codex_sessions()?;
    }
    let matching_live = live_auth.as_ref().filter(|auth| {
        store
            .active_account_id
            .as_ref()
            .and_then(|id| store.accounts.iter().find(|account| &account.id == id))
            .is_some_and(|account| live_auth_matches_account(account, auth))
    });
    #[cfg(not(test))]
    if !already_active || matching_live.is_none() {
        ensure_codex_not_running()?;
    }

    if let Some(auth) = matching_live {
        mutate_accounts(|latest| {
            anyhow::ensure!(
                latest.active_account_id == store.active_account_id,
                "Active account changed"
            );
            sync_active_account_tokens(latest, auth);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        if already_active {
            return Ok(());
        }
    }

    let account = ensure_chatgpt_tokens_fresh_locked(&store.accounts[target_index])
        .await
        .map_err(|e| e.to_string())?;

    #[cfg(not(test))]
    match guard {
        SwitchGuard::Manual => ensure_codex_not_running()?,
        SwitchGuard::Current(_) => super::process::ensure_no_codex_sessions()?,
    }

    // The network request may have taken seconds. Do not activate a deleted
    // account, clobber a later login, or save an outdated copy of the list.
    mutate_accounts_with_auth(
        |latest| {
            anyhow::ensure!(
                latest.active_account_id == store.active_account_id,
                "Active account changed"
            );
            let target = latest
                .accounts
                .iter_mut()
                .find(|a| a.id == account_id)
                .context("Account no longer exists")?;
            anyhow::ensure!(
                target.auth_data == account.auth_data,
                "Credentials changed during switch"
            );
            target.last_used_at = Some(chrono::Utc::now());
            latest.active_account_id = Some(account_id.to_owned());
            Ok(())
        },
        |_| {
            anyhow::ensure!(
                read_current_auth()? == live_auth,
                "Codex login changed during switch"
            );
            switch_to_account(&account)
        },
    )
    .map_err(|e| e.to_string())?;

    // Restart only positively identified IDE app-server helpers after switching.
    // Never terminate an interactive Codex CLI process, on either platform.
    #[cfg(all(unix, not(test)))]
    if let Ok(pids) = find_antigravity_processes() {
        for pid in pids {
            let _ = std::process::Command::new("kill")
                .arg("-9")
                .arg(pid.to_string())
                .output();
        }
    }
    #[cfg(all(windows, not(test)))]
    if let Ok(pids) = super::process::find_windows_ide_codex_helper_pids() {
        for pid in pids {
            let _ = std::process::Command::new("taskkill")
                .args(["/F", "/PID"])
                .arg(pid.to_string())
                .output();
        }
    }

    Ok(())
}

/// Remove an account
#[tauri::command]
pub async fn delete_account(account_id: String) -> Result<(), String> {
    remove_account(&account_id).map_err(|e| e.to_string())?;
    crate::auto_warmup::forget(&account_id).map_err(|e| {
        format!("Account deleted, but scheduling preferences could not be cleared: {e}")
    })?;
    Ok(())
}

/// Rename an account
#[tauri::command]
pub async fn rename_account(account_id: String, new_name: String) -> Result<(), String> {
    crate::auth::storage::update_account_metadata(&account_id, Some(new_name), None, None, None)
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Export minimal account config as a compact text string.
/// For ChatGPT accounts, only refresh token is exported.
#[tauri::command]
pub async fn export_accounts_slim_text() -> Result<String, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    encode_slim_payload_from_store(&store).map_err(|e| e.to_string())
}

/// Import minimal account config from a compact text string, skipping existing accounts.
#[tauri::command]
pub async fn import_accounts_slim_text(payload: String) -> Result<ImportAccountsSummary, String> {
    let slim_payload = decode_slim_payload(&payload).map_err(|e| format!("{e:#}"))?;
    let total_in_payload = slim_payload.accounts.len();

    let current = load_accounts().map_err(|e| e.to_string())?;
    let existing_names: HashSet<String> = current.accounts.iter().map(|a| a.name.clone()).collect();

    // Restoring uses up the refresh token, so never spend one that a saved account still needs.
    let saved_tokens: HashSet<String> = current
        .accounts
        .iter()
        .filter_map(|account| match &account.auth_data {
            AuthData::ChatGPT { refresh_token, .. } => Some(refresh_token.clone()),
            _ => None,
        })
        .collect();

    let (imported, failures) =
        build_store_from_slim_payload(slim_payload, &existing_names, &saved_tokens).await;
    validate_imported_store(&imported).map_err(|e| format!("{e:#}"))?;

    // Save what worked before reporting what did not: those tokens exist only here now.
    let summary = merge_accounts_store(imported).map_err(|e| e.to_string())?;
    Ok(ImportAccountsSummary {
        total_in_payload,
        imported_count: summary.imported_count,
        skipped_count: total_in_payload.saturating_sub(summary.imported_count + failures.len()),
        failures,
    })
}

/// Desktop and Web use the same backup format. Keep the expensive key
/// derivation off the runtime, and never hold the storage lock while doing it.
#[tauri::command]
pub async fn export_accounts_full_encrypted_file(
    path: String,
    passphrase: String,
) -> Result<(), String> {
    let encrypted = export_accounts_full_encrypted_bytes(passphrase).await?;
    crate::auth::write_atomic(std::path::Path::new(&path), &encrypted).map_err(|e| e.to_string())
}

pub async fn export_accounts_full_encrypted_bytes(passphrase: String) -> Result<Vec<u8>, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || encode_full_encrypted_store(&store, &passphrase))
        .await
        .map_err(|_| "Backup export interrupted")?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn import_accounts_full_encrypted_file(
    path: String,
    passphrase: Option<String>,
) -> Result<ImportAccountsSummary, String> {
    let encrypted = read_encrypted_file(&path).map_err(|e| e.to_string())?;
    import_accounts_full_encrypted_bytes(encrypted, passphrase).await
}

pub async fn import_accounts_full_encrypted_bytes(
    bytes: Vec<u8>,
    passphrase: Option<String>,
) -> Result<ImportAccountsSummary, String> {
    let imported = tokio::task::spawn_blocking(move || {
        decode_full_encrypted_store(&bytes, passphrase.as_deref())
    })
    .await
    .map_err(|_| "Backup import interrupted")?
    .map_err(|e| e.to_string())?;
    validate_imported_store(&imported).map_err(|e| e.to_string())?;
    merge_accounts_store(imported).map_err(|e| e.to_string())
}

/// Find positively identified Antigravity codex assistant processes on Unix.
#[cfg(all(unix, not(test)))]
fn find_antigravity_processes() -> anyhow::Result<Vec<u32>> {
    let mut pids = Vec::new();

    #[cfg(unix)]
    {
        // Use ps with custom format to get the pid and full command line
        let output = std::process::Command::new("ps")
            .args(["-eo", "pid,command"])
            .output()?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines().skip(1) {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            if let Some((pid_str, command)) = line.split_once(' ') {
                let pid_str = pid_str.trim();
                let command = command.trim();

                // Antigravity processes have a specific path format
                let is_antigravity = (command.contains(".antigravity/extensions/openai.chatgpt")
                    || command.contains(".vscode/extensions/openai.chatgpt"))
                    && (command.ends_with("codex app-server --analytics-default-enabled")
                        || command.contains("/codex app-server"));

                if is_antigravity {
                    if let Ok(pid) = pid_str.parse::<u32>() {
                        pids.push(pid);
                    }
                }
            }
        }
    }

    Ok(pids)
}

fn encode_slim_payload_from_store(store: &AccountsStore) -> anyhow::Result<String> {
    let active_name = store.active_account_id.as_ref().and_then(|active_id| {
        store
            .accounts
            .iter()
            .find(|account| account.id == *active_id)
            .map(|account| account.name.clone())
    });

    let slim_accounts = store
        .accounts
        .iter()
        .map(|account| match &account.auth_data {
            AuthData::ApiKey { key } => SlimAccountPayload {
                name: account.name.clone(),
                auth_type: SLIM_AUTH_API_KEY,
                api_key: Some(key.clone()),
                refresh_token: None,
            },
            AuthData::ChatGPT { refresh_token, .. } => SlimAccountPayload {
                name: account.name.clone(),
                auth_type: SLIM_AUTH_CHATGPT,
                api_key: None,
                refresh_token: Some(refresh_token.clone()),
            },
        })
        .collect();

    let payload = SlimPayload {
        version: SLIM_FORMAT_VERSION,
        active_name,
        accounts: slim_accounts,
    };

    let json = serde_json::to_vec(&payload).context("Failed to serialize slim payload")?;
    let compressed = compress_bytes(&json).context("Failed to compress slim payload")?;

    Ok(format!(
        "{SLIM_EXPORT_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(compressed)
    ))
}

fn decode_slim_payload(payload: &str) -> anyhow::Result<SlimPayload> {
    let normalized: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if normalized.is_empty() {
        anyhow::bail!("Import string is empty");
    }

    let encoded = normalized
        .strip_prefix(SLIM_EXPORT_PREFIX)
        .unwrap_or(&normalized);

    let compressed = URL_SAFE_NO_PAD
        .decode(encoded)
        .context("Invalid slim import string (base64 decode failed)")?;

    let decompressed = decompress_bytes_with_limit(&compressed, MAX_IMPORT_JSON_BYTES)
        .context("Invalid slim import string (decompression failed)")?;

    let parsed: SlimPayload = serde_json::from_slice(&decompressed)
        .context("Invalid slim import string (JSON parse failed)")?;

    validate_slim_payload(&parsed)?;
    Ok(parsed)
}

fn validate_slim_payload(payload: &SlimPayload) -> anyhow::Result<()> {
    if payload.version != SLIM_FORMAT_VERSION {
        anyhow::bail!("Unsupported slim payload version: {}", payload.version);
    }

    let mut names = HashSet::new();

    for account in &payload.accounts {
        if account.name.trim().is_empty() {
            anyhow::bail!("Slim import contains an account with empty name");
        }

        if !names.insert(account.name.clone()) {
            anyhow::bail!(
                "Slim import contains duplicate account name: {}",
                account.name
            );
        }

        match account.auth_type {
            SLIM_AUTH_API_KEY => {
                if account
                    .api_key
                    .as_ref()
                    .map_or(true, |key| key.trim().is_empty())
                {
                    anyhow::bail!("API key is missing for account {}", account.name);
                }
            }
            SLIM_AUTH_CHATGPT => {
                if account
                    .refresh_token
                    .as_ref()
                    .map_or(true, |token| token.trim().is_empty())
                {
                    anyhow::bail!("Refresh token is missing for account {}", account.name);
                }
            }
            _ => {
                anyhow::bail!(
                    "Unsupported auth type {} for account {}",
                    account.auth_type,
                    account.name
                );
            }
        }
    }

    if let Some(active_name) = &payload.active_name {
        if !names.contains(active_name) {
            anyhow::bail!("Slim import references missing active account: {active_name}");
        }
    }

    Ok(())
}

async fn build_store_from_slim_payload(
    payload: SlimPayload,
    existing_names: &HashSet<String>,
    saved_tokens: &HashSet<String>,
) -> (AccountsStore, Vec<String>) {
    let active_name = payload.active_name;
    let import_candidates: Vec<SlimAccountPayload> = payload
        .accounts
        .into_iter()
        .filter(|entry| !existing_names.contains(&entry.name))
        .filter(|entry| {
            !entry
                .refresh_token
                .as_ref()
                .is_some_and(|token| saved_tokens.contains(token))
        })
        .collect();

    let (accounts, failures) = restore_slim_accounts(import_candidates).await;
    let mut active_account_id = None;

    if let Some(active) = active_name {
        active_account_id = accounts
            .iter()
            .find(|account| account.name == active)
            .map(|account| account.id.clone());
    }

    if active_account_id.is_none() {
        active_account_id = accounts.first().map(|a| a.id.clone());
    }

    let store = AccountsStore {
        version: 1,
        accounts,
        active_account_id,
        masked_account_ids: Vec::new(),
    };
    (store, failures)
}

async fn restore_slim_accounts(
    entries: Vec<SlimAccountPayload>,
) -> (Vec<StoredAccount>, Vec<String>) {
    let mut restored = Vec::with_capacity(entries.len());
    let mut failures = Vec::new();
    let mut tasks = stream::iter(entries.into_iter().map(|entry| async move {
        let account_name = entry.name;
        let account = match entry.auth_type {
            SLIM_AUTH_API_KEY => StoredAccount::new_api_key(
                account_name.clone(),
                entry.api_key.context("API key payload is missing")?,
            ),
            SLIM_AUTH_CHATGPT => {
                let refresh_token = entry
                    .refresh_token
                    .context("Refresh token payload is missing")?;
                create_chatgpt_account_from_refresh_token(account_name.clone(), refresh_token)
                    .await
                    .with_context(|| {
                        format!(
                            "Failed to restore ChatGPT account `{account_name}` from refresh token"
                        )
                    })?
            }
            _ => anyhow::bail!("Unsupported auth type in slim payload"),
        };
        Ok::<StoredAccount, anyhow::Error>(account)
    }))
    .buffered(SLIM_IMPORT_CONCURRENCY);

    while let Some(account_result) = tasks.next().await {
        match account_result {
            Ok(account) => restored.push(account),
            Err(error) => failures.push(format!("{error:#}")),
        }
    }

    (restored, failures)
}

fn encode_full_encrypted_store(store: &AccountsStore, passphrase: &str) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        !passphrase.trim().is_empty(),
        "A backup passphrase is required"
    );
    let json = serde_json::to_vec(store).context("Failed to serialize account store")?;
    anyhow::ensure!(
        json.len() as u64 <= MAX_IMPORT_JSON_BYTES,
        "Account data exceeds the backup restore limit"
    );
    let compressed = compress_bytes(&json).context("Failed to compress account store")?;

    let mut salt = [0u8; FULL_SALT_LEN];
    rand::rng().fill_bytes(&mut salt);

    let mut nonce = [0u8; FULL_NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce);

    let key = derive_encryption_key(passphrase, &salt);
    let cipher = XChaCha20Poly1305::new((&key).into());
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), compressed.as_slice())
        .map_err(|_| anyhow::anyhow!("Failed to encrypt account store"))?;

    let mut out = Vec::with_capacity(4 + 1 + FULL_SALT_LEN + FULL_NONCE_LEN + ciphertext.len());
    out.extend_from_slice(FULL_FILE_MAGIC);
    out.push(FULL_FILE_VERSION);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);

    Ok(out)
}

fn decode_full_encrypted_store(
    file_bytes: &[u8],
    passphrase: Option<&str>,
) -> anyhow::Result<AccountsStore> {
    if file_bytes.len() as u64 > MAX_IMPORT_FILE_BYTES {
        anyhow::bail!("Encrypted file is too large");
    }

    let header_len = 4 + 1 + FULL_SALT_LEN + FULL_NONCE_LEN;
    if file_bytes.len() <= header_len {
        anyhow::bail!("Encrypted file is invalid or truncated");
    }

    if &file_bytes[..4] != FULL_FILE_MAGIC {
        anyhow::bail!("Encrypted file header is invalid");
    }

    let passphrase = match file_bytes[4] {
        1 => LEGACY_V1_PASSPHRASE,
        FULL_FILE_VERSION => passphrase
            .filter(|value| !value.trim().is_empty())
            .context("A passphrase is required for this backup")?,
        version => anyhow::bail!("Unsupported encrypted file version: {version}"),
    };

    let salt_start = 5;
    let nonce_start = salt_start + FULL_SALT_LEN;
    let ciphertext_start = nonce_start + FULL_NONCE_LEN;

    let salt = &file_bytes[salt_start..nonce_start];
    let nonce = &file_bytes[nonce_start..ciphertext_start];
    let ciphertext = &file_bytes[ciphertext_start..];

    let key = derive_encryption_key(passphrase, salt);
    let cipher = XChaCha20Poly1305::new((&key).into());
    let compressed = cipher
        .decrypt(XNonce::from_slice(nonce), ciphertext)
        .map_err(|_| {
            anyhow::anyhow!("Failed to decrypt file (wrong passphrase or corrupted file)")
        })?;

    let json = decompress_bytes_with_limit(&compressed, MAX_IMPORT_JSON_BYTES)
        .context("Failed to decompress decrypted payload")?;

    let store: AccountsStore =
        serde_json::from_slice(&json).context("Failed to parse decrypted account payload")?;

    Ok(store)
}

fn derive_encryption_key(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2_hmac::<Sha256>(passphrase.as_bytes(), salt, FULL_KDF_ITERATIONS, &mut key);
    key
}

fn compress_bytes(input: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(input)?;
    encoder.finish().context("Failed to finalize compression")
}

fn decompress_bytes_with_limit(input: &[u8], max_bytes: u64) -> anyhow::Result<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(input);
    let mut limited = decoder.by_ref().take(max_bytes + 1);
    let mut decompressed = Vec::new();
    limited.read_to_end(&mut decompressed)?;

    if decompressed.len() as u64 > max_bytes {
        anyhow::bail!("Import data is too large");
    }

    Ok(decompressed)
}

fn read_encrypted_file(path: &str) -> anyhow::Result<Vec<u8>> {
    let file = fs::File::open(path).context("Failed to open backup file")?;
    let mut bytes = Vec::new();
    file.take(MAX_IMPORT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn merge_accounts_store(imported: AccountsStore) -> anyhow::Result<ImportAccountsSummary> {
    mutate_accounts(|current| {
        let imported_version = imported.version;
        // Import cannot select a different account or implicitly sign in.
        current.active_account_id = current
            .active_account_id
            .take()
            .filter(|id| current.accounts.iter().any(|a| &a.id == id));
        let masked: HashSet<_> = imported.masked_account_ids.into_iter().collect();
        let total_in_payload = imported.accounts.len();
        let mut imported_count = 0usize;
        let mut existing_ids: HashSet<String> =
            current.accounts.iter().map(|a| a.id.clone()).collect();
        let mut existing_names: HashSet<String> =
            current.accounts.iter().map(|a| a.name.clone()).collect();

        for account in imported.accounts {
            if existing_ids.contains(&account.id) || existing_names.contains(&account.name) {
                continue;
            }
            // The same login under another name would share limits and fight over tokens.
            if current
                .accounts
                .iter()
                .any(|old| super::oauth::validate_relogin_identity(old, &account).is_ok())
            {
                continue;
            }
            existing_ids.insert(account.id.clone());
            existing_names.insert(account.name.clone());
            if masked.contains(&account.id) && !current.masked_account_ids.contains(&account.id) {
                current.masked_account_ids.push(account.id.clone());
            }
            current.accounts.push(account);
            imported_count += 1;
        }

        current.version = current.version.max(imported_version).max(1);

        Ok(ImportAccountsSummary {
            total_in_payload,
            imported_count,
            skipped_count: total_in_payload.saturating_sub(imported_count),
            failures: Vec::new(),
        })
    })
}

/// Get the list of masked account IDs
#[tauri::command]
pub async fn get_masked_account_ids() -> Result<Vec<String>, String> {
    crate::auth::storage::get_masked_account_ids().map_err(|e| e.to_string())
}

/// Change only the selected rows. Older API clients send a complete list with no flag.
#[tauri::command]
pub async fn set_masked_account_ids(ids: Vec<String>, masked: Option<bool>) -> Result<(), String> {
    crate::auth::storage::set_masked_account_ids(ids, masked).map_err(|e| e.to_string())
}

#[cfg(test)]
mod active_account_repair_tests {
    use super::{
        get_live_active_account_info, live_auth_matches_account, switch_account_by_id,
        switch_account_if_current,
    };
    use crate::auth::{get_codex_auth_file, load_accounts, read_current_auth, save_accounts};
    use crate::types::{AccountsStore, StoredAccount};

    #[tokio::test(flavor = "current_thread")]
    async fn healthy_active_account_click_preserves_auth_file_without_restarting_anything() {
        let _home = crate::auth::test_support::TestHome::new();
        let account = StoredAccount::new_api_key("Active".into(), "sk-live".into());
        save_accounts(&AccountsStore {
            active_account_id: Some(account.id.clone()),
            accounts: vec![account.clone()],
            ..Default::default()
        })
        .unwrap();

        let path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let unchanged = r#"{"OPENAI_API_KEY":"sk-live","unrelated_extension_setting":"keep"}"#;
        std::fs::write(&path, unchanged).unwrap();

        switch_account_by_id(&account.id).await.unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), unchanged);
        let stored = load_accounts().unwrap();
        assert_eq!(stored.accounts[0].last_used_at, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_backup_cannot_partially_switch_the_live_login() {
        let _home = crate::auth::test_support::TestHome::new();
        let old = StoredAccount::new_api_key("Old".into(), "old".into());
        let new = StoredAccount::new_api_key("New".into(), "new".into());
        let store = AccountsStore {
            active_account_id: Some(old.id.clone()),
            accounts: vec![old.clone(), new.clone()],
            ..Default::default()
        };
        save_accounts(&store).unwrap();
        crate::auth::switch_to_account(&old).unwrap();
        let live = read_current_auth().unwrap();
        // A directory where the backup should go fails even under privileged CI.
        let backup = crate::auth::get_config_dir()
            .unwrap()
            .join("accounts.json.bak");
        std::fs::create_dir(&backup).unwrap();
        let err = switch_account_by_id(&new.id).await.unwrap_err();
        assert!(err.contains("previous account list"));
        assert_eq!(read_current_auth().unwrap(), live);
        assert_eq!(load_accounts().unwrap(), store);
    }

    #[test]
    fn same_team_workspace_does_not_mean_same_chatgpt_user() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let jwt = |email: &str| {
            let payload = serde_json::json!({
                "email": email,
                "https://api.openai.com/auth": { "chatgpt_account_id": "shared-team" }
            });
            format!(
                "header.{}.signature",
                URL_SAFE_NO_PAD.encode(payload.to_string())
            )
        };
        let original = jwt("alice@example.com");
        let account = StoredAccount::new_chatgpt(
            "Alice".into(),
            None,
            None,
            None,
            original.clone(),
            "access".into(),
            "refresh".into(),
            Some("shared-team".into()),
        );
        let other = serde_json::from_value(serde_json::json!({
            "tokens": {
                "id_token": jwt("bob@example.com"),
                "access_token": "other-access",
                "refresh_token": "other-refresh",
                "account_id": "shared-team"
            }
        }))
        .unwrap();
        assert!(!live_auth_matches_account(&account, &other));

        let rotated = serde_json::from_value(serde_json::json!({
            "tokens": {
                "id_token": jwt("alice@example.com"),
                "access_token": "rotated-access",
                "refresh_token": "rotated-refresh",
                "account_id": "shared-team"
            }
        }))
        .unwrap();
        assert!(live_auth_matches_account(&account, &rotated));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn explicit_switch_restores_missing_auth_for_already_active_account() {
        let _home = crate::auth::test_support::TestHome::new();
        let account = StoredAccount::new_api_key("Active".into(), "sk-test".into());
        save_accounts(&AccountsStore {
            active_account_id: Some(account.id.clone()),
            accounts: vec![account.clone()],
            ..Default::default()
        })
        .unwrap();
        assert!(!get_codex_auth_file().unwrap().exists());

        switch_account_by_id(&account.id).await.unwrap();

        let live = read_current_auth().unwrap().unwrap();
        assert_eq!(live.openai_api_key.as_deref(), Some("sk-test"));
        assert_eq!(
            load_accounts().unwrap().active_account_id.as_deref(),
            Some(account.id.as_str())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn explicit_switch_restores_missing_chatgpt_auth_for_active_account() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let _home = crate::auth::test_support::TestHome::new();
        let expiry = chrono::Utc::now().timestamp() + 24 * 60 * 60;
        let jwt = format!(
            "header.{}.signature",
            URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{expiry}}}"#))
        );
        let account = StoredAccount::new_chatgpt(
            "Active ChatGPT".into(),
            None,
            None,
            None,
            jwt.clone(),
            jwt.clone(),
            "refresh".into(),
            Some("workspace".into()),
        );
        save_accounts(&AccountsStore {
            active_account_id: Some(account.id.clone()),
            accounts: vec![account.clone()],
            ..Default::default()
        })
        .unwrap();
        assert!(!get_codex_auth_file().unwrap().exists());

        switch_account_by_id(&account.id).await.unwrap();

        let live = read_current_auth().unwrap().unwrap();
        let tokens = live.tokens.unwrap();
        assert_eq!(tokens.account_id.as_deref(), Some("workspace"));
        assert_eq!(tokens.access_token, jwt);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn explicit_switch_replaces_stale_active_auth_file() {
        let _home = crate::auth::test_support::TestHome::new();
        let account = StoredAccount::new_api_key("Active".into(), "sk-current".into());
        save_accounts(&AccountsStore {
            active_account_id: Some(account.id.clone()),
            accounts: vec![account.clone()],
            ..Default::default()
        })
        .unwrap();

        let auth_path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
        std::fs::write(&auth_path, r#"{"OPENAI_API_KEY":"sk-old"}"#).unwrap();

        switch_account_by_id(&account.id).await.unwrap();

        let live = read_current_auth().unwrap().unwrap();
        assert_eq!(live.openai_api_key.as_deref(), Some("sk-current"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn automatic_switch_requires_the_source_to_be_the_live_login() {
        let _home = crate::auth::test_support::TestHome::new();
        let source = StoredAccount::new_api_key("Source".into(), "sk-source".into());
        let target = StoredAccount::new_api_key("Target".into(), "sk-target".into());
        save_accounts(&AccountsStore {
            active_account_id: Some(source.id.clone()),
            accounts: vec![source.clone(), target.clone()],
            ..Default::default()
        })
        .unwrap();
        let path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Missing auth, then a login made outside Switcher: never overwritten.
        assert!(get_live_active_account_info().await.unwrap().is_none());
        assert!(
            switch_account_if_current(target.id.clone(), Some(source.id.clone()))
                .await
                .is_err()
        );
        assert!(!path.exists());
        let other = r#"{"OPENAI_API_KEY":"sk-other"}"#;
        std::fs::write(&path, other).unwrap();
        assert!(get_live_active_account_info().await.unwrap().is_none());
        assert!(
            switch_account_if_current(target.id.clone(), Some(source.id.clone()))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other);

        std::fs::write(&path, r#"{"OPENAI_API_KEY":"sk-source"}"#).unwrap();
        let live = get_live_active_account_info().await.unwrap().unwrap();
        assert_eq!(live.id, source.id);
        switch_account_if_current(target.id.clone(), Some(source.id))
            .await
            .unwrap();
        assert_eq!(load_accounts().unwrap().active_account_id, Some(target.id));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn first_switch_retry_does_not_replace_an_external_login() {
        let _home = crate::auth::test_support::TestHome::new();
        let target = StoredAccount::new_api_key("Target".into(), "sk-target".into());
        save_accounts(&AccountsStore {
            accounts: vec![target.clone()],
            ..Default::default()
        })
        .unwrap();
        let path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"OPENAI_API_KEY":"sk-external"}"#).unwrap();
        assert!(switch_account_if_current(target.id.clone(), None)
            .await
            .is_err());
        std::fs::remove_file(path).unwrap();
        switch_account_if_current(target.id.clone(), None)
            .await
            .unwrap();
        assert_eq!(load_accounts().unwrap().active_account_id, Some(target.id));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn automatic_switch_rechecks_source_after_waiting_for_auth_lock() {
        let _home = crate::auth::test_support::TestHome::new();
        let mut store = AccountsStore {
            active_account_id: Some("source".into()),
            ..Default::default()
        };
        save_accounts(&store).unwrap();
        let guard = crate::auth::acquire_auth_operation_lock().await.unwrap();
        let mut pending = std::pin::pin!(switch_account_if_current(
            "target".into(),
            Some("source".into())
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut pending)
                .await
                .is_err()
        );
        store.active_account_id = Some("manual-choice".into());
        save_accounts(&store).unwrap();
        drop(guard);
        assert!(pending
            .await
            .unwrap_err()
            .contains("active account changed"));
        assert_eq!(
            load_accounts().unwrap().active_account_id.as_deref(),
            Some("manual-choice")
        );
        assert!(read_current_auth().unwrap().is_none());
    }
}

#[cfg(test)]
mod full_backup_tests {
    use super::*;
    use crate::auth::add_account;
    use crate::auth::{
        get_accounts_file, get_config_dir, set_masked_account_ids, test_support::TestHome,
    };
    use base64::engine::general_purpose::STANDARD;

    #[tokio::test]
    async fn imports_previous_web_binary_v1_without_changing_the_login() {
        let _home = TestHome::new();
        let bytes = STANDARD
            .decode(include_str!("../../tests/fixtures/full-v1.b64").trim())
            .unwrap();
        let summary = import_accounts_full_encrypted_bytes(bytes, None)
            .await
            .unwrap();
        assert_eq!(summary.imported_count, 1);
        let store = load_accounts().unwrap();
        assert!(store.active_account_id.is_none());
        assert_eq!(store.accounts[0].name, "Legacy fixture");
    }

    #[tokio::test]
    async fn mask_patches_preserve_other_rows_and_list_snapshots_include_visibility() {
        let _home = TestHome::new();
        let add = |name: &str| {
            add_account(StoredAccount::new_api_key(name.into(), "test".into()))
                .unwrap()
                .id
        };
        let a = add("one");
        let b = add("two");
        super::set_masked_account_ids(vec![a.clone()], None)
            .await
            .unwrap();
        super::set_masked_account_ids(vec![b.clone()], Some(true))
            .await
            .unwrap();
        super::set_masked_account_ids(vec![b.clone()], Some(true))
            .await
            .unwrap();
        let rows = super::list_accounts().await.unwrap();
        assert!(rows.iter().all(|row| row.is_masked == Some(true)));
        super::set_masked_account_ids(vec![a], Some(false))
            .await
            .unwrap();
        assert_eq!(
            super::get_masked_account_ids().await.unwrap(),
            std::slice::from_ref(&b)
        );
        remove_account(&b).unwrap();
        assert!(super::get_masked_account_ids().await.unwrap().is_empty());
    }

    #[test]
    fn a_removed_login_is_gone_from_the_backup_too() {
        let _home = TestHome::new();
        let add = |name: &str, key: &str| {
            add_account(StoredAccount::new_api_key(name.into(), key.into()))
                .unwrap()
                .id
        };
        add("kept", "kept-key");
        let gone = add("gone", "removed-key");
        remove_account(&gone).unwrap();
        for file in ["accounts.json", "accounts.json.bak"] {
            let text =
                std::fs::read_to_string(crate::auth::get_config_dir().unwrap().join(file)).unwrap();
            assert!(
                text.contains("kept-key") && !text.contains("removed-key"),
                "{file}"
            );
        }
    }

    #[test]
    fn a_login_stays_listed_when_the_backup_cannot_be_cleaned() {
        let _home = TestHome::new();
        let account = StoredAccount::new_api_key("kept".into(), "kept-key".into());
        let id = add_account(account).unwrap().id;
        // A folder in its place cannot be replaced by a file
        let backup = crate::auth::get_config_dir()
            .unwrap()
            .join("accounts.json.bak");
        let _ = std::fs::remove_file(&backup);
        std::fs::create_dir(&backup).unwrap();
        assert!(remove_account(&id).is_err());
        assert_eq!(load_accounts().unwrap().accounts.len(), 1);
    }

    #[tokio::test]
    async fn one_bad_entry_does_not_discard_the_accounts_that_were_restored() {
        let entry = |name: &str, auth_type, api_key: Option<&str>, refresh: Option<&str>| {
            super::SlimAccountPayload {
                name: name.into(),
                auth_type,
                api_key: api_key.map(Into::into),
                refresh_token: refresh.map(Into::into),
            }
        };
        let payload = super::SlimPayload {
            version: 1,
            active_name: None,
            accounts: vec![
                entry("good", super::SLIM_AUTH_API_KEY, Some("made-up"), None),
                entry("broken", super::SLIM_AUTH_API_KEY, None, None),
                // Already saved under another name: must not spend its token
                entry("renamed", super::SLIM_AUTH_CHATGPT, None, Some("in-use")),
            ],
        };
        let saved = std::collections::HashSet::from(["in-use".to_string()]);
        let (store, failures) =
            super::build_store_from_slim_payload(payload, &Default::default(), &saved).await;
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(store.accounts[0].name, "good");
        assert_eq!(failures.len(), 1);
    }

    #[tokio::test]
    async fn full_backup_v2_round_trip_and_atomic_rejections() {
        let _home = TestHome::new();
        let account =
            add_account(StoredAccount::new_api_key("saved".into(), "fixture".into())).unwrap();
        set_masked_account_ids(vec![account.id.clone()], None).unwrap();
        let pass = " unique test phrase 🔑 ";
        let path = get_config_dir().unwrap().join("export.cswf");
        let dest = path.to_str().unwrap().to_owned();
        assert!(
            export_accounts_full_encrypted_file(dest.clone(), "  ".into())
                .await
                .is_err()
        );
        assert!(!path.exists());
        export_accounts_full_encrypted_file(dest.clone(), pass.into())
            .await
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        let other = export_accounts_full_encrypted_bytes(pass.into())
            .await
            .unwrap();
        assert_eq!(&bytes[..5], b"CSWF\x02");
        assert_ne!(&bytes[5..21], &other[5..21]);
        assert_ne!(&bytes[21..45], &other[21..45]);
        remove_account(&account.id).unwrap();
        let current =
            add_account(StoredAccount::new_api_key("current".into(), "local".into())).unwrap();
        mutate_accounts(|store| {
            store.active_account_id = Some(current.id.clone());
            Ok(())
        })
        .unwrap();
        let before = fs::read(get_accounts_file().unwrap()).unwrap();
        for wrong in [None, Some(" ".into()), Some(pass.trim().into())] {
            let err = import_accounts_full_encrypted_file(dest.clone(), wrong)
                .await
                .unwrap_err();
            assert!(!err.contains(pass.trim()));
        }
        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(import_accounts_full_encrypted_bytes(bad, Some(pass.into()))
            .await
            .is_err());
        assert_eq!(fs::read(get_accounts_file().unwrap()).unwrap(), before);
        let imported = import_accounts_full_encrypted_bytes(bytes, Some(pass.into()))
            .await
            .unwrap();
        assert_eq!(imported.imported_count, 1);
        let store = load_accounts().unwrap();
        assert_eq!(store.active_account_id, Some(current.id));
        assert!(store.masked_account_ids.contains(&account.id));
        for entry in fs::read_dir(get_config_dir().unwrap()).unwrap() {
            let data = fs::read(entry.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&data).contains(pass.trim()));
        }
    }
}
