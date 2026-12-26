//! Serialize desktop commands across the main window, web and both tray entry points.
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OwnedMutexGuard};

pub(crate) struct Lease {
    id: String,
    touched: Instant,
}
#[cfg(test)]
thread_local! {
    static TEST_OWNER: Arc<Mutex<Option<Lease>>> = Arc::new(Mutex::new(None));
}
#[cfg(not(test))]
static OWNER: std::sync::LazyLock<Arc<Mutex<Option<Lease>>>> =
    std::sync::LazyLock::new(|| Arc::new(Mutex::new(None)));
const BUSY: &str = "Another Codex operation is in progress. Try again when it finishes.";

// Expire an abandoned webview between commands, never a command still running.
pub(crate) fn enter(id: Option<&str>) -> Result<OwnedMutexGuard<Option<Lease>>, String> {
    #[cfg(test)]
    let lock = TEST_OWNER.with(Arc::clone);
    #[cfg(not(test))]
    let lock = Arc::clone(&OWNER);
    let mut owner = lock.try_lock_owned().map_err(|_| BUSY)?;
    if owner
        .as_ref()
        .is_some_and(|l| l.touched.elapsed() > Duration::from_secs(300))
    {
        *owner = None;
    }
    if owner.as_ref().map(|l| l.id.as_str()) != id {
        return Err(BUSY.into());
    }
    if let Some(lease) = owner.as_mut() {
        lease.touched = Instant::now();
    }
    Ok(owner)
}

#[tauri::command]
pub async fn begin_codex_transition(
    account_id: Option<String>,
    expected_active_id: Option<String>,
) -> Result<String, String> {
    let mut owner = enter(None)?;
    if let Some(id) = account_id {
        let _auth = crate::auth::AUTH_OPERATION_LOCK.lock().await;
        if let Some(source) = expected_active_id {
            #[cfg(all(windows, not(test)))]
            super::process::ensure_no_windows_terminal()?;
            if super::get_live_active_account_info().await?.map(|a| a.id) != Some(source) {
                return Err("The active account changed before closing Codex".into());
            }
        }
        let target = crate::auth::get_account(&id)
            .map_err(|e| e.to_string())?
            .ok_or("Account removed")?;
        crate::auth::ensure_chatgpt_tokens_fresh_locked(&target)
            .await
            .map_err(|e| format!("Could not prepare account. Codex was left open. {e}"))?;
    }
    let id = uuid::Uuid::new_v4().to_string();
    *owner = Some(Lease {
        id: id.clone(),
        touched: Instant::now(),
    });
    Ok(id)
}

#[tauri::command]
pub async fn end_codex_transition(operation_id: String) -> Result<(), String> {
    *enter(Some(&operation_id))? = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{
        get_live_active_account_info, switch_account_by_id, switch_during_transition,
    };
    use crate::{
        auth::{save_accounts, test_support::TestHome},
        types::{AccountsStore, StoredAccount},
    };

    #[tokio::test(flavor = "current_thread")]
    async fn malformed_login_needs_manual_repair_and_deletion_does_not_activate_a_neighbor() {
        let _home = TestHome::new();
        let a = StoredAccount::new_api_key("A".into(), "test-a".into());
        let b = StoredAccount::new_api_key("B".into(), "test-b".into());
        save_accounts(&AccountsStore {
            accounts: vec![a.clone(), b.clone()],
            active_account_id: Some(a.id.clone()),
            ..Default::default()
        })
        .unwrap();
        let path = crate::auth::get_codex_auth_file().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{").unwrap();
        assert!(
            begin_codex_transition(Some(b.id.clone()), Some(a.id.clone()))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
        switch_account_by_id(&b.id).await.unwrap();
        assert_eq!(
            get_live_active_account_info().await.unwrap().unwrap().id,
            b.id
        );
        crate::auth::remove_account(&b.id).unwrap();
        assert!(crate::auth::load_accounts()
            .unwrap()
            .active_account_id
            .is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stress_repeated_transitions_and_competing_entry_points() {
        let _home = TestHome::new();
        let accounts: Vec<_> = (0..5)
            .map(|i| StoredAccount::new_api_key(format!("Fixture {i}"), format!("test-key-{i}")))
            .collect();
        save_accounts(&AccountsStore {
            accounts: accounts.clone(),
            ..Default::default()
        })
        .unwrap();
        switch_account_by_id(&accounts[0].id).await.unwrap();
        let mut source = accounts[0].id.clone();
        for (i, index) in (0..200)
            .map(|i| (i + 1) % 2)
            .chain((1..=100).map(|i| i % 5))
            .enumerate()
        {
            let id = accounts[index].id.clone();
            let lease = begin_codex_transition(Some(id.clone()), Some(source.clone()))
                .await
                .unwrap();
            if i < 100 {
                assert!(begin_codex_transition(None, None).await.is_err());
            }
            if i < 50 {
                assert!(switch_account_by_id(&accounts[4].id).await.is_err());
            }
            switch_during_transition(lease.clone(), id.clone(), Some(source))
                .await
                .unwrap();
            end_codex_transition(lease.clone()).await.unwrap();
            assert!(enter(Some(&lease)).is_err());
            assert_eq!(
                get_live_active_account_info().await.unwrap().unwrap().id,
                id
            );
            source = id;
        }
    }
}
