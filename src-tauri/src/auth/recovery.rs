//! Opt-in repair of an unreadable account list. Only the preview leaves Rust.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::persistence::{read_optional, write_atomic};
use super::storage::{accounts_backup_file, lock_accounts, validate_imported_store};
use super::{get_accounts_file, get_config_dir, read_current_auth};
use crate::types::AccountsStore;

#[derive(Serialize)]
pub struct RecoveryPreview {
    pub account_count: usize,
    pub source: &'static str,
    pub revision: String,
}

struct Candidate {
    preview: RecoveryPreview,
    damaged: Vec<u8>,
    store: AccountsStore,
}

// Called under accounts.lock for both the preview and the final confirmation.
fn candidate() -> Result<Option<Candidate>> {
    let Some(damaged) = read_optional(&get_accounts_file()?)? else {
        return Ok(None);
    };
    if serde_json::from_slice::<AccountsStore>(&damaged).is_ok() {
        return Ok(None);
    }

    let backup = read_optional(&accounts_backup_file()?)?;
    let (source, store) = match &backup {
        Some(bytes) => (
            "backup",
            serde_json::from_slice::<AccountsStore>(bytes).ok(),
        ),
        // Older versions could leave a valid object followed by leftover bytes.
        // Accept only a complete typed object, never guess at a truncated one.
        None => (
            "prefix",
            AccountsStore::deserialize(&mut serde_json::Deserializer::from_slice(&damaged)).ok(),
        ),
    };
    let Some(store) = store.filter(|store| validate_imported_store(store).is_ok()) else {
        return Ok(None);
    };

    // Bind confirmation to both exact inputs. The user must see a new preview
    // if another process replaces either file while the prompt is open.
    let mut hash = Sha256::new();
    hash.update(source.as_bytes());
    hash.update(Sha256::digest(&damaged));
    if let Some(bytes) = backup {
        hash.update(bytes);
    }
    let preview = RecoveryPreview {
        account_count: store.accounts.len(),
        source,
        revision: format!("{:x}", hash.finalize()),
    };
    Ok(Some(Candidate {
        preview,
        damaged,
        store,
    }))
}

pub(crate) fn preview_recovery() -> Result<Option<RecoveryPreview>> {
    let _lock = lock_accounts()?;
    Ok(candidate()?.map(|candidate| candidate.preview))
}

pub(crate) fn restore_confirmed(revision: &str) -> Result<()> {
    let _lock = lock_accounts()?;
    let mut candidate =
        candidate()?.context("No recoverable account list. Reload and try again.")?;
    ensure!(
        candidate.preview.revision == revision,
        "Account files changed. Reload before recovering."
    );

    // Never log in from a backup. Only keep a selection that is still live.
    let store = &mut candidate.store;
    let active = store
        .active_account_id
        .as_ref()
        .and_then(|id| store.accounts.iter().find(|account| &account.id == id));
    if !active
        .zip(read_current_auth().ok().flatten())
        .is_some_and(|(account, live)| super::live_auth_matches_account(account, &live))
    {
        store.active_account_id = None;
    }

    let archive = get_config_dir()?.join(format!("accounts.json.corrupt-{}", uuid::Uuid::new_v4()));
    write_atomic(&archive, &candidate.damaged)
        .context("Could not preserve the damaged file. No accounts were replaced.")?;
    // Do not rotate a damaged file into accounts.json.bak.
    write_atomic(&get_accounts_file()?, &serde_json::to_vec_pretty(store)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{
        add_account, get_codex_auth_file, load_accounts, mutate_accounts, switch_to_account,
        test_support::TestHome,
    };
    use crate::types::StoredAccount;
    use std::fs;

    fn account(name: &str) -> StoredAccount {
        StoredAccount::new_api_key(name.into(), "fixture-secret".into())
    }

    #[test]
    fn preview_is_read_only_and_confirmed_restore_preserves_original_backup_and_live_login() {
        let _home = TestHome::new();
        let first = add_account(account("saved")).unwrap();
        let path = get_accounts_file().unwrap();
        let backup = accounts_backup_file().unwrap();
        let good = fs::read(&path).unwrap();
        add_account(account("newer")).unwrap();
        mutate_accounts(|_| Ok(())).unwrap();
        assert!(add_account(account("saved")).is_err());
        assert_eq!(fs::read(&backup).unwrap(), good);
        assert!(preview_recovery().unwrap().is_none());

        switch_to_account(&StoredAccount::new_api_key("live".into(), "keep-me".into())).unwrap();
        let auth = get_codex_auth_file().unwrap();
        let live = fs::read(&auth).unwrap();
        let broken = b"{\"version\":1,\"accounts\":[";
        fs::write(&path, broken).unwrap();
        assert!(add_account(account("disallowed")).is_err());
        let preview = preview_recovery().unwrap().unwrap();
        assert_eq!(preview.source, "backup");
        assert_eq!(preview.account_count, 1);
        assert!(!serde_json::to_string(&preview)
            .unwrap()
            .contains("fixture-secret"));
        assert_eq!(fs::read(&path).unwrap(), broken);

        restore_confirmed(&preview.revision).unwrap();
        assert_eq!(load_accounts().unwrap().accounts, vec![first]);
        assert_eq!(fs::read(&auth).unwrap(), live);
        assert_eq!(fs::read(&backup).unwrap(), good);
        let archive = fs::read_dir(get_config_dir().unwrap())
            .unwrap()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("accounts.json.corrupt-")
            })
            .unwrap();
        assert_eq!(fs::read(archive.path()).unwrap(), broken);
        assert!(restore_confirmed(&preview.revision).is_err());
        assert_eq!(fs::read(&path).unwrap(), good);
    }

    #[test]
    fn legacy_trailing_bytes_can_be_recovered_but_truncated_json_cannot() {
        let _home = TestHome::new();
        let account = add_account(account("old")).unwrap();
        let path = get_accounts_file().unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(b"]} trailing bytes");
        fs::write(&path, &bytes).unwrap();
        let preview = preview_recovery().unwrap().unwrap();
        assert_eq!(preview.source, "prefix");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        restore_confirmed(&preview.revision).unwrap();
        assert_eq!(load_accounts().unwrap().accounts, vec![account]);
        fs::write(&path, b"{\"accounts\":[").unwrap();
        assert!(preview_recovery().unwrap().is_none());
        assert!(restore_confirmed(&preview.revision).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{\"accounts\":[");
    }

    #[test]
    fn reject_invalid_backup_or_changed_files_after_preview() {
        let _home = TestHome::new();
        add_account(account("a")).unwrap();
        add_account(account("b")).unwrap();
        let path = get_accounts_file().unwrap();
        let backup = accounts_backup_file().unwrap();
        fs::write(&path, b"broken").unwrap();
        let original = preview_recovery().unwrap().unwrap();
        fs::write(&path, b"changed").unwrap();
        assert!(restore_confirmed(&original.revision).is_err());
        let newer = preview_recovery().unwrap().unwrap();
        fs::write(
            &backup,
            serde_json::to_vec(&AccountsStore::default()).unwrap(),
        )
        .unwrap();
        assert!(restore_confirmed(&newer.revision).is_err());
        for bad in [
            "truncated",
            r#"{"version":1,"accounts":[],"active_account_id":"lost"}"#,
        ] {
            fs::write(&backup, bad).unwrap();
            assert!(preview_recovery().unwrap().is_none());
            assert!(restore_confirmed(&original.revision).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"changed");
        }
    }
}
