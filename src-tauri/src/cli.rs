//! The main binary handles these commands without initializing Tauri, creating
//! a window, starting a scheduler or changing GUI preferences.
use crate::{auth::load_accounts, commands::switch_account_by_id, types::AccountsStore};
use std::{ffi::OsString, io::Write};

const HELP: &str = "Usage: codex-switcher list\n       codex-switcher switch <name-or-id>";

#[derive(Debug, PartialEq)]
enum Command {
    List,
    Switch(String),
    Help,
    Invalid,
}

fn parse(args: &[OsString]) -> Option<Command> {
    let first = args.first()?.to_str()?;
    Some(match (first, &args[1..]) {
        ("list", []) => Command::List,
        ("switch", [target]) => match target.to_str() {
            Some(value) if !value.trim().is_empty() => Command::Switch(value.into()),
            _ => Command::Invalid,
        },
        ("--help" | "-h", []) => Command::Help,
        // Leave desktop launch arguments (such as macOS -psn_*) to Tauri.
        (flag, _) if flag.starts_with('-') => return None,
        _ => Command::Invalid,
    })
}

fn printable(s: &str) -> String {
    s.replace(char::is_control, " ")
}

fn listing(store: &AccountsStore) -> String {
    let mut rows = String::from("  ID\tNAME\n");
    for account in &store.accounts {
        let marker = if store.active_account_id.as_ref() == Some(&account.id) {
            '*'
        } else {
            ' '
        };
        let name = if store.masked_account_ids.contains(&account.id) {
            "[hidden]"
        } else {
            &account.name
        };
        rows.push_str(&format!(
            "{marker} {}\t{}\n",
            printable(&account.id),
            printable(name)
        ));
    }
    rows
}

fn resolve<'a>(store: &'a AccountsStore, target: &str) -> Result<&'a str, String> {
    let mut candidates = store
        .accounts
        .iter()
        .filter(|a| a.id == target || a.name == target);
    let account = candidates
        .next()
        .ok_or("Account not found. Run codex-switcher list.")?;
    if candidates.next().is_some() {
        return Err("Ambiguous account name or ID. Rename the conflicting account first.".into());
    }
    Ok(&account.id)
}

fn execute(command: Command) -> Result<String, String> {
    let store = load_accounts().map_err(|err| err.to_string())?;
    match command {
        Command::List => Ok(listing(&store)),
        Command::Switch(target) => {
            let id = resolve(&store, &target)?;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| err.to_string())?
                .block_on(switch_account_by_id(id))?;
            Ok(format!("Active account: {}\n", printable(id)))
        }
        _ => unreachable!(),
    }
}

pub fn run_cli() -> Option<i32> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let command = parse(&args)?;
    #[cfg(all(windows, not(debug_assertions)))]
    {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        // The release GUI uses the Windows subsystem and has no console of its own.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    if command == Command::Invalid {
        eprintln!("{HELP}");
        return Some(2);
    }
    let result = if command == Command::Help {
        Ok(format!("{HELP}\n"))
    } else {
        execute(command)
    };
    Some(match result {
        Ok(text) => i32::from(std::io::stdout().write_all(text.as_bytes()).is_err()),
        Err(message) => {
            eprintln!("codex-switcher: {}", printable(&message));
            1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{read_current_auth, save_accounts, test_support::TestHome};
    use crate::types::StoredAccount;

    #[test]
    fn commands_are_exact_and_desktop_flags_pass_through() {
        let command = |args: &[&str]| parse(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(command(&[]), None);
        assert_eq!(command(&["-psn_123"]), None);
        assert_eq!(command(&["--autostart"]), None);
        assert_eq!(command(&["list"]), Some(Command::List));
        assert_eq!(
            command(&["switch", "Team 1"]),
            Some(Command::Switch("Team 1".into()))
        );
        for args in [
            &["switch"][..],
            &["list", "extra"],
            &["switch", ""],
            &["switch", "a", "b"],
            &["remove"],
        ] {
            assert_eq!(command(args), Some(Command::Invalid));
        }
    }

    #[test]
    fn list_keeps_private_names_and_credentials_out_of_the_terminal() {
        let _home = TestHome::new();
        let mut secret = StoredAccount::new_api_key("private".into(), "secret-key".into());
        secret.email = Some("private@example.test".into());
        let public = StoredAccount::new_api_key("Team\n2\x1b".into(), "secret-key".into());
        save_accounts(&AccountsStore {
            accounts: vec![secret.clone(), public],
            masked_account_ids: vec![secret.id.clone()],
            active_account_id: Some(secret.id.clone()),
            ..Default::default()
        })
        .unwrap();
        let output = execute(Command::List).unwrap();
        assert!(output.contains(&format!("* {}\t[hidden]", secret.id)));
        assert!(output.contains("Team 2 "));
        assert!(!output.contains("private") && !output.contains("secret-key"));
        assert!(read_current_auth().unwrap().is_none());
    }

    #[test]
    fn switch_by_name_or_id_uses_the_same_login_transaction() {
        let _home = TestHome::new();
        let first = StoredAccount::new_api_key("Team 1".into(), "key-1".into());
        let second = StoredAccount::new_api_key("Team 2".into(), "key-2".into());
        let mut store = AccountsStore {
            accounts: vec![first.clone(), second.clone()],
            ..Default::default()
        };
        save_accounts(&store).unwrap();
        assert!(execute(Command::Switch("Team".into())).is_err());
        assert!(read_current_auth().unwrap().is_none());
        execute(Command::Switch(first.name)).unwrap();
        assert_eq!(
            read_current_auth()
                .unwrap()
                .unwrap()
                .openai_api_key
                .as_deref(),
            Some("key-1")
        );
        execute(Command::Switch(second.id.clone())).unwrap();
        assert_eq!(
            load_accounts().unwrap().active_account_id,
            Some(second.id.clone())
        );
        store.accounts[0].name = second.id.clone();
        assert!(resolve(&store, &second.id).is_err());
    }
}
