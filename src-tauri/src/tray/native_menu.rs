//! Keep the native menu attached for its entire lifetime. A usage report or
//! selection change must not replace the menu currently tracking mouse events.
use super::{account_menu_id, usage_suffix, ACCOUNT_ITEM_PREFIX};
use crate::language::escape_mnemonics;
use crate::types::{AccountsStore, AppSettings};
use std::borrow::Cow;
use tauri::{
    menu::{CheckMenuItemBuilder, Menu, MenuItemBuilder, MenuItemKind},
    AppHandle, Runtime,
};

struct Row {
    id: String,
    text: String,
    checked: Option<bool>,
}

fn rows(store: &AccountsStore) -> Vec<Row> {
    if store.accounts.is_empty() {
        return vec![Row {
            id: "empty".into(),
            text: crate::language::plain_label("No accounts configured").into(),
            checked: None,
        }];
    }
    store
        .accounts
        .iter()
        .map(|account| {
            let name = if store.masked_account_ids.contains(&account.id) {
                "••••••"
            } else {
                &account.name
            };
            Row {
                id: account_menu_id(&account.id),
                text: format!("{}{}", name, usage_suffix(&account.id)),
                checked: Some(store.active_account_id.as_ref() == Some(&account.id)),
            }
        })
        .collect()
}

impl Row {
    // In muda 0.17 the macOS check-item constructor and getter use literal
    // text, but set_text still parses mnemonics. Compare like with like.
    fn display_text(&self) -> Cow<'_, str> {
        if cfg!(target_os = "macos") || !self.text.contains('&') {
            Cow::Borrowed(&self.text)
        } else {
            Cow::Owned(escape_mnemonics(&self.text))
        }
    }

    fn build<R: Runtime>(&self, app: &AppHandle<R>) -> tauri::Result<MenuItemKind<R>> {
        Ok(match self.checked {
            Some(checked) => MenuItemKind::Check(
                CheckMenuItemBuilder::with_id(&self.id, self.display_text())
                    .checked(checked)
                    .build(app)?,
            ),
            None => MenuItemKind::MenuItem(
                MenuItemBuilder::with_id(&self.id, escape_mnemonics(&self.text))
                    .enabled(false)
                    .build(app)?,
            ),
        })
    }

    fn update<R: Runtime>(&self, item: &MenuItemKind<R>) -> tauri::Result<()> {
        match (item, self.checked) {
            (MenuItemKind::Check(check), Some(selected)) => {
                if check.text()? != self.display_text() {
                    check.set_text(escape_mnemonics(&self.text))?;
                }
                // Native menus may toggle a check before the backend accepts a switch.
                if check.is_checked()? != selected {
                    check.set_checked(selected)?;
                }
            }
            (MenuItemKind::MenuItem(empty), None) if empty.text()? != self.display_text() => {
                empty.set_text(escape_mnemonics(&self.text))?
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
enum Edit {
    Remove(usize),
    Insert(usize),
    Move(usize, usize),
}

// Indices refer to the account prefix only. Never detach Open, Dock or Quit.
fn edits<'a>(mut existing: Vec<&'a str>, wanted: &'a [Row]) -> Vec<Edit> {
    let ids: std::collections::HashSet<_> = wanted.iter().map(|r| r.id.as_str()).collect();
    let mut result = Vec::new();
    for pos in (0..existing.len()).rev() {
        if !ids.contains(existing[pos]) {
            result.push(Edit::Remove(pos));
            existing.remove(pos);
        }
    }
    for (pos, row) in wanted.iter().enumerate() {
        if existing.get(pos).copied() == Some(row.id.as_str()) {
            continue;
        }
        if let Some(offset) = existing[pos..].iter().position(|id| *id == row.id) {
            existing.remove(pos + offset);
            result.push(Edit::Move(pos + offset, pos));
        } else {
            result.push(Edit::Insert(pos));
        }
        existing.insert(pos, &row.id);
    }
    result
}

pub(super) fn sync<R: Runtime>(
    app: &AppHandle<R>,
    menu: &Menu<R>,
    store: &AccountsStore,
    settings: &AppSettings,
) -> tauri::Result<()> {
    let items = menu.items()?;
    let mut accounts: Vec<_> = items
        .iter()
        .take_while(|entry| {
            let id = entry.id().as_ref();
            id == "empty" || id.starts_with(ACCOUNT_ITEM_PREFIX)
        })
        .cloned()
        .collect();
    let wanted = rows(store);
    for edit in edits(
        accounts.iter().map(|item| item.id().as_ref()).collect(),
        &wanted,
    ) {
        match edit {
            Edit::Remove(pos) => {
                menu.remove_at(pos)?;
                accounts.remove(pos);
            }
            Edit::Move(from, to) => {
                menu.remove_at(from)?;
                let item = accounts.remove(from);
                menu.insert(&item, to)?;
                accounts.insert(to, item);
            }
            Edit::Insert(pos) => {
                let item = wanted[pos].build(app)?;
                menu.insert(&item, pos)?;
                accounts.insert(pos, item);
            }
        }
    }
    for (item, row) in accounts.iter().zip(wanted) {
        row.update(item)?;
    }
    #[cfg(target_os = "macos")]
    for dock in items.iter().filter_map(MenuItemKind::as_submenu) {
        for item in dock.items()? {
            if let Some(check) = item.as_check_menuitem() {
                if let Some(mode) = crate::app_menu::dock_display_mode_for_item(check.id().as_ref())
                {
                    let selected = settings.dock_display_mode == mode;
                    if check.is_checked()? != selected {
                        check.set_checked(selected)?;
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = settings;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::StoredAccount;

    #[test]
    fn literal_ampersands_survive_creation_and_quota_updates() {
        let row = Row {
            id: account_menu_id("a"),
            text: "R&D && QA".into(),
            checked: Some(true),
        };
        #[cfg(target_os = "macos")]
        assert_eq!(row.display_text(), "R&D && QA");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(row.display_text(), "R&&D &&&& QA");
        assert_eq!(escape_mnemonics(&row.text), "R&&D &&&& QA");
    }

    #[test]
    fn only_structure_changes_touch_native_item_positions() {
        let mut a = StoredAccount::new_api_key("secret".into(), "key".into());
        a.id = "a".into();
        let mut b = StoredAccount::new_api_key("B".into(), "other".into());
        b.id = "b".into();
        let store = AccountsStore {
            accounts: vec![a, b],
            active_account_id: Some("b".into()),
            masked_account_ids: vec!["a".into()],
            ..Default::default()
        };
        let mut wanted = rows(&store);
        assert!(!wanted[0].text.contains("secret"));
        assert_eq!(wanted[1].checked, Some(true));
        wanted[0].text.push_str(" 5h:90%");
        assert!(edits(vec!["account:a", "account:b"], &wanted).is_empty());
        assert_eq!(
            edits(vec!["account:b", "account:a"], &wanted),
            [Edit::Move(1, 0)]
        );
        assert_eq!(edits(vec!["account:b"], &wanted), [Edit::Insert(0)]);
        assert_eq!(
            edits(vec!["account:a", "account:x", "account:b"], &wanted),
            [Edit::Remove(1)]
        );
        assert_eq!(
            edits(vec!["empty"], &wanted),
            [Edit::Remove(0), Edit::Insert(0), Edit::Insert(1)]
        );
        assert_eq!(
            edits(vec!["account:b"], &rows(&AccountsStore::default())),
            [Edit::Remove(0), Edit::Insert(0)]
        );
    }
}
