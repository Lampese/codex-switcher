//! Same-name imports require a separate, short-lived confirmation. Only the
//! opaque confirmation ID and local account ID ever leave the backend.
use crate::auth::{
    acquire_auth_operation_lock, add_account_to_store, load_accounts, mutate_accounts,
};
use crate::types::{AccountInfo, StoredAccount};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, serde::Serialize)]
#[serde(untagged)]
pub enum AccountAddition {
    Saved(AccountInfo),
    Confirmation {
        confirmation_id: String,
        account_id: String,
    },
    Skipped {
        skipped: bool,
    },
}

struct Pending {
    id: String,
    previous: StoredAccount,
    incoming: StoredAccount,
    expires: Instant,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
const LIFETIME: Duration = Duration::from_secs(300);

pub(super) fn add_or_confirm(
    account: StoredAccount,
    skip_duplicate: bool,
) -> Result<AccountAddition, String> {
    let mut pending = None;
    let result = mutate_accounts(|store| {
        if let Some(previous) = store.accounts.iter().find(|old| old.name == account.name) {
            if skip_duplicate {
                return Ok(AccountAddition::Skipped { skipped: true });
            }
            super::oauth::validate_relogin_identity(previous, &account)
                .map_err(|_| anyhow::anyhow!("This name is already taken. The user and workspace could not both be matched. Choose a different name."))?;
            let confirmation_id = Uuid::new_v4().to_string();
            pending = Some(Pending {
                id: confirmation_id.clone(),
                previous: previous.clone(),
                incoming: account,
                expires: Instant::now() + LIFETIME,
            });
            return Ok(AccountAddition::Confirmation { confirmation_id, account_id: previous.id.clone() });
        }
        // One login saved twice gives two cards that share limits and fight over tokens.
        if let Some(existing) = store
            .accounts
            .iter()
            .find(|old| super::oauth::validate_relogin_identity(old, &account).is_ok())
        {
            anyhow::bail!("This login is already saved as '{}'. Sign in with a different account.", existing.name);
        }
        let stored = add_account_to_store(store, account)?;
        Ok(AccountAddition::Saved(AccountInfo::from_stored(&stored, store.active_account_id.as_deref())))
    }).map_err(|err| err.to_string())?;
    if let Some(pending) = pending {
        *PENDING.lock().unwrap() = Some(pending);
        tokio::spawn(async {
            tokio::time::sleep(LIFETIME).await;
            PENDING
                .lock()
                .unwrap()
                .take_if(|pending| pending.expires <= Instant::now());
        });
    }
    Ok(result)
}

#[tauri::command]
pub async fn finish_account_replacement(
    confirmation_id: String,
    confirm: bool,
) -> Result<Option<AccountInfo>, String> {
    let pending = PENDING
        .lock()
        .unwrap()
        .take_if(|entry| entry.id == confirmation_id)
        .ok_or("This confirmation is no longer available. Add the account again.")?;
    if !confirm {
        return Ok(None);
    }
    let _guard = acquire_auth_operation_lock()
        .await
        .map_err(|error| error.to_string())?;
    if Instant::now() >= pending.expires {
        return Err("This confirmation expired. Add the account again.".into());
    }
    let stored = super::oauth::replace_confirmed(&pending.previous, pending.incoming)?;
    let store = load_accounts().map_err(|error| error.to_string())?;
    Ok(Some(AccountInfo::from_stored(
        &stored,
        store.active_account_id.as_deref(),
    )))
}
