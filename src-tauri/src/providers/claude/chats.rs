//! The Claude Code chats in Claude Desktop's Code tab.
//!
//! Claude lists them per account, from
//! `claude-code-sessions/<account>/<org>/local_<id>.json`. The conversations are
//! in `~/.claude/projects` and shared, so a chat only needs its entry to show up
//! in another account. `deleted_<id>` marks one that was deleted there.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{sha256_hex, Identity};
use crate::providers::storage::{check_account_id, parse_private, replace_private_file};

/// Each account's own: its remote sessions on claude.ai, which no other one can
/// use, its star and its connectors.
const ACCOUNT_KEYS: [&str; 7] = [
    "bridgeSessionIds",
    "cloudSessionId",
    "remoteControlKeptServerCopyId",
    "isStarred",
    "remoteMcpServersConfig",
    "enabledMcpTools",
    "connectorWireNames",
];
/// Claude goes on by itself with a chat it marked so as it quit. Carried over,
/// that would use up another account's quota unasked.
const QUIT_MARKS: [&str; 3] = [
    "interruptedByQuitAt",
    "interruptedUnseenResume",
    "interruptedAwaitingPerson",
];
const ARCHIVED: &str = "isArchived";
const ARCHIVE_SET_AT: &str = "archiveSetAtMs";
const ARCHIVED_IN_TERMINAL_AT: &str = "archivedInTerminalAtMs";
const ARCHIVE_INDEX: &str = "archived-sessions.idx";

/// What decides about a chat. The rest of an entry is only read to write it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    session_id: String,
    #[serde(default)]
    cli_session_id: Option<String>,
    last_activity_at: Value,
    #[serde(default)]
    is_archived: Value,
    #[serde(default)]
    archive_set_at_ms: Value,
    #[serde(default)]
    archived_in_terminal_at_ms: Value,
}

struct Entry {
    path: PathBuf,
    /// Also the file name, without `.json`.
    id: String,
    /// The conversation. It changes with `/clear`.
    cli: Option<String>,
    header: Header,
    hash: String,
    modified: SystemTime,
}

impl Entry {
    fn read(path: PathBuf, id: &str) -> Result<Self> {
        let data = read_file(&path)?.context("The entry is gone")?;
        let modified = fs::symlink_metadata(&path)?.modified()?;
        let header: Header = parse_private(&data)?;
        if header.session_id != id {
            bail!("The entry belongs to another chat");
        }
        // Taken for 0, a time in another form would make the entry the oldest.
        let is_time = |value: &Value| value.is_null() || millis(value).is_some();
        if millis(&header.last_activity_at).is_none()
            || !is_time(&header.archive_set_at_ms)
            || !is_time(&header.archived_in_terminal_at_ms)
            || !(header.is_archived.is_null() || header.is_archived.is_boolean())
        {
            bail!("The entry has another form");
        }
        Ok(Self {
            path,
            id: id.to_string(),
            cli: header.cli_session_id.clone().filter(|cli| !cli.is_empty()),
            header,
            hash: sha256_hex(&data),
            modified,
        })
    }

    fn activity(&self) -> i64 {
        millis(&self.header.last_activity_at).unwrap_or(0)
    }

    /// When this copy last knew whether the chat is archived.
    fn known_at(&self) -> i64 {
        [
            &self.header.archive_set_at_ms,
            &self.header.archived_in_terminal_at_ms,
        ]
        .into_iter()
        .filter_map(millis)
        .fold(self.activity(), i64::max)
    }

    fn is_archived(&self) -> bool {
        self.header.is_archived == json!(true)
    }

    fn shows_as_archived(&self) -> bool {
        self.is_archived() || !self.header.archived_in_terminal_at_ms.is_null()
    }

    fn archive_fields(&self) -> [(&'static str, &Value); 3] {
        [
            (ARCHIVED, &self.header.is_archived),
            (ARCHIVE_SET_AT, &self.header.archive_set_at_ms),
            (
                ARCHIVED_IN_TERMINAL_AT,
                &self.header.archived_in_terminal_at_ms,
            ),
        ]
    }

    fn load(&self) -> Result<Map<String, Value>> {
        let data = read_file(&self.path)?.context("The entry is gone")?;
        if sha256_hex(&data) != self.hash {
            bail!("Claude's chats were changed meanwhile");
        }
        parse_private(&data)
    }
}

/// What the file holds, or `None` when there is none. Anything else than a
/// file, such as a link, is not opened.
fn read_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(Some(fs::read(path)?)),
        Ok(_) => bail!("Not a file"),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn millis(value: &Value) -> Option<i64> {
    // Out of range, it would count as the latest time of all.
    let whole = |value: f64| (value.abs() < 1e15).then_some(value as i64);
    value.as_i64().or_else(|| value.as_f64().and_then(whole))
}

#[derive(Default)]
struct Folder {
    entries: Vec<Entry>,
    /// Entries this app does not understand, so it leaves them alone.
    unreadable: BTreeSet<String>,
    deleted: BTreeSet<String>,
}

impl Folder {
    fn read(dir: &Path) -> Result<Self> {
        let mut folder = Self::default();
        let files = match fs::read_dir(dir) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(folder),
            files => files?,
        };
        for file in files {
            let file = file?;
            let Ok(name) = file.file_name().into_string() else {
                continue;
            };
            if let Some(id) = name.strip_prefix("deleted_") {
                folder.deleted.insert(format!("local_{id}"));
            } else if let Some(id) = name
                .strip_suffix(".json")
                .filter(|id| id.starts_with("local_"))
            {
                match Entry::read(file.path(), id) {
                    Ok(entry) => folder.entries.push(entry),
                    Err(_) => {
                        folder.unreadable.insert(id.to_string());
                    }
                }
            }
        }
        Ok(folder)
    }
}

/// The account's folder, or `None` when it, or one above it, leads elsewhere.
fn folder_of(root: &Path, identity: &Identity) -> Option<PathBuf> {
    check_account_id(&identity.account).ok()?;
    check_account_id(&identity.org).ok()?;
    let account = root.join(&identity.account);
    let org = account.join(&identity.org);
    let is_own_folder = |dir: &Path| match fs::symlink_metadata(dir) {
        // False for a link and for a junction on Windows
        Ok(metadata) => metadata.file_type().is_dir(),
        Err(error) => error.kind() == ErrorKind::NotFound,
    };
    (is_own_folder(root) && is_own_folder(&account) && is_own_folder(&org)).then_some(org)
}

/// The ids a conversation goes by in the accounts.
type Aliases = BTreeMap<String, BTreeSet<String>>;

fn ids_of<'a>(entry: &'a Entry, aliases: &'a Aliases) -> impl Iterator<Item = &'a String> {
    let others = entry.cli.as_ref().and_then(|cli| aliases.get(cli));
    std::iter::once(&entry.id).chain(others.into_iter().flatten())
}

/// A chat as the account is to have it.
struct Chat<'a> {
    own: Option<&'a Entry>,
    content: &'a Entry,
    archive: &'a Entry,
}

impl Chat<'_> {
    fn is_new_content(&self) -> bool {
        self.own.is_none_or(|own| own.path != self.content.path)
    }

    fn is_changed(&self) -> bool {
        self.is_new_content() || self.content.archive_fields() != self.archive.archive_fields()
    }

    fn encode(&self) -> Result<Vec<u8>> {
        let mut entry = self.content.load()?;
        if self.is_new_content() {
            let mut own = self.own.map(Entry::load).transpose()?.unwrap_or_default();
            for key in ACCOUNT_KEYS {
                match own.remove(key) {
                    Some(value) => entry.insert(key.to_string(), value),
                    None => entry.remove(key),
                };
            }
        }
        for key in QUIT_MARKS {
            entry.remove(key);
        }
        for (key, value) in self.archive.archive_fields() {
            match value {
                Value::Null => entry.remove(key),
                value => entry.insert(key.to_string(), value.clone()),
            };
        }
        Ok(serde_json::to_vec(&entry)?)
    }

    /// A copy is no work in the chat, so it keeps the time of the last one.
    fn modified(&self) -> SystemTime {
        if self.is_new_content() {
            self.content.modified
        } else {
            self.content.modified.max(self.archive.modified)
        }
    }
}

/// What the account is to have of all chats. The copy of a chat that was worked
/// on last wins. Archiving is no work, so its state is looked for separately.
fn plan<'a>(own: &'a Folder, others: &'a [Folder], aliases: &Aliases) -> Vec<Chat<'a>> {
    let is_deleted = |folder: &Folder, entry: &Entry| {
        ids_of(entry, aliases).any(|id| folder.deleted.contains(id))
    };
    let mut sources: Vec<&Entry> = others
        .iter()
        .flat_map(|folder| {
            folder
                .entries
                .iter()
                .filter(move |entry| !is_deleted(folder, entry))
        })
        .filter(|entry| !is_deleted(own, entry) && !own.unreadable.contains(&entry.id))
        .collect();
    sources.sort_by_key(|entry| std::cmp::Reverse(entry.activity()));

    let mut chats: BTreeMap<&str, Chat> = BTreeMap::new();
    let mut id_by_cli: BTreeMap<&str, &str> = BTreeMap::new();
    for entry in own.entries.iter().filter(|entry| !is_deleted(own, entry)) {
        let chat = Chat {
            own: Some(entry),
            content: entry,
            archive: entry,
        };
        chats.insert(&entry.id, chat);
        if let Some(cli) = &entry.cli {
            id_by_cli.insert(cli, &entry.id);
        }
    }
    for entry in &sources {
        let known_as = entry.cli.as_deref().and_then(|cli| id_by_cli.get(cli));
        if known_as.is_some_and(|id| *id != entry.id) {
            // The account has this conversation under another id.
            continue;
        }
        let old = chats.get(entry.id.as_str());
        if old.is_some_and(|old| entry.activity() <= old.content.activity()) {
            continue;
        }
        if let Some(cli) = old.and_then(|old| old.content.cli.as_deref()) {
            if id_by_cli.get(cli) == Some(&entry.id.as_str()) {
                id_by_cli.remove(cli);
            }
        }
        if let Some(cli) = &entry.cli {
            id_by_cli.insert(cli, &entry.id);
        }
        let own = old.and_then(|old| old.own);
        let chat = Chat {
            own,
            content: entry,
            archive: own.unwrap_or(entry),
        };
        chats.insert(&entry.id, chat);
    }
    for entry in &sources {
        let known_as = entry.cli.as_deref().and_then(|cli| id_by_cli.get(cli));
        if known_as.is_some_and(|id| *id != entry.id) {
            continue;
        }
        if let Some(chat) = chats.get_mut(entry.id.as_str()) {
            let rank = |entry: &Entry| (entry.known_at(), entry.shows_as_archived());
            if rank(entry) > rank(chat.archive) {
                chat.archive = entry;
            }
        }
    }
    let mut chats: Vec<Chat> = chats.into_values().collect();
    chats.sort_by_key(|chat| std::cmp::Reverse(chat.content.activity()));
    chats
}

/// Asking for the processes takes a moment, so not before each of many files.
/// Claude needs longer than this to start and change a chat.
struct ClosedCheck<'a> {
    is_closed: &'a dyn Fn() -> bool,
    checked_at: Option<Instant>,
}

impl ClosedCheck<'_> {
    const INTERVAL: Duration = Duration::from_millis(250);

    fn run(&mut self, is_final: bool) -> Result<()> {
        let is_recent = self
            .checked_at
            .is_some_and(|at| at.elapsed() < Self::INTERVAL);
        if is_final || !is_recent {
            if !(self.is_closed)() {
                bail!("Claude was started again");
            }
            self.checked_at = Some(Instant::now());
        }
        Ok(())
    }
}

fn ensure_unchanged(path: &Path, hash: Option<&str>) -> Result<()> {
    let now = read_file(path)?.map(|data| sha256_hex(&data));
    if now.as_deref() != hash {
        bail!("Claude's chats were changed meanwhile");
    }
    Ok(())
}

/// Give `target` the chats of the other accounts, or the newer copy of those it
/// has. Claude must be closed. Returns how many entries were written.
///
/// Deleting stays with the account: a chat deleted in one is left in the others,
/// but never brought back. A deleted id that no entry has any more only stands
/// for itself, which is enough for copies, as they keep their id.
pub fn carry_over(
    root: &Path,
    sources: &[Identity],
    target: &Identity,
    is_closed: &dyn Fn() -> bool,
) -> Result<usize> {
    let dir = folder_of(root, target).context("The folder of Claude's chats leads elsewhere")?;
    let own = Folder::read(&dir).context("Could not read this account's chats")?;
    let others: Vec<Folder> = sources
        .iter()
        .filter(|source| *source != target)
        .filter_map(|source| Folder::read(&folder_of(root, source)?).ok())
        .collect();
    let mut aliases = Aliases::new();
    for entry in others
        .iter()
        .chain([&own])
        .flat_map(|folder| &folder.entries)
    {
        if let Some(cli) = &entry.cli {
            let ids = aliases.entry(cli.clone()).or_default();
            ids.insert(entry.id.clone());
        }
    }

    let chats = plan(&own, &others, &aliases);
    let mut closed = ClosedCheck {
        is_closed,
        checked_at: None,
    };
    let changed: Vec<&Chat> = chats.iter().filter(|chat| chat.is_changed()).collect();
    for (written, chat) in changed.iter().enumerate() {
        write_chat(&dir, chat, &aliases, &mut closed)
            .with_context(|| format!("Stopped after {written} of {}", changed.len()))?;
    }
    update_archive_index(&dir, &chats, &mut closed)
        .context("The list of archived chats was not updated")?;
    Ok(changed.len())
}

fn write_chat(dir: &Path, chat: &Chat, aliases: &Aliases, closed: &mut ClosedCheck) -> Result<()> {
    let path = dir.join(format!("{}.json", chat.content.id));
    replace_private_file(&path, &chat.encode()?, Some(chat.modified()), || {
        closed.run(false)?;
        ensure_unchanged(&path, chat.own.map(|own| own.hash.as_str()))?;
        for id in ids_of(chat.content, aliases) {
            let marker = id.replacen("local_", "deleted_", 1);
            if fs::symlink_metadata(dir.join(marker)).is_ok() {
                bail!("Claude's chats were changed meanwhile");
            }
        }
        Ok(())
    })
}

/// Claude loads the chats listed here later. A list this app does not know, or
/// none, is left to Claude. All chats are looked at, not only those written now,
/// as an earlier copy may have stopped before this.
fn update_archive_index(dir: &Path, chats: &[Chat], closed: &mut ClosedCheck) -> Result<()> {
    let path = dir.join(ARCHIVE_INDEX);
    if !fs::symlink_metadata(&path).is_ok_and(|file| file.file_type().is_file()) {
        return Ok(());
    }
    let Some(data) = read_file(&path)? else {
        return Ok(());
    };
    let Ok(mut index) = parse_private::<Map<String, Value>>(&data) else {
        return Ok(());
    };
    let ids = index
        .get("archived")
        .and_then(|ids| serde_json::from_value::<BTreeSet<String>>(ids.clone()).ok());
    let Some(before) = ids.filter(|_| index.get("v") == Some(&json!(1))) else {
        return Ok(());
    };
    let mut ids = before.clone();
    for chat in chats {
        if chat.archive.is_archived() {
            ids.insert(chat.content.id.clone());
        } else {
            ids.remove(&chat.content.id);
        }
    }
    if ids == before {
        return Ok(());
    }
    index.insert("archived".to_string(), json!(ids));
    replace_private_file(&path, &serde_json::to_vec(&index)?, None, || {
        closed.run(true)?;
        ensure_unchanged(&path, Some(&sha256_hex(&data)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const A: &str = "aaaaaaaa-0000-4000-8000-000000000000";
    const B: &str = "bbbbbbbb-0000-4000-8000-000000000000";
    const C: &str = "cccccccc-0000-4000-8000-000000000000";

    fn who(account: &str) -> Identity {
        Identity {
            account: account.to_string(),
            org: "00000000-0000-4000-8000-000000000001".to_string(),
        }
    }

    struct Fixture(PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Fixture {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("claude-chats-{}", uuid::Uuid::new_v4())))
        }

        fn root(&self) -> PathBuf {
            self.0.join("claude-code-sessions")
        }

        fn path(&self, account: &str, file: &str) -> PathBuf {
            let who = who(account);
            self.root().join(who.account).join(who.org).join(file)
        }

        fn put(&self, account: &str, id: &str, cli: &str, activity: i64, more: Value) {
            let mut entry = json!({
                "sessionId": format!("local_{id}"),
                "cliSessionId": cli,
                "lastActivityAt": activity,
                "isArchived": false,
            });
            let more = more.as_object().unwrap().clone();
            entry.as_object_mut().unwrap().extend(more);
            self.write(account, &format!("local_{id}.json"), &entry.to_string());
        }

        fn write(&self, account: &str, file: &str, data: &str) {
            let path = self.path(account, file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }

        fn get(&self, account: &str, id: &str) -> Option<Value> {
            let data = fs::read(self.path(account, &format!("local_{id}.json"))).ok()?;
            serde_json::from_slice(&data).unwrap()
        }

        fn cli(&self, account: &str, id: &str) -> Option<String> {
            Some(self.get(account, id)?["cliSessionId"].as_str()?.to_string())
        }

        fn carry(&self, target: &str) -> Result<usize> {
            let accounts = [A, B, C].map(who);
            carry_over(&self.root(), &accounts, &who(target), &|| true)
        }
    }

    #[test]
    fn missing_chats_come_without_what_belongs_to_the_other_account() {
        let fixture = Fixture::new();
        let entry = json!({
            "title": "Chat", "isStarred": true, "bridgeSessionIds": ["x"],
            "withheldConnectorHosts": ["host"], "interruptedByQuitAt": 5,
        });
        fixture.put(A, "1", "one", 10, entry);
        let worked_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let file = fs::File::options()
            .write(true)
            .open(fixture.path(A, "local_1.json"))
            .unwrap();
        file.set_modified(worked_at).unwrap();

        assert_eq!(fixture.carry(B).unwrap(), 1);
        let copy = json!({
            "sessionId": "local_1", "cliSessionId": "one", "lastActivityAt": 10,
            "isArchived": false, "title": "Chat", "withheldConnectorHosts": ["host"],
        });
        assert_eq!(fixture.get(B, "1").unwrap(), copy);
        let file = fs::metadata(fixture.path(B, "local_1.json")).unwrap();
        assert_eq!(file.modified().unwrap(), worked_at);
        // The one it comes from stays as it is, and there is nothing left to do.
        assert_eq!(fixture.get(A, "1").unwrap()["interruptedByQuitAt"], 5);
        assert_eq!(fixture.carry(B).unwrap(), 0);
        assert_eq!(fixture.carry(A).unwrap(), 0);
    }

    #[test]
    fn copy_worked_on_last_wins_and_keeps_the_accounts_own_settings() {
        let fixture = Fixture::new();
        fixture.put(A, "1", "after-clear", 20, json!({ "isStarred": true }));
        fixture.put(B, "1", "before", 10, json!({ "cloudSessionId": "b" }));
        fixture.put(A, "2", "old", 10, json!({}));
        fixture.put(B, "2", "new", 20, json!({}));
        fixture.put(A, "3", "a", 10, json!({}));
        fixture.put(B, "3", "b", 10, json!({}));

        assert_eq!(fixture.carry(B).unwrap(), 1);
        let chat = fixture.get(B, "1").unwrap();
        assert_eq!(chat["cliSessionId"], "after-clear");
        assert_eq!(chat["cloudSessionId"], "b");
        assert_eq!(chat.get("isStarred"), None);
        assert_eq!(fixture.cli(B, "2").unwrap(), "new");
        assert_eq!(fixture.cli(B, "3").unwrap(), "b");
    }

    #[test]
    fn archiving_follows_without_replacing_newer_work() {
        // Worked on in A at 10, archived in B at 11 in a copy from before that.
        let archived = json!({ "isArchived": true, "archiveSetAtMs": 11 });
        let fixture = Fixture::new();
        fixture.put(A, "1", "after-clear", 10, json!({}));
        fixture.put(B, "1", "before", 5, archived.clone());
        for target in [A, B] {
            assert_eq!(fixture.carry(target).unwrap(), 1);
            let chat = fixture.get(target, "1").unwrap();
            assert_eq!(chat["cliSessionId"], "after-clear");
            assert_eq!(chat["isArchived"], true);
            assert_eq!(chat["archiveSetAtMs"], 11);
        }
        // B learns of a later change also when it had that state before.
        let stamped = Fixture::new();
        stamped.put(B, "1", "one", 10, json!({}));
        stamped.put(C, "1", "one", 10, archived.clone());
        stamped.put(A, "1", "one", 10, json!({ "archiveSetAtMs": 30 }));
        assert_eq!(stamped.carry(B).unwrap(), 1);
        fs::remove_file(stamped.path(A, "local_1.json")).unwrap();
        assert_eq!(stamped.carry(B).unwrap(), 0);
        assert_eq!(stamped.get(B, "1").unwrap()["isArchived"], false);

        // Taken out of the archive later, or worked on after it.
        fixture.put(A, "1", "after-clear", 10, json!({ "archiveSetAtMs": 12 }));
        fixture.carry(B).unwrap();
        assert_eq!(fixture.get(B, "1").unwrap()["isArchived"], false);
        fixture.put(A, "2", "two", 5, archived);
        fixture.put(B, "2", "two", 12, json!({}));
        fixture.carry(A).unwrap();
        let chat = fixture.get(A, "2").unwrap();
        assert_eq!(chat["isArchived"], false);
        assert_eq!(chat.get("archiveSetAtMs"), None);
    }

    #[test]
    fn deleted_chats_do_not_come_back_and_stay_in_the_other_accounts() {
        let fixture = Fixture::new();
        for id in ["1", "2", "3"] {
            fixture.put(A, id, id, 10, json!({}));
        }
        fixture.write(B, "deleted_1", "20");
        // The same conversation, deleted in B under its other id.
        fixture.put(C, "alias", "2", 5, json!({}));
        fixture.write(B, "deleted_alias", "20");
        // Deleted where it comes from.
        fixture.write(A, "deleted_3", "20");
        assert_eq!(fixture.carry(B).unwrap(), 0);
        // What B deleted still goes from A to C.
        fixture.carry(C).unwrap();
        assert!(fixture.get(C, "1").is_some());
        assert!(fixture.get(C, "3").is_none());
        assert!(fixture.get(A, "1").is_some());
    }

    #[test]
    fn conversation_with_two_ids_comes_once_and_from_the_newest_copy() {
        for (old, new) in [(A, C), (C, A)] {
            let fixture = Fixture::new();
            fixture.put(old, "old", "same", 10, json!({}));
            fixture.put(new, "new", "same", 20, json!({}));
            fixture.carry(B).unwrap();
            assert!(fixture.get(B, "new").is_some());
            assert!(fixture.get(B, "old").is_none());

            // An account that has it under one id keeps that one.
            assert_eq!(fixture.carry(old).unwrap(), 0);
            // Also when another chat moves to the same conversation.
            fixture.put(old, "moved", "other", 10, json!({}));
            fixture.put(new, "moved", "same", 30, json!({}));
            fixture.carry(old).unwrap();
            assert_eq!(fixture.cli(old, "moved").unwrap(), "other");
            // Nor does the other conversation archive this one.
            let archived = json!({ "isArchived": true, "archiveSetAtMs": 40 });
            fixture.put(new, "moved", "same", 30, archived);
            assert_eq!(fixture.carry(old).unwrap(), 0);
            assert_eq!(fixture.get(old, "moved").unwrap()["isArchived"], false);
        }
    }

    #[test]
    fn it_stops_when_claude_starts_or_changes_a_chat() {
        let accounts = [A, B].map(who);
        let fixture = Fixture::new();
        for (id, activity) in [("1", 30), ("2", 20)] {
            fixture.put(A, id, id, activity, json!({}));
        }
        let error = carry_over(&fixture.root(), &accounts, &who(B), &|| false).unwrap_err();
        assert!(format!("{error:#}").contains("Stopped after 0 of 2"));
        assert!(fixture.get(B, "1").is_none());

        // Right before the first file is put in place, so within the pause of
        // the process check for the second one.
        let calls = Cell::new(0);
        let claude_writes = |file: &str, data: &str| {
            if calls.replace(calls.get() + 1) == 0 {
                fixture.write(B, file, data);
            }
            true
        };
        let start = |file: &str, data: &str| {
            calls.set(0);
            let is_closed = || claude_writes(file, data);
            carry_over(&fixture.root(), &accounts, &who(B), &is_closed).unwrap_err()
        };
        let error = start("local_2.json", "{\"mine\":1}");
        assert!(format!("{error:#}").contains("Stopped after 1 of 2"));
        assert!(fixture.get(B, "1").is_some());
        assert_eq!(fixture.get(B, "2").unwrap(), json!({ "mine": 1 }));

        fs::remove_file(fixture.path(B, "local_2.json")).unwrap();
        start("deleted_2", "40");
        assert!(fixture.get(B, "2").is_none());
        let files = fs::read_dir(fixture.path(B, "")).unwrap();
        let left: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }

    #[test]
    fn odd_entries_are_left_alone_and_never_quoted() {
        let fixture = Fixture::new();
        fixture.put(A, "1", "one", 10, json!({}));
        fixture.put(A, "2", "two", 10, json!({}));
        fixture.write(A, "local_3.json", "[\"secret title\"]");
        fixture.put(A, "4", "four", 10, json!({ "sessionId": "local_other" }));
        fixture.write(B, "local_1.json", "secret title");
        assert_eq!(fixture.carry(B).unwrap(), 1);
        let mine = fs::read_to_string(fixture.path(B, "local_1.json")).unwrap();
        assert_eq!(mine, "secret title");
        assert!(fixture.get(B, "2").is_some());
        assert!(fixture.get(B, "3").is_none() && fixture.get(B, "4").is_none());

        // A time in another form says nothing about which copy is the newest.
        let odd_times = [
            json!({ "lastActivityAt": "200" }),
            json!({ "lastActivityAt": null }),
            json!({ "lastActivityAt": 1e300 }),
            json!({ "archiveSetAtMs": "200" }),
            json!({ "isArchived": "yes" }),
        ];
        for odd in odd_times {
            fixture.put(A, "5", "old", 100, json!({}));
            fixture.put(B, "5", "after-clear", 50, odd);
            let before = fs::read(fixture.path(B, "local_5.json")).unwrap();
            assert_eq!(fixture.carry(B).unwrap(), 0);
            let after = fs::read(fixture.path(B, "local_5.json")).unwrap();
            assert_eq!(after, before);
        }

        let nobody = Identity {
            account: "../a".to_string(),
            org: who(A).org,
        };
        assert!(carry_over(&fixture.root(), &[who(A)], &nobody, &|| true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn folders_that_lead_elsewhere_are_not_used() {
        use std::os::unix::fs::symlink;
        let elsewhere = Fixture::new();
        elsewhere.put(A, "1", "one", 10, json!({}));

        let fixture = Fixture::new();
        fixture.put(B, "2", "two", 10, json!({}));
        symlink(elsewhere.root().join(A), fixture.root().join(A)).unwrap();
        assert_eq!(fixture.carry(B).unwrap(), 0);
        assert!(fixture.carry(A).is_err());

        // The same for an entry, on either side.
        let entries = Fixture::new();
        for (from, to) in [(A, "1"), (B, "2")] {
            entries.put(from, to, to, 10, json!({}));
        }
        entries.put(A, "2", "newer", 20, json!({}));
        // Entries that would be taken, were they not links.
        elsewhere.put(A, "2", "two", 10, json!({}));
        let outside = elsewhere.path(A, "local_2.json");
        let content = fs::read(&outside).unwrap();
        for (account, id) in [(A, "1"), (B, "2")] {
            let file = format!("local_{id}.json");
            let path = entries.path(account, &file);
            fs::remove_file(&path).unwrap();
            symlink(elsewhere.path(A, &file), &path).unwrap();
            assert!(read_file(&path).is_err());
        }
        assert_eq!(entries.carry(B).unwrap(), 0);
        assert!(fs::symlink_metadata(entries.path(B, "local_2.json"))
            .unwrap()
            .is_symlink());
        assert_eq!(fs::read(&outside).unwrap(), content);

        let linked = Fixture::new();
        fs::create_dir_all(&linked.0).unwrap();
        symlink(elsewhere.root(), linked.root()).unwrap();
        assert!(linked.carry(B).is_err());
    }

    #[test]
    fn list_of_archived_chats_follows_when_its_form_is_known() {
        let fixture = Fixture::new();
        let archived = json!({ "isArchived": true, "archiveSetAtMs": 20 });
        fixture.put(A, "1", "one", 10, archived);
        fixture.put(A, "2", "two", 20, json!({}));
        fixture.put(B, "2", "two", 10, json!({ "isArchived": true }));
        fixture.write(
            B,
            ARCHIVE_INDEX,
            r#"{"v":1,"archived":["local_2","local_9"]}"#,
        );
        fixture.carry(B).unwrap();
        let index = || fs::read(fixture.path(B, ARCHIVE_INDEX)).unwrap();
        let expected = json!({ "v": 1, "archived": ["local_1", "local_9"] });
        assert_eq!(serde_json::from_slice::<Value>(&index()).unwrap(), expected);

        // Also for a chat that came before, when a copy stopped before the list.
        fixture.write(B, ARCHIVE_INDEX, r#"{"v":1,"archived":["local_9"]}"#);
        assert_eq!(fixture.carry(B).unwrap(), 0);
        assert_eq!(serde_json::from_slice::<Value>(&index()).unwrap(), expected);

        let unknown = r#"{"v":2,"archived":[]}"#;
        fixture.write(B, ARCHIVE_INDEX, unknown);
        fixture.put(A, "3", "three", 10, json!({ "isArchived": true }));
        fixture.carry(B).unwrap();
        assert_eq!(index(), unknown.as_bytes());
    }
}
