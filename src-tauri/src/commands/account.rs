//! Account management Tauri commands

use crate::auth::{
    access_has_expired, account_auth_generation, account_refresh_fingerprint, add_account,
    check_refresh_attempt, check_refresh_token_available,
    create_chatgpt_account_from_refresh_token, ensure_auth_consumers_stopped,
    ensure_chatgpt_tokens_fresh_locked, finish_pending_auth_write, get_active_account,
    import_from_auth_json, import_from_auth_json_contents, live_auth_generation,
    live_auth_matches_account, load_accounts, lock_account_store, read_current_auth,
    reconcile_saved_account, refresh_fingerprint, remove_account, save_accounts, stage_auth_write,
};
use crate::types::{AccountInfo, AccountsStore, AuthData, ImportAccountsSummary, StoredAccount};

use anyhow::Context;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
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
pub async fn add_account_from_file(path: String, name: String) -> Result<AccountInfo, String> {
    // Import from the file
    let account = import_from_auth_json(&path, name).map_err(|e| e.to_string())?;

    // Add to storage
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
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
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let stored = add_account(account).map_err(|e| e.to_string())?;

    let store = load_accounts().map_err(|e| e.to_string())?;
    let active_id = store.active_account_id.as_deref();

    Ok(AccountInfo::from_stored(&stored, active_id))
}

/// Switch to a different account
#[tauri::command]
pub async fn switch_account(account_id: String) -> Result<(), String> {
    switch_account_by_id(&account_id).await
}

#[tauri::command]
pub async fn switch_account_if_current(
    account_id: String,
    expected_active_id: String,
) -> Result<(), String> {
    switch_account_checked(&account_id, Some(&expected_active_id)).await
}

pub async fn switch_account_by_id(account_id: &str) -> Result<(), String> {
    switch_account_checked(account_id, None).await
}

async fn switch_account_checked(
    account_id: &str,
    expected_active_id: Option<&str>,
) -> Result<(), String> {
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let mut store = load_accounts().map_err(|e| e.to_string())?;
    // Check under the same auth lock used by native tray switches.
    if expected_active_id.is_some() && store.active_account_id.as_deref() != expected_active_id {
        return Err("The active account changed; automatic switch cancelled".into());
    }
    let pending = store.pending_auth_write.as_ref();
    if pending.is_some_and(|pending| {
        pending.activate && pending.account_id != account_id
    }) {
        return Err(
            "A Codex account change is pending. Select that account manually to finish it".into(),
        );
    }
    let was_pending_target = pending.is_some_and(|pending| pending.account_id == account_id);
    finish_pending_auth_write(&mut store).map_err(|e| format!("{e:#}"))?;
    if was_pending_target && store.active_account_id.as_deref() == Some(account_id) {
        return Ok(());
    }

    let target_index = store
        .accounts
        .iter()
        .position(|account| account.id == account_id)
        .ok_or_else(|| format!("Account not found: {account_id}"))?;
    let already_active = store.active_account_id.as_deref() == Some(account_id);
    let live_auth = read_current_auth().map_err(|e| format!("{e:#}"))?;
    if let Some(source_id) = expected_active_id {
        let source = store
            .accounts
            .iter()
            .find(|account| account.id == source_id);
        let signed_in = source
            .zip(live_auth.as_ref())
            .is_some_and(|(source, live)| live_auth_matches_account(source, live));
        if !signed_in {
            return Err(
                "Codex is signed in to a different account; automatic switch cancelled".into(),
            );
        }
        #[cfg(not(test))]
        super::process::ensure_no_codex_sessions()?;
    }
    let previous_generation =
        live_auth_generation(live_auth.as_ref()).map_err(|e| e.to_string())?;

    if let Some(auth) = live_auth.as_ref() {
        if !live_auth_matches_account(&store.accounts[target_index], auth) {
            // If the pointer is stale, preserve the actual outgoing login when
            // it can be identified unambiguously in the saved accounts.
            let matching: Vec<_> = store
                .accounts
                .iter()
                .filter(|account| live_auth_matches_account(account, auth))
                .collect();
            let source = matching
                .iter()
                .find(|account| store.active_account_id.as_deref() == Some(account.id.as_str()))
                .or_else(|| (matching.len() == 1).then(|| &matching[0]))
                .map(|account| account.id.clone());
            if let Some(source) = source {
                reconcile_saved_account(&mut store, &source, Some(auth))
                    .map_err(|e| format!("{e:#}"))?;
            }
        }
    }
    let target = reconcile_saved_account(&mut store, account_id, live_auth.as_ref())
        .map_err(|e| format!("{e:#}"))?;
    check_refresh_attempt(&store, &target).map_err(|e| e.to_string())?;
    if !access_has_expired(&target)
        && Some(account_auth_generation(&target).map_err(|e| e.to_string())?) == previous_generation
    {
        if !already_active {
            stage_auth_write(&mut store, account_id, previous_generation, true)
                .map_err(|e| format!("{e:#}"))?;
            finish_pending_auth_write(&mut store).map_err(|e| format!("{e:#}"))?;
        }
        return Ok(());
    }

    ensure_auth_consumers_stopped().map_err(|e| e.to_string())?;
    let account = ensure_chatgpt_tokens_fresh_locked(account_id)
        .await
        .map_err(|e| format!("{e:#}"))?;
    // The target may have refreshed while the outgoing Codex credentials were
    // on disk. Never overwrite a new login or rotation observed in that time.
    store = load_accounts().map_err(|e| e.to_string())?;
    let updated_live = read_current_auth().map_err(|e| format!("{e:#}"))?;
    let updated_generation =
        live_auth_generation(updated_live.as_ref()).map_err(|e| e.to_string())?;
    let target_generation = account_auth_generation(&account).map_err(|e| e.to_string())?;
    if already_active && updated_generation.as_ref() == Some(&target_generation) {
        return Ok(());
    }
    if updated_generation != previous_generation {
        return Err(
            "Codex credentials changed during the switch. Review the active account and retry"
                .into(),
        );
    }
    stage_auth_write(&mut store, account_id, previous_generation, true)
        .map_err(|e| format!("{e:#}"))?;
    finish_pending_auth_write(&mut store).map_err(|e| format!("{e:#}"))?;

    // Keep the existing Unix extension restart behavior. Windows auth
    // consumers block the switch before the write and are never killed here.
    #[cfg(all(unix, not(test)))]
    if let Ok(pids) = find_antigravity_processes() {
        for pid in pids {
            let _ = std::process::Command::new("kill")
                .arg("-9")
                .arg(pid.to_string())
                .output();
        }
    }

    Ok(())
}

/// Remove an account
#[tauri::command]
pub async fn delete_account(account_id: String) -> Result<(), String> {
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    remove_account(&account_id).map_err(|e| e.to_string())?;
    Ok(())
}

/// Rename an account
#[tauri::command]
pub async fn rename_account(account_id: String, new_name: String) -> Result<(), String> {
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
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
    let payload = decode_slim_payload(&payload).map_err(|e| format!("{e:#}"))?;
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    import_slim_accounts(payload)
        .await
        .map_err(|e| format!("{e:#}"))
}

async fn import_slim_accounts(payload: SlimPayload) -> anyhow::Result<ImportAccountsSummary> {
    let mut store = load_accounts()?;
    let total_in_payload = payload.accounts.len();
    let had_active_account = store.active_account_id.is_some();
    let candidates: Vec<_> = payload
        .accounts
        .into_iter()
        .filter(|entry| {
            !store
                .accounts
                .iter()
                .any(|account| account.name == entry.name)
        })
        .collect();
    if candidates
        .iter()
        .any(|entry| entry.auth_type == SLIM_AUTH_CHATGPT)
    {
        ensure_auth_consumers_stopped()?;
        let live = read_current_auth()?;
        let mut known_credentials: HashSet<String> = store
            .accounts
            .iter()
            .filter_map(account_refresh_fingerprint)
            .collect();
        if let Some(tokens) = live.as_ref().and_then(|auth| auth.tokens.as_ref()) {
            known_credentials.insert(refresh_fingerprint(&tokens.refresh_token));
        }
        for entry in candidates
            .iter()
            .filter(|entry| entry.auth_type == SLIM_AUTH_CHATGPT)
        {
            let token = entry
                .refresh_token
                .as_deref()
                .context("Refresh token payload is missing")?;
            check_refresh_token_available(&store, token)?;
            anyhow::ensure!(known_credentials.insert(refresh_fingerprint(token)),
                "Slim import includes a refresh credential already present locally or repeated in this import");
        }
    }

    let mut imported_count = 0;
    for entry in candidates {
        let account = match entry.auth_type {
            SLIM_AUTH_API_KEY => StoredAccount::new_api_key(
                entry.name,
                entry.api_key.context("API key payload is missing")?,
            ),
            SLIM_AUTH_CHATGPT => create_chatgpt_account_from_refresh_token(
                &mut store,
                entry.name,
                entry
                    .refresh_token
                    .context("Refresh token payload is missing")?,
            )
            .await
            .with_context(|| {
                format!("Slim import stopped after saving {imported_count} account(s)")
            })?,
            _ => anyhow::bail!("Unsupported auth type in slim payload"),
        };
        if store.active_account_id.is_none() {
            store.active_account_id = Some(account.id.clone());
        }
        if !had_active_account && payload.active_name.as_deref() == Some(account.name.as_str()) {
            store.active_account_id = Some(account.id.clone());
        }
        store.accounts.push(account);
        save_accounts(&store)?;
        imported_count += 1;
    }

    Ok(ImportAccountsSummary {
        total_in_payload,
        imported_count,
        skipped_count: total_in_payload.saturating_sub(imported_count),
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

    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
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

    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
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

fn encode_full_encrypted_store(store: &AccountsStore, passphrase: &str) -> anyhow::Result<Vec<u8>> {
    let mut export = store.clone();
    export.pending_auth_write = None;
    export.refresh_attempts.clear();
    let json = serde_json::to_vec(&export).context("Failed to serialize account store")?;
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

    let mut known_credentials: HashSet<String> = current
        .accounts
        .iter()
        .filter_map(account_refresh_fingerprint)
        .collect();
    for account in imported.accounts {
        if existing_ids.contains(&account.id)
            || existing_names.contains(&account.name)
            || account_refresh_fingerprint(&account).is_some_and(|fingerprint| {
                current.refresh_attempts.contains_key(&fingerprint)
                    || !known_credentials.insert(fingerprint)
            })
        {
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
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    crate::auth::storage::set_masked_account_ids(ids).map_err(|e| e.to_string())
}

#[cfg(test)]
mod active_account_repair_tests {
    use super::{
        get_live_active_account_info, live_auth_matches_account, switch_account_by_id,
        switch_account_if_current,
    };
    use crate::auth::AUTH_OPERATION_LOCK;
    use crate::auth::{
        get_codex_auth_file, load_accounts, read_current_auth,
        save_accounts,
    };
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
            switch_account_if_current(target.id.clone(), source.id.clone())
                .await
                .is_err()
        );
        assert!(!path.exists());
        let other = r#"{"OPENAI_API_KEY":"sk-other"}"#;
        std::fs::write(&path, other).unwrap();
        assert!(get_live_active_account_info().await.unwrap().is_none());
        assert!(
            switch_account_if_current(target.id.clone(), source.id.clone())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other);

        std::fs::write(&path, r#"{"OPENAI_API_KEY":"sk-source"}"#).unwrap();
        let live = get_live_active_account_info().await.unwrap().unwrap();
        assert_eq!(live.id, source.id);
        switch_account_if_current(target.id.clone(), source.id)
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
        let guard = AUTH_OPERATION_LOCK.lock().await;
        let mut pending =
            std::pin::pin!(switch_account_if_current("target".into(), "source".into()));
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

    fn saved_chatgpt(generation: &str, expiry: i64) -> StoredAccount {
        use base64::Engine;
        let claims = serde_json::json!({
            "sub": "fixture-user",
            "exp": expiry,
            "https://api.openai.com/auth": {"chatgpt_account_id": "fixture-workspace"}
        });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        let token = format!("header.{payload}.{generation}");
        StoredAccount::new_chatgpt(
            "ChatGPT".into(),
            None,
            None,
            None,
            token.clone(),
            token,
            format!("fixture-refresh-{generation}"),
            Some("fixture-workspace".into()),
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn selecting_current_chatgpt_identity_preserves_newer_live_generation() {
        for active_pointer in [false, true] {
            let _home = crate::auth::test_support::TestHome::new();
            let now = chrono::Utc::now().timestamp();
            let older = saved_chatgpt("older", now + 3_600);
            let newer = saved_chatgpt("newer", now + 7_200);
            let other = StoredAccount::new_api_key("Other".into(), "fixture-other".into());
            crate::auth::switch_to_account(&newer).unwrap();
            let path = get_codex_auth_file().unwrap();
            let original = std::fs::read(&path).unwrap();
            save_accounts(&AccountsStore {
                active_account_id: active_pointer.then(|| other.id.clone()),
                accounts: vec![other, older.clone()],
                ..AccountsStore::default()
            })
            .unwrap();

            switch_account_by_id(&older.id).await.unwrap();

            let reopened = load_accounts().unwrap();
            assert_eq!(
                reopened.active_account_id.as_deref(),
                Some(older.id.as_str())
            );
            assert_eq!(
                crate::auth::account_auth_generation(&reopened.accounts[1]).unwrap(),
                crate::auth::account_auth_generation(&newer).unwrap()
            );
            assert_eq!(std::fs::read(path).unwrap(), original);
            assert!(reopened.pending_auth_write.is_none());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn selecting_an_undated_generation_cannot_overwrite_same_identity() {
        let _home = crate::auth::test_support::TestHome::new();
        let expiry = chrono::Utc::now().timestamp() + 3_600;
        let saved = saved_chatgpt("saved", expiry);
        let live = saved_chatgpt("live", expiry);
        crate::auth::switch_to_account(&live).unwrap();
        save_accounts(&AccountsStore {
            accounts: vec![saved.clone()],
            ..AccountsStore::default()
        })
        .unwrap();
        let err = switch_account_by_id(&saved.id).await.unwrap_err();
        assert!(err.contains("could not determine"));
        assert!(load_accounts().unwrap().active_account_id.is_none());
        assert_eq!(
            crate::auth::auth_generation(&read_current_auth().unwrap().unwrap()).unwrap(),
            crate::auth::account_auth_generation(&live).unwrap()
        );
    }
}
