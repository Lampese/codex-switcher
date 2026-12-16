//! Account management Tauri commands

use crate::auth::{
    add_account, clear_current_auth, create_chatgpt_account_from_refresh_token,
    ensure_chatgpt_tokens_fresh_locked, get_active_account, import_from_auth_json,
    import_from_auth_json_contents, live_auth_matches_account, load_accounts, read_current_auth,
    read_current_auth_contents, reconcile_active_account_from_live, remove_account, save_accounts,
    set_active_account, switch_to_account, sync_active_account_tokens, touch_account,
    AUTH_OPERATION_LOCK,
};
use crate::types::{AccountInfo, AccountsStore, AuthData, ImportAccountsSummary, StoredAccount};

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
const FULL_FILE_VERSION: u8 = 1;
const FULL_SALT_LEN: usize = 16;
const FULL_NONCE_LEN: usize = 24;
const FULL_KDF_ITERATIONS: u32 = 210_000;
const FULL_PRESET_PASSPHRASE: &str = "gT7kQ9mV2xN4pL8sR1dH6zW3cB5yF0uJ_aE7nK2tP9vM4rX1";

const MAX_IMPORT_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_IMPORT_FILE_BYTES: u64 = 8 * 1024 * 1024;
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
    let _ = reconcile_active_account_from_live();
    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    let accounts: Vec<AccountInfo> = store
        .accounts
        .iter()
        .map(|a| {
            let mut info = AccountInfo::from_stored(a, active_id);
            super::usage::apply_cached_account_metadata(&mut info);
            info
        })
        .collect();

    Ok(accounts)
}

/// Get the currently active account
#[tauri::command]
pub async fn get_active_account_info() -> Result<Option<AccountInfo>, String> {
    let _ = reconcile_active_account_from_live();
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

/// Add an account from an auth.json file
#[tauri::command]
pub async fn add_account_from_file(path: String, name: String) -> Result<AccountInfo, String> {
    // Import from the file
    let account = import_from_auth_json(&path, name).map_err(|e| e.to_string())?;

    // Add to storage
    let stored = add_account(account).map_err(|e| e.to_string())?;

    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    Ok(AccountInfo::from_stored(&stored, active_id))
}

/// Add an account from uploaded auth.json contents.
pub async fn add_account_from_auth_json_text(
    name: String,
    contents: String,
) -> Result<AccountInfo, String> {
    let account = import_from_auth_json_contents(&contents, name).map_err(|e| e.to_string())?;
    let stored = add_account(account).map_err(|e| e.to_string())?;

    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    Ok(AccountInfo::from_stored(&stored, active_id))
}

/// Add an account from the currently active ~/.codex/auth.json session.
#[tauri::command]
pub async fn add_account_from_current(name: String) -> Result<AccountInfo, String> {
    let _auth_guard = AUTH_OPERATION_LOCK.lock().await;
    let contents = read_current_auth_contents().map_err(|e| e.to_string())?;
    let account = import_from_auth_json_contents(&contents, name).map_err(|e| e.to_string())?;
    let stored = add_account(account).map_err(|e| e.to_string())?;

    let _ = reconcile_active_account_from_live();
    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    Ok(AccountInfo::from_stored(&stored, active_id))
}

/// Clear local ~/.codex/auth.json without calling server sign-out / revoking saved tokens.
#[tauri::command]
pub async fn clear_codex_auth() -> Result<(), String> {
    let _auth_guard = AUTH_OPERATION_LOCK.lock().await;

    // Tests must never inspect or terminate a developer's real Codex process.
    #[cfg(not(test))]
    ensure_codex_not_running()?;

    // Reconcile first and preserve any rotated live tokens on the matching stored
    // account before deleting ~/.codex/auth.json. Never overwrite a different user.
    let _ = reconcile_active_account_from_live();
    let mut store = load_accounts().map_err(|e| e.to_string())?;
    if let Some(auth) = read_current_auth().ok().flatten() {
        let can_sync = store
            .active_account_id
            .as_deref()
            .and_then(|id| store.accounts.iter().find(|account| account.id == id))
            .is_some_and(|account| live_auth_matches_account(account, &auth));
        if can_sync && sync_active_account_tokens(&mut store, &auth) {
            save_accounts(&store).map_err(|e| e.to_string())?;
        }
    }

    clear_current_auth().map_err(|e| e.to_string())?;

    store.active_account_id = None;
    save_accounts(&store).map_err(|e| e.to_string())?;

    Ok(())
}

/// Switch to a different account
#[tauri::command]
pub async fn switch_account(account_id: String) -> Result<(), String> {
    switch_account_by_id(&account_id).await
}

pub async fn switch_account_by_id(account_id: &str) -> Result<(), String> {
    let _auth_guard = AUTH_OPERATION_LOCK.lock().await;
    let mut store = load_accounts().map_err(|e| e.to_string())?;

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
    if already_active {
        if let Some(auth) = live_auth.as_ref() {
            if live_auth_matches_account(&store.accounts[target_index], auth) {
                // Codex may have rotated tokens for the same authenticated user.
                if sync_active_account_tokens(&mut store, auth) {
                    save_accounts(&store).map_err(|e| e.to_string())?;
                }
                return Ok(());
            }
        }
    }

    // Tests must never inspect or terminate a developer's real Codex process.
    #[cfg(not(test))]
    ensure_codex_not_running()?;

    // ChatGPT rotates single-use refresh tokens. Preserve the latest token
    // before replacing auth.json, otherwise switching back restores a stale one.
    // Never import a different user's tokens solely because of a shared team
    // workspace ID. A mismatched active account must take the repair path.
    if let Some(auth) = live_auth.as_ref() {
        let can_sync = store
            .active_account_id
            .as_deref()
            .and_then(|id| store.accounts.iter().find(|account| account.id == id))
            .is_some_and(|account| live_auth_matches_account(account, auth));
        if can_sync && sync_active_account_tokens(&mut store, auth) {
            save_accounts(&store).map_err(|e| e.to_string())?;
        }
    }

    let account = ensure_chatgpt_tokens_fresh_locked(&store.accounts[target_index])
        .await
        .map_err(|e| e.to_string())?;

    // Write to ~/.codex/auth.json
    switch_to_account(&account).map_err(|e| e.to_string())?;

    // A repeated switch repairs auth.json without changing the active ID.
    if !already_active {
        set_active_account(account_id).map_err(|e| e.to_string())?;
    }

    // Update last_used_at
    touch_account(account_id).map_err(|e| e.to_string())?;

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

    let imported = build_store_from_slim_payload(slim_payload, &existing_names)
        .await
        .map_err(|e| {
            format!(
                "{e:#}\nHint: Slim import needs network access to refresh ChatGPT tokens. You can use Full encrypted file import when offline."
            )
        })?;
    validate_imported_store(&imported).map_err(|e| format!("{e:#}"))?;

    let (merged, summary) = merge_accounts_store(current, imported);
    save_accounts(&merged).map_err(|e| e.to_string())?;
    Ok(ImportAccountsSummary {
        total_in_payload,
        imported_count: summary.imported_count,
        skipped_count: total_in_payload.saturating_sub(summary.imported_count),
    })
}

/// Export full account config as an encrypted file.
#[tauri::command]
pub async fn export_accounts_full_encrypted_file(path: String) -> Result<(), String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    let encrypted =
        encode_full_encrypted_store(&store, FULL_PRESET_PASSPHRASE).map_err(|e| e.to_string())?;
    write_encrypted_file(&path, &encrypted).map_err(|e| e.to_string())?;
    Ok(())
}

/// Export full account config as encrypted bytes for browser clients.
pub async fn export_accounts_full_encrypted_bytes() -> Result<Vec<u8>, String> {
    let store = load_accounts().map_err(|e| e.to_string())?;
    encode_full_encrypted_store(&store, FULL_PRESET_PASSPHRASE).map_err(|e| e.to_string())
}

/// Import full account config from an encrypted file, skipping existing accounts.
#[tauri::command]
pub async fn import_accounts_full_encrypted_file(
    path: String,
) -> Result<ImportAccountsSummary, String> {
    let encrypted = read_encrypted_file(&path).map_err(|e| e.to_string())?;
    let imported = decode_full_encrypted_store(&encrypted, FULL_PRESET_PASSPHRASE)
        .map_err(|e| e.to_string())?;
    validate_imported_store(&imported).map_err(|e| e.to_string())?;

    let current = load_accounts().map_err(|e| e.to_string())?;
    let (merged, summary) = merge_accounts_store(current, imported);
    save_accounts(&merged).map_err(|e| e.to_string())?;
    Ok(summary)
}

/// Import full account config from encrypted bytes uploaded through the browser UI.
pub async fn import_accounts_full_encrypted_bytes(
    bytes: Vec<u8>,
) -> Result<ImportAccountsSummary, String> {
    let imported =
        decode_full_encrypted_store(&bytes, FULL_PRESET_PASSPHRASE).map_err(|e| e.to_string())?;
    validate_imported_store(&imported).map_err(|e| e.to_string())?;

    let current = load_accounts().map_err(|e| e.to_string())?;
    let (merged, summary) = merge_accounts_store(current, imported);
    save_accounts(&merged).map_err(|e| e.to_string())?;
    Ok(summary)
}

/// Find positively identified Antigravity codex assistant processes on Unix.
#[cfg(unix)]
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
) -> anyhow::Result<AccountsStore> {
    let active_name = payload.active_name;
    let import_candidates: Vec<SlimAccountPayload> = payload
        .accounts
        .into_iter()
        .filter(|entry| !existing_names.contains(&entry.name))
        .collect();

    let accounts = restore_slim_accounts(import_candidates).await?;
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

    Ok(AccountsStore {
        version: 1,
        accounts,
        active_account_id,
        masked_account_ids: Vec::new(),
    })
}

async fn restore_slim_accounts(
    entries: Vec<SlimAccountPayload>,
) -> anyhow::Result<Vec<StoredAccount>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let mut restored = Vec::with_capacity(entries.len());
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
        restored.push(account_result?);
    }

    Ok(restored)
}

fn encode_full_encrypted_store(store: &AccountsStore, passphrase: &str) -> anyhow::Result<Vec<u8>> {
    let json = serde_json::to_vec(store).context("Failed to serialize account store")?;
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
    passphrase: &str,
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

    let version = file_bytes[4];
    if version != FULL_FILE_VERSION {
        anyhow::bail!("Unsupported encrypted file version: {version}");
    }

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

fn write_encrypted_file(path: &str, bytes: &[u8]) -> anyhow::Result<()> {
    fs::write(path, bytes).with_context(|| format!("Failed to write file: {path}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("Failed to set file permissions: {path}"))?;
    }

    Ok(())
}

fn read_encrypted_file(path: &str) -> anyhow::Result<Vec<u8>> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Failed to read file metadata: {path}"))?;
    if metadata.len() > MAX_IMPORT_FILE_BYTES {
        anyhow::bail!("Encrypted file is too large");
    }

    fs::read(path).with_context(|| format!("Failed to read file: {path}"))
}

fn validate_imported_store(store: &AccountsStore) -> anyhow::Result<()> {
    let mut ids = HashSet::new();
    let mut names = HashSet::new();

    for account in &store.accounts {
        if account.id.trim().is_empty() {
            anyhow::bail!("Import contains an account with empty id");
        }
        if account.name.trim().is_empty() {
            anyhow::bail!("Import contains an account with empty name");
        }
        if !ids.insert(account.id.clone()) {
            anyhow::bail!("Import contains duplicate account id: {}", account.id);
        }
        if !names.insert(account.name.clone()) {
            anyhow::bail!("Import contains duplicate account name: {}", account.name);
        }
    }

    if let Some(active_id) = &store.active_account_id {
        if !ids.contains(active_id) {
            anyhow::bail!("Import references a missing active account: {active_id}");
        }
    }

    Ok(())
}

fn merge_accounts_store(
    mut current: AccountsStore,
    imported: AccountsStore,
) -> (AccountsStore, ImportAccountsSummary) {
    let imported_version = imported.version;
    let imported_active_id = imported.active_account_id;
    let total_in_payload = imported.accounts.len();
    let mut imported_count = 0usize;
    let mut existing_ids: HashSet<String> = current.accounts.iter().map(|a| a.id.clone()).collect();
    let mut existing_names: HashSet<String> =
        current.accounts.iter().map(|a| a.name.clone()).collect();

    for account in imported.accounts {
        if existing_ids.contains(&account.id) || existing_names.contains(&account.name) {
            continue;
        }
        existing_ids.insert(account.id.clone());
        existing_names.insert(account.name.clone());
        current.accounts.push(account);
        imported_count += 1;
    }

    current.version = current.version.max(imported_version).max(1);

    let current_active_is_valid = current
        .active_account_id
        .as_ref()
        .is_some_and(|id| current.accounts.iter().any(|a| &a.id == id));

    if !current_active_is_valid {
        if let Some(imported_active) = imported_active_id {
            if current.accounts.iter().any(|a| a.id == imported_active) {
                current.active_account_id = Some(imported_active);
            } else {
                current.active_account_id = current.accounts.first().map(|a| a.id.clone());
            }
        } else {
            current.active_account_id = current.accounts.first().map(|a| a.id.clone());
        }
    }

    (
        current,
        ImportAccountsSummary {
            total_in_payload,
            imported_count,
            skipped_count: total_in_payload.saturating_sub(imported_count),
        },
    )
}

/// Get the list of masked account IDs
#[tauri::command]
pub async fn get_masked_account_ids() -> Result<Vec<String>, String> {
    crate::auth::storage::get_masked_account_ids().map_err(|e| e.to_string())
}

/// Set the list of masked account IDs
#[tauri::command]
pub async fn set_masked_account_ids(ids: Vec<String>) -> Result<(), String> {
    crate::auth::storage::set_masked_account_ids(ids).map_err(|e| e.to_string())
}

#[cfg(test)]
mod active_account_repair_tests {
    use super::{live_auth_matches_account, switch_account_by_id};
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
    async fn clear_codex_auth_deletes_live_file_clears_active_and_preserves_rotated_tokens() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let _home = crate::auth::test_support::TestHome::new();
        let jwt = |email: &str| {
            let payload = serde_json::json!({
                "email": email,
                "https://api.openai.com/auth": { "chatgpt_account_id": "ws-alice" }
            });
            format!(
                "header.{}.signature",
                URL_SAFE_NO_PAD.encode(payload.to_string())
            )
        };

        let alice = StoredAccount::new_chatgpt(
            "Alice".into(),
            Some("alice@example.com".into()),
            None,
            None,
            jwt("alice@example.com"),
            "access-old".into(),
            "refresh-old".into(),
            Some("ws-alice".into()),
        );
        let bob = StoredAccount::new_api_key("Bob".into(), "sk-bob".into());
        save_accounts(&AccountsStore {
            active_account_id: Some(alice.id.clone()),
            accounts: vec![alice.clone(), bob.clone()],
            ..Default::default()
        })
        .unwrap();

        let auth_path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
        std::fs::write(
            &auth_path,
            serde_json::json!({
                "tokens": {
                    "id_token": jwt("alice@example.com"),
                    "access_token": "access-rotated",
                    "refresh_token": "refresh-rotated",
                    "account_id": "ws-alice"
                }
            })
            .to_string(),
        )
        .unwrap();

        super::clear_codex_auth().await.unwrap();

        assert!(!auth_path.exists());
        let stored = load_accounts().unwrap();
        assert_eq!(stored.active_account_id, None);
        assert_eq!(stored.accounts.len(), 2);
        let saved_alice = stored
            .accounts
            .iter()
            .find(|a| a.id == alice.id)
            .unwrap();
        match &saved_alice.auth_data {
            crate::types::AuthData::ChatGPT {
                access_token,
                refresh_token,
                ..
            } => {
                assert_eq!(access_token, "access-rotated");
                assert_eq!(refresh_token, "refresh-rotated");
            }
            _ => panic!("expected ChatGPT auth data"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn clear_codex_auth_does_not_overwrite_account_with_different_user_tokens() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let _home = crate::auth::test_support::TestHome::new();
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

        let alice = StoredAccount::new_chatgpt(
            "Alice".into(),
            Some("alice@example.com".into()),
            None,
            None,
            jwt("alice@example.com"),
            "access-alice".into(),
            "refresh-alice".into(),
            Some("shared-team".into()),
        );
        save_accounts(&AccountsStore {
            active_account_id: Some(alice.id.clone()),
            accounts: vec![alice.clone()],
            ..Default::default()
        })
        .unwrap();

        let auth_path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
        std::fs::write(
            &auth_path,
            serde_json::json!({
                "tokens": {
                    "id_token": jwt("other@example.com"),
                    "access_token": "access-other",
                    "refresh_token": "refresh-other",
                    "account_id": "shared-team"
                }
            })
            .to_string(),
        )
        .unwrap();

        super::clear_codex_auth().await.unwrap();

        assert!(!auth_path.exists());
        let stored = load_accounts().unwrap();
        assert_eq!(stored.active_account_id, None);
        match &stored.accounts[0].auth_data {
            crate::types::AuthData::ChatGPT { refresh_token, .. } => {
                assert_eq!(refresh_token, "refresh-alice");
            }
            _ => panic!("expected ChatGPT auth data"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn add_account_from_current_imports_live_auth_and_sets_active() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        let _home = crate::auth::test_support::TestHome::new();

        // Missing auth.json yields a clear error.
        let missing_err = super::add_account_from_current("".into())
            .await
            .unwrap_err();
        assert!(missing_err.contains("No active Codex session found"));

        let payload = URL_SAFE_NO_PAD.encode(
            serde_json::json!({
                "email": "fresh@example.com",
                "https://api.openai.com/auth": { "chatgpt_account_id": "ws-fresh" }
            })
            .to_string(),
        );
        let auth_path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
        std::fs::write(
            &auth_path,
            serde_json::json!({
                "tokens": {
                    "id_token": format!("header.{payload}.sig"),
                    "access_token": "access-fresh",
                    "refresh_token": "refresh-fresh",
                    "account_id": "ws-fresh"
                }
            })
            .to_string(),
        )
        .unwrap();

        let info = super::add_account_from_current("Fresh Account".into())
            .await
            .unwrap();
        assert_eq!(info.name, "Fresh Account");
        assert_eq!(info.email.as_deref(), Some("fresh@example.com"));
        assert!(info.is_active);

        let stored = load_accounts().unwrap();
        assert_eq!(stored.active_account_id.as_deref(), Some(info.id.as_str()));
        assert_eq!(stored.accounts.len(), 1);
    }
}
