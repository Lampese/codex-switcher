//! Account management Tauri commands

use crate::auth::{
    access_has_expired, account_credential_revision, account_refresh_fingerprint,
    account_represents_live, active_account_for_store, add_account, check_file_auth_storage,
    check_live_auth_replaceable, check_refresh_attempt, check_slim_refresh_token_available,
    create_chatgpt_account_from_refresh_token, ensure_auth_consumers_stopped,
    finish_pending_auth_write, get_active_account, get_codex_auth_file, import_from_auth_json,
    import_from_auth_json_contents, live_auth_generation, live_auth_owner, load_accounts,
    lock_account_store, lock_codex_auth, read_auth_file, read_current_auth,
    reconcile_saved_account, reconcile_saved_account_for_switch, refresh_fingerprint,
    refresh_switch_target, remove_account, save_accounts, stage_auth_write, validate_saved_auth,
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
    let active = active_account_for_store(&store).ok().flatten();
    let active_id = active.as_ref().map(|account| account.id.as_str());

    let accounts: Vec<AccountInfo> = store
        .accounts
        .iter()
        .map(|a| {
            let account = active
                .as_ref()
                .filter(|active| active.id == a.id)
                .unwrap_or(a);
            let mut info = AccountInfo::from_stored(account, active_id);
            super::usage::apply_cached_account_metadata(account, &mut info);
            info
        })
        .collect();

    Ok(accounts)
}

/// Get the currently active account
#[tauri::command]
pub async fn get_active_account_info() -> Result<Option<AccountInfo>, String> {
    if let Some(active) = get_active_account().map_err(|e| e.to_string())? {
        let mut info = AccountInfo::from_stored(&active, Some(&active.id));
        super::usage::apply_cached_account_metadata(&active, &mut info);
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
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let stored = add_account(account).map_err(|e| e.to_string())?;

    let store = load_accounts().map_err(|e| e.to_string())?;
    let active = active_account_for_store(&store).ok().flatten();
    Ok(AccountInfo::from_stored(
        &stored,
        active.as_ref().map(|account| account.id.as_str()),
    ))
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
    let active = active_account_for_store(&store).ok().flatten();
    Ok(AccountInfo::from_stored(
        &stored,
        active.as_ref().map(|account| account.id.as_str()),
    ))
}

/// Switch to a different account
#[tauri::command]
pub async fn switch_account(account_id: String) -> Result<(), String> {
    switch_account_by_id(&account_id).await
}

#[derive(serde::Serialize)]
pub struct AutomaticSwitchSource {
    account: AccountInfo,
    live_revision: String,
    terminal_auth_failure: bool,
}

#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AutomaticSwitchOutcome {
    Committed,
    Rejected { message: String },
    Pending { message: String },
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomaticSwitchSelection {
    account_id: String,
    expected_active_id: String,
    expected_source_revision: String,
    expected_target_revision: String,
}

pub(super) fn check_automatic_switch_before_close(
    selection: &AutomaticSwitchSelection,
) -> Result<(), String> {
    let mut store = load_accounts().map_err(|error| error.to_string())?;
    validate_automatic_switch(
        &mut store,
        &selection.account_id,
        &selection.expected_active_id,
        &selection.expected_source_revision,
        &selection.expected_target_revision,
        false,
    )
    .map(|_| ())
    .map_err(|error| format!("{error:#}"))
}

struct AutomaticSwitchPlan {
    path: std::path::PathBuf,
    previous_generation: String,
}

fn automatic_source(
    store: &AccountsStore,
    path: &std::path::Path,
    live: &crate::types::AuthDotJson,
) -> anyhow::Result<Option<AutomaticSwitchSource>> {
    use crate::types::RefreshAttempt;
    let Some(owner) = live_auth_owner(store, live)? else {
        return Ok(None);
    };
    let failure = live.tokens.as_ref().and_then(|tokens| {
        store
            .refresh_attempts
            .get(&refresh_fingerprint(&tokens.refresh_token))
    });
    let terminal_auth_failure =
        failure.is_some_and(|failure| *failure != RefreshAttempt::Uncertain);
    let current = if terminal_auth_failure {
        // A known blocked live grant can trigger failover. It must not appear
        // healthy in ordinary active-account projection or be used for usage.
        owner.clone()
    } else {
        crate::auth::resolve_saved_account(store, &owner.id, Some(live))?
    };
    let generation = live_auth_generation(Some(live))?.context("Missing live generation")?;
    let live_revision =
        crate::auth::credential_revision(&serde_json::to_vec(&(path, &owner.id, generation))?);
    Ok(Some(AutomaticSwitchSource {
        account: AccountInfo::from_stored(&current, Some(&owner.id)),
        live_revision,
        terminal_auth_failure,
    }))
}

#[tauri::command]
pub async fn get_auto_switch_source() -> Result<Option<AutomaticSwitchSource>, String> {
    fn source() -> anyhow::Result<Option<AutomaticSwitchSource>> {
        let store = load_accounts()?;
        anyhow::ensure!(
            store.pending_auth_write.is_none(),
            "A Codex credential update is pending. Finish it manually before automatic switching"
        );
        let path = get_codex_auth_file()?;
        check_file_auth_storage(&path)?;
        let Some(live) = read_auth_file(&path)? else {
            return Ok(None);
        };
        automatic_source(&store, &path, &live)
    }
    source().map_err(|error| format!("{error:#}"))
}

fn validate_automatic_switch(
    store: &mut AccountsStore,
    account_id: &str,
    expected_active_id: &str,
    expected_source_revision: &str,
    expected_target_revision: &str,
    preserve_source: bool,
) -> anyhow::Result<AutomaticSwitchPlan> {
    anyhow::ensure!(
        store.pending_auth_write.is_none(),
        "A Codex credential update is pending. Finish it manually before automatic switching"
    );
    let path = get_codex_auth_file()?;
    check_file_auth_storage(&path)?;
    let live =
        read_auth_file(&path)?.context("The active account changed; automatic switch cancelled")?;
    let source = automatic_source(store, &path, &live)?
        .context("The active account changed; automatic switch cancelled")?;
    anyhow::ensure!(
        source.account.id == expected_active_id
            && source.account.id != account_id
            && source.live_revision == expected_source_revision
            && source.account.auth_mode == crate::types::AuthMode::ChatGPT,
        "The active account changed; automatic switch cancelled"
    );
    let target = crate::auth::resolve_saved_account(store, account_id, Some(&live))?;
    validate_saved_auth(&target)?;
    check_refresh_attempt(store, &target)?;
    anyhow::ensure!(
        matches!(target.auth_data, AuthData::ChatGPT { .. })
            && !access_has_expired(&target)
            && account_credential_revision(&target).as_deref() == Some(expected_target_revision),
        "The target login changed or needs manual sign-in"
    );
    check_live_auth_replaceable(&path, Some(&live))?;
    if preserve_source && !source.terminal_auth_failure {
        reconcile_saved_account(store, expected_active_id, Some(&live))?;
    }
    let previous_generation =
        live_auth_generation(Some(&live))?.context("Missing live generation")?;
    Ok(AutomaticSwitchPlan {
        path,
        previous_generation,
    })
}

#[tauri::command]
pub async fn preflight_auto_switch(
    account_id: String,
    expected_active_id: String,
    expected_source_revision: String,
    expected_target_revision: String,
) -> Result<(), String> {
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let mut store = load_accounts().map_err(|e| e.to_string())?;
    validate_automatic_switch(
        &mut store,
        &account_id,
        &expected_active_id,
        &expected_source_revision,
        &expected_target_revision,
        false,
    )
    .map(|_| ())
    .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub async fn switch_account_if_current(
    account_id: String,
    expected_active_id: String,
    expected_source_revision: String,
    expected_target_revision: String,
) -> AutomaticSwitchOutcome {
    let rejected = |error: anyhow::Error| AutomaticSwitchOutcome::Rejected {
        message: format!("{error:#}"),
    };
    let _guard = match lock_account_store().await {
        Ok(guard) => guard,
        Err(error) => return rejected(error),
    };
    let mut store = match load_accounts() {
        Ok(store) => store,
        Err(error) => return rejected(error),
    };
    if store.pending_auth_write.is_some() {
        return AutomaticSwitchOutcome::Pending {
            message:
                "A Codex credential update is pending. Finish it manually before reopening Codex"
                    .into(),
        };
    }
    let result = validate_automatic_switch(
        &mut store,
        &account_id,
        &expected_active_id,
        &expected_source_revision,
        &expected_target_revision,
        true,
    )
    .and_then(|plan| {
        ensure_auth_consumers_stopped()?;
        Ok(plan)
    });
    let plan = match result {
        Ok(plan) => plan,
        Err(error) => return rejected(error),
    };
    if let Err(error) = stage_auth_write(
        &mut store,
        &account_id,
        &plan.path,
        Some(plan.previous_generation),
        true,
    )
    .and_then(|()| finish_pending_auth_write(&mut store))
    {
        // A failure reported after atomic replacement can leave a committed
        // file on disk. Check both the journal and the actual target before
        // calling the outcome definitive.
        if let (Ok(saved), Ok(live)) = (load_accounts(), read_auth_file(&plan.path)) {
            if saved.pending_auth_write.is_none() {
                let target = saved
                    .accounts
                    .iter()
                    .find(|account| account.id == account_id);
                let installed = target
                    .zip(live.as_ref())
                    .map(|(target, live)| account_represents_live(target, live))
                    .transpose();
                if matches!(installed, Ok(None | Some(false))) {
                    return rejected(error);
                }
                if matches!(installed, Ok(Some(true)))
                    && saved.active_account_id.as_deref() == Some(&account_id)
                {
                    return AutomaticSwitchOutcome::Committed;
                }
            }
        }
        return AutomaticSwitchOutcome::Pending {
            message:
                "Could not confirm the credential update. Finish it manually before reopening Codex"
                    .into(),
        };
    }
    AutomaticSwitchOutcome::Committed
}

pub async fn switch_account_by_id(account_id: &str) -> Result<(), String> {
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let mut store = load_accounts().map_err(|e| e.to_string())?;
    let pending = store.pending_auth_write.as_ref();
    if pending.is_some_and(|pending| pending.activate && pending.account_id != account_id) {
        return Err(
            "A Codex account change is pending. Select that account manually to finish it".into(),
        );
    }
    let was_pending_target = pending.is_some_and(|pending| pending.account_id == account_id);
    finish_pending_auth_write(&mut store).map_err(|e| format!("{e:#}"))?;
    if was_pending_target && store.active_account_id.as_deref() == Some(account_id) {
        return Ok(());
    }
    switch_saved_account(&mut store, account_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

async fn switch_saved_account(store: &mut AccountsStore, account_id: &str) -> anyhow::Result<()> {
    let path = get_codex_auth_file()?;
    check_file_auth_storage(&path)?;
    let live = read_auth_file(&path)?;
    let previous_generation = live_auth_generation(live.as_ref())?;

    if let Some(auth) = &live {
        if let Some(outgoing) = live_auth_owner(store, auth)?.map(|account| account.id.clone()) {
            if outgoing != account_id {
                reconcile_saved_account_for_switch(store, &outgoing, Some(auth))?;
            }
        }
    }

    let target = reconcile_saved_account_for_switch(store, account_id, live.as_ref())?;
    validate_saved_auth(&target)?;
    check_refresh_attempt(store, &target)?;
    let target_is_live = live
        .as_ref()
        .map(|auth| account_represents_live(&target, auth))
        .transpose()?
        .unwrap_or(false);
    if !access_has_expired(&target) && target_is_live {
        if store.active_account_id.as_deref() != Some(account_id) {
            stage_auth_write(store, account_id, &path, previous_generation, true)?;
            finish_pending_auth_write(store)?;
        }
        return Ok(());
    }

    check_live_auth_replaceable(&path, live.as_ref())?;
    ensure_auth_consumers_stopped()?;
    let account = refresh_switch_target(target, &path, previous_generation.as_deref()).await?;

    // Only the refresh of this exact live login may change Codex's credentials
    // during a switch. The journal later repeats the comparison under auth.lock.
    *store = load_accounts()?;
    let updated_path = get_codex_auth_file()?;
    anyhow::ensure!(
        updated_path == path,
        "Codex home changed during the switch. Review the active account and retry"
    );
    let updated_live = read_current_auth()?;
    let refreshed_is_live = updated_live
        .as_ref()
        .map(|auth| account_represents_live(&account, auth))
        .transpose()?
        .unwrap_or(false);
    let updated_generation = live_auth_generation(updated_live.as_ref())?;
    anyhow::ensure!(
        refreshed_is_live || updated_generation == previous_generation,
        "Codex credentials changed during the switch. Review the active account and retry"
    );
    stage_auth_write(store, account_id, &path, updated_generation, true)?;
    finish_pending_auth_write(store)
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
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let (store, _codex_lock) = load_accounts_for_export().map_err(|e| format!("{e:#}"))?;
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
        anyhow::ensure!(
            store.pending_auth_write.is_none(),
            "Finish the pending Codex credential update before importing refresh credentials"
        );
        let live = read_current_auth()?;
        ensure_auth_consumers_stopped()?;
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
            check_slim_refresh_token_available(&store, token)?;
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
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let (store, _codex_lock) = load_accounts_for_export().map_err(|e| format!("{e:#}"))?;
    let encrypted =
        encode_full_encrypted_store(&store, FULL_PRESET_PASSPHRASE).map_err(|e| e.to_string())?;
    write_encrypted_file(&path, &encrypted).map_err(|e| e.to_string())?;
    Ok(())
}

/// Export full account config as encrypted bytes for browser clients.
pub async fn export_accounts_full_encrypted_bytes() -> Result<Vec<u8>, String> {
    let _guard = lock_account_store().await.map_err(|e| e.to_string())?;
    let (store, _codex_lock) = load_accounts_for_export().map_err(|e| format!("{e:#}"))?;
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

/// Callers hold the Switcher store lock for both the snapshot and encoding.
fn load_accounts_for_export() -> anyhow::Result<(AccountsStore, fs::File)> {
    let mut store = load_accounts()?;
    anyhow::ensure!(
        store.pending_auth_write.is_none(),
        "Finish the pending Codex credential update before exporting accounts"
    );
    let path = get_codex_auth_file()?;
    check_file_auth_storage(&path)?;
    let codex_lock = lock_codex_auth(&path)?;
    let live = read_auth_file(&path)?;
    let owner = if let Some(live) = live.as_ref() {
        live_auth_owner(&store, live)?.map(|account| account.id.clone())
    } else {
        None
    };
    if let Some(owner) = owner.as_deref() {
        reconcile_saved_account(&mut store, owner, live.as_ref())?;
    }
    for account in &store.accounts {
        validate_saved_auth(account)?;
        check_refresh_attempt(&store, account)?;
        // Recheck accounts for metadata or generation ambiguity when no
        // unambiguous owner was found.
        crate::auth::resolve_saved_account(&store, &account.id, live.as_ref())?;
    }
    let mut grants = HashSet::new();
    anyhow::ensure!(
        store
            .accounts
            .iter()
            .filter_map(account_refresh_fingerprint)
            .all(|grant| grants.insert(grant)),
        "Remove duplicate saved refresh credentials before exporting accounts"
    );
    store.active_account_id = owner;
    Ok((store, codex_lock))
}

fn encode_slim_payload_from_store(store: &AccountsStore) -> anyhow::Result<String> {
    for account in &store.accounts {
        if let AuthData::ChatGPT {
            id_token,
            account_id,
            ..
        } = &account.auth_data
        {
            let origin = crate::types::parse_chatgpt_id_token_claims(id_token).account_id;
            anyhow::ensure!(
                account.codex_login.is_empty()
                    && account_id
                        .as_ref()
                        .is_none_or(|id| Some(id) == origin.as_ref()),
                "This ChatGPT login has workspace or session metadata that requires a full export"
            );
        }
    }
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
    export.retired_refresh_owners.clear();
    export.slim_import_recovery.clear();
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
    let path = std::path::absolute(path)?;
    crate::auth::storage::write_credential_file(&path, bytes)
        .with_context(|| format!("Failed to write file: {}", path.display()))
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
    anyhow::ensure!(
        store.pending_auth_write.is_none() && store.slim_import_recovery.is_empty(),
        "Import contains a pending Codex credential update"
    );

    for account in &store.accounts {
        validate_saved_auth(account)?;
        check_refresh_attempt(store, account)?;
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
        .chain(
            current
                .slim_import_recovery
                .values()
                .map(|pending| refresh_fingerprint(&pending.refresh_token)),
        )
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
    use super::{switch_account_by_id, switch_account_if_current};
    use crate::auth::{
        get_codex_auth_file, live_auth_matches_account, load_accounts, read_current_auth,
        save_accounts, AUTH_OPERATION_LOCK,
    };
    use crate::types::{AccountsStore, AuthData, StoredAccount};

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
        let now = chrono::Utc::now().timestamp();
        let mut source = saved_chatgpt_generation("source", now - 600, now + 3600);
        source.codex_login.login_owner_id = Some("source-owner".into());
        let mut target = saved_chatgpt_generation("target", now - 600, now + 3600);
        target.codex_login.login_owner_id = Some("target-owner".into());
        let revision = crate::auth::account_credential_revision(&target).unwrap();
        save_accounts(&AccountsStore {
            active_account_id: Some(source.id.clone()),
            accounts: vec![source.clone(), target.clone()],
            ..Default::default()
        })
        .unwrap();
        let path = get_codex_auth_file().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Missing auth, then a login made outside Switcher: never overwritten.
        assert!(super::get_auto_switch_source().await.unwrap().is_none());
        assert!(matches!(
            super::switch_account_if_current(
                target.id.clone(),
                source.id.clone(),
                "missing".into(),
                revision.clone()
            )
            .await,
            super::AutomaticSwitchOutcome::Rejected { .. }
        ));
        assert!(!path.exists());
        let other = r#"{"OPENAI_API_KEY":"sk-other"}"#;
        std::fs::write(&path, other).unwrap();
        assert!(super::get_auto_switch_source().await.unwrap().is_none());
        assert!(matches!(
            super::switch_account_if_current(
                target.id.clone(),
                source.id.clone(),
                "missing".into(),
                revision.clone()
            )
            .await,
            super::AutomaticSwitchOutcome::Rejected { .. }
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other);

        crate::auth::switch_to_account(&source).unwrap();
        let live = super::get_auto_switch_source().await.unwrap().unwrap();
        assert_eq!(live.account.id, source.id);
        assert!(matches!(
            super::switch_account_if_current(
                target.id.clone(),
                source.id,
                live.live_revision,
                revision
            )
            .await,
            super::AutomaticSwitchOutcome::Committed
        ));
        assert_eq!(load_accounts().unwrap().active_account_id, Some(target.id));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn automatic_switch_leaves_a_pending_manual_change_alone() {
        let _home = crate::auth::test_support::TestHome::new();
        let source = StoredAccount::new_api_key("Source".into(), "sk-source".into());
        let target = StoredAccount::new_api_key("Target".into(), "sk-target".into());
        let mut store = AccountsStore {
            active_account_id: Some(source.id.clone()),
            accounts: vec![source.clone(), target.clone()],
            ..Default::default()
        };
        crate::auth::switch_to_account(&source).unwrap();
        let path = get_codex_auth_file().unwrap();
        let before = std::fs::read(&path).unwrap();
        let generation =
            crate::auth::live_auth_generation(read_current_auth().unwrap().as_ref()).unwrap();
        crate::auth::stage_auth_write(&mut store, &target.id, &path, generation, true).unwrap();
        assert!(super::get_auto_switch_source()
            .await
            .err()
            .unwrap()
            .contains("pending"));
        assert!(matches!(
            super::switch_account_if_current(target.id.clone(), source.id, "source".into(), "target".into()).await,
            super::AutomaticSwitchOutcome::Pending { message } if message.contains("pending")
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            load_accounts()
                .unwrap()
                .pending_auth_write
                .unwrap()
                .account_id,
            target.id
        );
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
        let mut pending = std::pin::pin!(switch_account_if_current(
            "target".into(),
            "source".into(),
            "revision".into(),
            "target-revision".into()
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut pending)
                .await
                .is_err()
        );
        store.active_account_id = Some("manual-choice".into());
        save_accounts(&store).unwrap();
        drop(guard);
        assert!(
            matches!(pending.await, super::AutomaticSwitchOutcome::Rejected { message }
            if message.contains("active account changed"))
        );
        assert_eq!(
            load_accounts().unwrap().active_account_id.as_deref(),
            Some("manual-choice")
        );
        assert!(read_current_auth().unwrap().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn automatic_switch_refuses_logout_and_changed_revisions() {
        for change in ["logout", "source", "target", "expired target"] {
            let _home = crate::auth::test_support::TestHome::new();
            let now = chrono::Utc::now().timestamp();
            let mut source = saved_chatgpt_generation("automatic-source", now - 600, now + 3600);
            source.codex_login.login_owner_id = Some("source-owner".into());
            let mut target = saved_chatgpt_generation(
                "automatic-target",
                now - 600,
                if change == "expired target" {
                    now - 60
                } else {
                    now + 3600
                },
            );
            target.codex_login.login_owner_id = Some("target-owner".into());
            let mut store = AccountsStore {
                active_account_id: Some(target.id.clone()),
                accounts: vec![source.clone(), target.clone()],
                ..Default::default()
            };
            save_accounts(&store).unwrap();
            crate::auth::switch_to_account(&source).unwrap();
            let before = super::get_auto_switch_source().await.unwrap().unwrap();
            assert_eq!(before.account.id, source.id);
            let revision = crate::auth::account_credential_revision(&target).unwrap();
            match change {
                "logout" => std::fs::remove_file(get_codex_auth_file().unwrap()).unwrap(),
                "source" => {
                    let next = saved_chatgpt_generation("new-source-access", now - 300, now + 3600);
                    let (
                        AuthData::ChatGPT {
                            access_token: old, ..
                        },
                        AuthData::ChatGPT {
                            access_token: access,
                            ..
                        },
                    ) = (&mut source.auth_data, next.auth_data)
                    else {
                        panic!("expected ChatGPT credentials")
                    };
                    *old = access;
                    crate::auth::switch_to_account(&source).unwrap();
                    let after = super::get_auto_switch_source().await.unwrap().unwrap();
                    assert_eq!(after.account.id, before.account.id);
                    assert_ne!(after.live_revision, before.live_revision);
                }
                "target" => {
                    let AuthData::ChatGPT { access_token, .. } = &mut store.accounts[1].auth_data
                    else {
                        panic!("expected ChatGPT credentials");
                    };
                    *access_token = "synthetic-new-target".into();
                    save_accounts(&store).unwrap();
                }
                _ => {}
            }
            let live =
                crate::auth::live_auth_generation(read_current_auth().unwrap().as_ref()).unwrap();
            let outcome = super::switch_account_if_current(
                target.id,
                source.id,
                before.live_revision,
                revision,
            )
            .await;
            assert!(matches!(
                outcome,
                super::AutomaticSwitchOutcome::Rejected { .. }
            ));
            let after =
                crate::auth::live_auth_generation(read_current_auth().unwrap().as_ref()).unwrap();
            assert_eq!(after, live);
            assert!(load_accounts().unwrap().pending_auth_write.is_none());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn automatic_switch_can_leave_a_verified_blocked_live_grant_passively() {
        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let mut retired = saved_chatgpt_generation("retired-live", now - 1200, now + 1800);
        retired.codex_login.login_owner_id = Some("fixture-owner".into());
        let mut source = saved_chatgpt_generation("current-saved", now - 600, now + 3600);
        source.codex_login.login_owner_id = retired.codex_login.login_owner_id.clone();
        let mut target = saved_chatgpt_generation("working-target", now - 600, now + 3600);
        target.codex_login.login_owner_id = Some("separate-owner".into());
        let mut store = AccountsStore {
            active_account_id: Some(target.id.clone()),
            accounts: vec![source.clone(), target.clone()],
            ..Default::default()
        };
        store.refresh_attempts.insert(
            crate::auth::account_refresh_fingerprint(&retired).unwrap(),
            crate::types::RefreshAttempt::Superseded,
        );
        save_accounts(&store).unwrap();
        crate::auth::switch_to_account(&retired).unwrap();
        let before = super::get_auto_switch_source().await.unwrap().unwrap();
        assert_eq!(before.account.id, source.id);
        assert!(before.terminal_auth_failure);
        assert!(super::list_accounts()
            .await
            .unwrap()
            .iter()
            .all(|account| !account.is_active));
        let revision = crate::auth::account_credential_revision(&target).unwrap();
        assert!(matches!(
            super::switch_account_if_current(
                target.id.clone(),
                source.id,
                before.live_revision,
                revision
            )
            .await,
            super::AutomaticSwitchOutcome::Committed
        ));
        let live = read_current_auth().unwrap().unwrap();
        assert!(crate::auth::account_represents_live(&target, &live).unwrap());
        assert_eq!(
            load_accounts().unwrap().active_account_id.as_deref(),
            Some(target.id.as_str())
        );
    }

    fn saved_chatgpt(generation: &str, expiry: i64) -> StoredAccount {
        saved_chatgpt_generation(generation, expiry - 3600, expiry)
    }

    fn saved_chatgpt_generation(generation: &str, issued: i64, expiry: i64) -> StoredAccount {
        use base64::Engine;
        let claims = serde_json::json!({
            "sub": "fixture-user",
            "exp": expiry,
            "iat": issued,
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
    async fn active_projection_follows_live_auth_and_clears_on_logout() {
        let _home = crate::auth::test_support::TestHome::new();
        let a = StoredAccount::new_api_key("A".into(), "fixture-a".into());
        let b = StoredAccount::new_api_key("B".into(), "fixture-b".into());
        save_accounts(&AccountsStore {
            active_account_id: Some(a.id.clone()),
            accounts: vec![a, b.clone()],
            ..AccountsStore::default()
        })
        .unwrap();
        crate::auth::switch_to_account(&b).unwrap();
        let active = super::get_active_account_info().await.unwrap().unwrap();
        assert_eq!(active.id, b.id);
        assert!(active.is_active);
        std::fs::remove_file(get_codex_auth_file().unwrap()).unwrap();
        assert!(super::get_active_account_info().await.unwrap().is_none());
        assert!(super::list_accounts()
            .await
            .unwrap()
            .iter()
            .all(|account| !account.is_active));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn same_user_saved_logins_use_their_own_credentials() {
        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now().timestamp();
        let saved = saved_chatgpt("independent-a", now + 3_600);
        let live = saved_chatgpt("independent-b", now + 7_200);
        crate::auth::switch_to_account(&live).unwrap();
        save_accounts(&AccountsStore {
            active_account_id: Some(saved.id.clone()),
            accounts: vec![saved.clone(), live],
            ..AccountsStore::default()
        })
        .unwrap();
        let passive = crate::auth::account_for_passive_access(&saved).unwrap();
        assert_eq!(
            crate::auth::account_refresh_fingerprint(&passive),
            crate::auth::account_refresh_fingerprint(&saved)
        );
        switch_account_by_id(&saved.id).await.unwrap();
        assert_eq!(
            crate::auth::auth_generation(&read_current_auth().unwrap().unwrap()).unwrap(),
            crate::auth::account_auth_generation(&saved).unwrap()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ambiguous_outgoing_chatgpt_login_is_preserved() {
        let _home = crate::auth::test_support::TestHome::new();
        let expiry = chrono::Utc::now().timestamp() + 3_600;
        let first = saved_chatgpt("first", expiry);
        let second = saved_chatgpt("second", expiry);
        let live = saved_chatgpt("ambiguous", expiry + 3600);
        let target = StoredAccount::new_api_key("Target".into(), "fixture-target".into());
        crate::auth::switch_to_account(&live).unwrap();
        let path = get_codex_auth_file().unwrap();
        let original = std::fs::read(&path).unwrap();
        save_accounts(&AccountsStore {
            active_account_id: Some(first.id.clone()),
            accounts: vec![first.clone(), second, target.clone()],
            ..AccountsStore::default()
        })
        .unwrap();
        assert!(switch_account_by_id(&target.id).await.is_err());
        assert_eq!(std::fs::read(path).unwrap(), original);
        let store = load_accounts().unwrap();
        assert_eq!(
            crate::auth::account_refresh_fingerprint(&store.accounts[0]),
            crate::auth::account_refresh_fingerprint(&first)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn backup_formats_reject_a_blocked_refresh_credential() {
        let _home = crate::auth::test_support::TestHome::new();
        let account = saved_chatgpt("blocked", chrono::Utc::now().timestamp() + 3600);
        let mut store = AccountsStore {
            accounts: vec![account.clone()],
            ..Default::default()
        };
        store.refresh_attempts.insert(
            crate::auth::account_refresh_fingerprint(&account).unwrap(),
            crate::types::RefreshAttempt::Uncertain,
        );
        save_accounts(&store).unwrap();
        assert!(super::export_accounts_slim_text().await.is_err());
        assert!(super::export_accounts_full_encrypted_bytes().await.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn exports_reconcile_newer_issued_live_grant_with_shorter_expiry() {
        for slim in [true, false] {
            let _home = crate::auth::test_support::TestHome::new();
            let now = chrono::Utc::now().timestamp();
            let old = saved_chatgpt_generation("backup-old", now - 1800, now + 7200);
            let live = saved_chatgpt_generation("backup-live", now - 600, now + 3600);
            crate::auth::switch_to_account(&live).unwrap();
            save_accounts(&AccountsStore {
                accounts: vec![old.clone()],
                ..Default::default()
            })
            .unwrap();

            let expected = crate::auth::account_refresh_fingerprint(&live);
            let restored = if slim {
                let text = super::export_accounts_slim_text().await.unwrap();
                let decoded = super::decode_slim_payload(&text).unwrap();
                assert_eq!(decoded.active_name.as_deref(), Some(old.name.as_str()));
                decoded.accounts[0]
                    .refresh_token
                    .as_ref()
                    .map(|token| crate::auth::refresh_fingerprint(token))
            } else {
                let bytes = super::export_accounts_full_encrypted_bytes().await.unwrap();
                let decoded =
                    super::decode_full_encrypted_store(&bytes, super::FULL_PRESET_PASSPHRASE)
                        .unwrap();
                assert!(decoded.refresh_attempts.is_empty());
                assert!(decoded.pending_auth_write.is_none());
                assert_eq!(decoded.active_account_id.as_deref(), Some(old.id.as_str()));
                crate::auth::account_refresh_fingerprint(&decoded.accounts[0])
            };
            assert_eq!(restored, expected);
            let current = load_accounts().unwrap();
            assert_eq!(
                crate::auth::account_refresh_fingerprint(&current.accounts[0]),
                expected
            );
            assert!(current
                .refresh_attempts
                .contains_key(&crate::auth::account_refresh_fingerprint(&old).unwrap()));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn modern_workspace_session_requires_full_export_and_pending_blocks_both() {
        let _home = crate::auth::test_support::TestHome::new();
        let mut account = saved_chatgpt("backup-owned", chrono::Utc::now().timestamp() + 3600);
        account.codex_login.login_owner_id = Some("fixture-owner".into());
        account.codex_login.oauth_provenance = Some(crate::types::OAuthProvenance {
            issuer: crate::auth::DEFAULT_ISSUER.into(),
            client_id: crate::auth::CLIENT_ID.into(),
        });
        let mut store = AccountsStore {
            accounts: vec![account.clone()],
            ..Default::default()
        };
        save_accounts(&store).unwrap();
        assert!(super::export_accounts_slim_text().await.is_err());
        let full = super::export_accounts_full_encrypted_bytes().await.unwrap();
        let restored =
            super::decode_full_encrypted_store(&full, super::FULL_PRESET_PASSPHRASE).unwrap();
        assert_eq!(restored.accounts[0].codex_login, account.codex_login);
        crate::auth::stage_auth_write(
            &mut store,
            &account.id,
            &get_codex_auth_file().unwrap(),
            None,
            true,
        )
        .unwrap();
        assert!(super::export_accounts_slim_text()
            .await
            .unwrap_err()
            .contains("pending"));
        assert!(super::export_accounts_full_encrypted_bytes()
            .await
            .unwrap_err()
            .contains("pending"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn selecting_only_active_account_finishes_local_journal() {
        let _home = crate::auth::test_support::TestHome::new();
        let account = StoredAccount::new_api_key("Only".into(), "fixture-only".into());
        crate::auth::switch_to_account(&account).unwrap();
        let mut store = AccountsStore {
            accounts: vec![account.clone()],
            active_account_id: Some(account.id.clone()),
            ..Default::default()
        };
        let live = read_current_auth().unwrap();
        let generation = crate::auth::live_auth_generation(live.as_ref()).unwrap();
        crate::auth::stage_auth_write(
            &mut store,
            &account.id,
            &get_codex_auth_file().unwrap(),
            generation,
            true,
        )
        .unwrap();
        let rows = super::list_accounts().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].is_active);
        switch_account_by_id(&account.id).await.unwrap();
        assert!(load_accounts().unwrap().pending_auth_write.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn explicitly_replace_superseded_live_grant_for_known_owner() {
        for (select_other, owner_id) in [
            (false, Some("stable-owner")),
            (true, Some("stable-owner")),
            (false, None),
            (true, None),
        ] {
            let _home = crate::auth::test_support::TestHome::new();
            let now = chrono::Utc::now().timestamp();
            let mut retired = saved_chatgpt("retired", now + 1800);
            let mut saved = saved_chatgpt("saved-new", now + 3600);
            retired.codex_login.login_owner_id = owner_id.map(str::to_owned);
            saved.codex_login.login_owner_id = retired.codex_login.login_owner_id.clone();
            let other = StoredAccount::new_api_key("Other".into(), "fixture-other".into());
            let mut store = AccountsStore {
                active_account_id: Some(saved.id.clone()),
                accounts: vec![saved.clone(), other.clone()],
                ..Default::default()
            };
            let fingerprint = crate::auth::account_refresh_fingerprint(&retired).unwrap();
            store.refresh_attempts.insert(
                fingerprint.clone(),
                crate::types::RefreshAttempt::Superseded,
            );
            if owner_id.is_none() {
                store
                    .retired_refresh_owners
                    .insert(fingerprint, saved.id.clone());
            }
            save_accounts(&store).unwrap();
            crate::auth::switch_to_account(&retired).unwrap();
            assert!(!super::list_accounts()
                .await
                .unwrap()
                .iter()
                .any(|account| account.is_active));
            assert!(crate::auth::account_for_passive_access(&saved).is_err());
            let target = if select_other { &other } else { &saved };
            switch_account_by_id(&target.id).await.unwrap();
            assert!(crate::auth::account_represents_live(
                target,
                &read_current_auth().unwrap().unwrap()
            )
            .unwrap());
        }
    }

    #[test]
    fn same_grant_workspace_routing_accepts_an_access_exchange_at_equal_iat() {
        use base64::Engine;
        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now();
        let mut saved =
            saved_chatgpt_generation("selected-origin", now.timestamp(), now.timestamp() + 3600);
        saved.auth_last_refresh = Some(now);
        saved.codex_login.login_owner_id = Some("same-owner".into());
        let mut routed = saved.clone();
        let AuthData::ChatGPT {
            access_token,
            account_id,
            ..
        } = &mut routed.auth_data
        else {
            panic!("expected ChatGPT credentials");
        };
        let claims = serde_json::json!({
            "sub": "fixture-user",
            "iat": now.timestamp(),
            "exp": now.timestamp() + 3600,
            "https://api.openai.com/auth": {"chatgpt_account_id":"new-workspace"}
        });
        let jwt = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        *access_token = format!("header.{jwt}.new-access");
        *account_id = Some("new-workspace".into());
        crate::auth::switch_to_account(&routed).unwrap();
        let store = AccountsStore {
            accounts: vec![saved.clone()],
            ..Default::default()
        };
        let live = read_current_auth().unwrap().unwrap();
        let reconciled =
            crate::auth::resolve_saved_account(&store, &saved.id, Some(&live)).unwrap();
        assert!(crate::auth::account_represents_live(&reconciled, &live).unwrap());
        assert!(
            matches!(reconciled.auth_data, AuthData::ChatGPT {account_id, ..} if account_id.as_deref() == Some("new-workspace"))
        );

        let mut conflicting = live;
        conflicting.tokens.as_mut().unwrap().account_id = Some("other-workspace".into());
        assert!(crate::auth::resolve_saved_account(&store, &saved.id, Some(&conflicting)).is_err());
    }

    #[test]
    fn signed_issuance_takes_priority_over_local_refresh_clock() {
        let _home = crate::auth::test_support::TestHome::new();
        let now = chrono::Utc::now();
        let mut saved =
            saved_chatgpt_generation("clock-saved", now.timestamp() - 600, now.timestamp() + 3600);
        let mut live =
            saved_chatgpt_generation("clock-live", now.timestamp() - 300, now.timestamp() + 1800);
        saved.auth_last_refresh = Some(now);
        live.auth_last_refresh = Some(now - chrono::TimeDelta::minutes(5));
        let store = AccountsStore {
            accounts: vec![saved.clone()],
            ..Default::default()
        };
        crate::auth::switch_to_account(&live).unwrap();
        let resolved = crate::auth::resolve_saved_account(
            &store,
            &saved.id,
            read_current_auth().unwrap().as_ref(),
        )
        .unwrap();
        assert_eq!(
            crate::auth::account_refresh_fingerprint(&resolved),
            crate::auth::account_refresh_fingerprint(&live)
        );
        let store = AccountsStore {
            accounts: vec![live.clone()],
            ..Default::default()
        };
        crate::auth::switch_to_account(&saved).unwrap();
        assert!(crate::auth::resolve_saved_account(
            &store,
            &live.id,
            read_current_auth().unwrap().as_ref()
        )
        .is_err());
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
