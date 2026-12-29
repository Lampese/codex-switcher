//! Thread-local filesystem isolation for current-thread async command tests.

use anyhow::{Context, Result};
use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

thread_local! {
    static TEST_HOME: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn home_dir() -> Result<PathBuf> {
    TEST_HOME
        .with(|home| home.borrow().clone())
        .context("TestHome must be installed before filesystem access")
}

pub(crate) struct TestHome {
    root: PathBuf,
}

impl TestHome {
    pub(crate) fn new() -> Self {
        assert!(home_dir().is_err(), "test homes must not be nested");
        let root =
            std::env::temp_dir().join(format!("codex-switcher-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        TEST_HOME.with(|home| *home.borrow_mut() = Some(root.clone()));
        Self { root }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        TEST_HOME.with(|home| *home.borrow_mut() = None);
        // Only remove the unique temporary directory created by this fixture.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Run the same test binary as a separate client, with the same isolated home.
/// The parent holds the shared locks while the child probes them, then commits.
/// This fails deterministically if the locks are only in-process mutexes.
#[tokio::test(flavor = "current_thread")]
async fn desktop_and_web_share_transactions() {
    use super::{
        acquire_auth_operation_lock, add_account, get_config_dir, load_accounts, load_app_settings,
        mutate_accounts, mutate_app_settings, refresh_chatgpt_tokens,
    };
    use crate::types::{AuthData, StoredAccount, TrayDisplayMode};
    use std::time::{Duration, Instant};

    const CHILD_HOME: &str = "CODEX_SWITCHER_TEST_SHARED_HOME";
    if let Some(root) = std::env::var_os(CHILD_HOME) {
        TEST_HOME.with(|home| *home.borrow_mut() = Some(PathBuf::from(root)));
        let dir = get_config_dir().unwrap();
        for name in [
            "auth-operation.lock",
            "accounts.lock",
            "settings.lock",
            "scheduler.lock",
            "warmup-state.lock",
        ] {
            let lock = fs::File::options()
                .read(true)
                .write(true)
                .open(dir.join(name))
                .unwrap();
            assert!(matches!(
                lock.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
        }

        let rejected = load_accounts().unwrap().accounts.remove(0);
        fs::write(dir.join("ready"), []).unwrap();
        crate::commands::set_masked_account_ids(vec![rejected.id.clone()], None)
            .await
            .unwrap();
        mutate_app_settings(|settings| {
            settings.close_behavior_prompt_enabled = false;
            Ok(())
        })
        .unwrap();

        // A 401 arrived before the other process refreshed. Reuse its result.
        // The fixture has no usable refresh token and cannot make a live request.
        let refreshed = refresh_chatgpt_tokens(&rejected).await.unwrap();
        assert!(
            matches!(refreshed.auth_data, AuthData::ChatGPT {access_token, ..} if access_token == "rotated")
        );
        return;
    }

    let _home = TestHome::new();
    let account = add_account(StoredAccount::new_chatgpt(
        "initial".into(),
        None,
        None,
        None,
        "test-id".into(),
        "rejected".into(),
        String::new(),
        Some("workspace".into()),
    ))
    .unwrap();
    let _scheduler = super::try_lock_store("scheduler.lock").unwrap().unwrap();
    let _state = super::lock_store("warmup-state.lock").unwrap();
    let auth = acquire_auth_operation_lock().await.unwrap();
    let mut child = mutate_accounts(|store| {
        mutate_app_settings(|settings| {
            let mut child = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "auth::test_support::desktop_and_web_share_transactions",
                ])
                .env(CHILD_HOME, home_dir()?)
                .spawn()?;
            let ready = get_config_dir()?.join("ready");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ready.exists() {
                assert!(
                    child.try_wait()?.is_none(),
                    "child failed to probe shared locks"
                );
                assert!(Instant::now() < deadline, "child failed to start");
                std::thread::sleep(Duration::from_millis(10));
            }

            store.accounts[0].name = "renamed".into();
            if let AuthData::ChatGPT { access_token, .. } = &mut store.accounts[0].auth_data {
                *access_token = "rotated".into();
            }
            settings.tray_display_mode = TrayDisplayMode::IconAndSession;
            Ok(child)
        })
    })
    .unwrap();
    drop(auth);
    assert!(child.wait().unwrap().success());
    let store = load_accounts().unwrap();
    assert_eq!(store.accounts[0].name, "renamed");
    assert_eq!(store.masked_account_ids, vec![account.id]);
    let settings = load_app_settings().unwrap();
    assert_eq!(settings.tray_display_mode, TrayDisplayMode::IconAndSession);
    assert!(!settings.close_behavior_prompt_enabled);
}
