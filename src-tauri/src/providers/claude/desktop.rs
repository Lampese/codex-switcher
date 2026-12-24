//! Claude Desktop's sign-in: saving, swapping and reading it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use base64::Engine;
use chrono::Utc;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::Identity;
use crate::providers::storage::{parse_private, write_private_file};

/// The `config.json` entries that belong to the signed-in account. Everything
/// else in it is app state shared by all accounts.
const AUTH_KEYS: [&str; 4] = [
    "oauth:tokenCache",
    "oauth:tokenCacheV2",
    "lastKnownAccountUuid",
    "lastActiveOrgUuid",
];
const COOKIE_FILES: [&str; 4] = ["Cookies", "Cookies-journal", "Cookies-wal", "Cookies-shm"];
const KEPT_BACKUPS: usize = 10;
/// Ends an interrupted swap that cannot be undone, see `recover_interrupted_swap`.
const SIGN_IN_AGAIN: &str =
    "Sign out in Claude Desktop, leave this app open for a minute, then sign in there again";

/// Part of an error that is gone once Claude is closed.
pub const QUIT_CLAUDE: &str = "Quit Claude";
/// The app and the tray offer to close Claude on this error.
pub const RUNNING: &str = "Cannot switch accounts while Claude Desktop is running";

const STARTED_AGAIN: &str = "Claude was started again or saved its settings during the switch, so nothing was changed. Try again";

/// A file and what it holds. `None` means that it does not exist.
type FileState = (PathBuf, Option<Vec<u8>>);

pub struct Desktop {
    dir: PathBuf,
}

pub struct DesktopToken {
    pub identity: Identity,
    pub token: String,
    /// Milliseconds since 1970.
    pub expires_at: i64,
    pub plan: Option<String>,
}

/// An account and the folder its sign-in is saved in.
pub type SavedAt<'a> = (&'a Identity, &'a Path);

/// Left on disk while the files are being swapped, so that a crash in the
/// middle is noticed on the next look.
#[derive(Serialize, Deserialize)]
struct SwapMarker {
    /// Holds the files as they were right before the first write.
    start: PathBuf,
    /// Hashes of those files, so that a damaged backup is never put back.
    before: BTreeMap<PathBuf, Option<String>>,
    /// Hashes of what the swap writes.
    written: BTreeMap<PathBuf, Option<String>>,
    /// Hash of `config.json` while the cookies are being replaced.
    signed_out: String,
}

impl SwapMarker {
    /// Whether every file holds what the swap writes.
    fn is_complete(&self) -> bool {
        self.written.iter().all(|(path, hash)| {
            read_optional(path).is_ok_and(|now| now.as_deref().map(sha256_hex) == *hash)
        })
    }

    /// Whether every file holds what it did in `start` or what the swap writes.
    fn owns(&self, start: &[FileState]) -> bool {
        start.iter().all(|(path, before)| {
            read_optional(path).is_ok_and(|now| {
                let hash = now.as_deref().map(sha256_hex);
                now == *before
                    || self.written.get(path) == Some(&hash)
                    || path.ends_with("config.json") && hash.as_ref() == Some(&self.signed_out)
            })
        })
    }
}

impl Desktop {
    #[cfg(test)]
    pub fn at(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// Claude Desktop's data folder, or `None` when it was never used here.
    pub fn locate() -> Option<Self> {
        let desktop = Self { dir: data_dir()? };
        desktop.config_path().exists().then_some(desktop)
    }

    /// The entries of the Code tab's chats, see `chats`.
    pub fn sessions_dir(&self) -> PathBuf {
        self.dir.join("claude-code-sessions")
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    fn journal_path(&self) -> PathBuf {
        self.dir.join("config.json.journal")
    }

    /// Windows keeps the cookies in `Network/`, macOS in the data folder itself.
    fn cookie_dir(&self) -> PathBuf {
        let network = self.dir.join("Network");
        if network.exists() {
            network
        } else {
            self.dir.clone()
        }
    }

    pub fn cookies_path(&self) -> PathBuf {
        self.cookie_dir().join(COOKIE_FILES[0])
    }

    /// Who Claude is signed in as, or `None` when signed out. It is an error
    /// when there is a sign-in, but not for certain whose it is.
    pub fn identity(&self) -> Result<Option<Identity>> {
        identity_of(&read_object(&self.config_path())?)
    }

    pub fn tokens(&self) -> Result<Vec<DesktopToken>> {
        tokens_of(&read_object(&self.config_path())?)
    }

    /// Swap the sign-in for the one saved in `target`, or clear it when `target`
    /// is `None`. The current one, which must be `current`, is saved first. On
    /// an error the files are as they were, unless the error says otherwise.
    pub fn swap_sign_in(
        &self,
        root: &Path,
        current: Option<SavedAt>,
        target: Option<SavedAt>,
        is_closed: &dyn Fn() -> bool,
    ) -> Result<()> {
        let saved = target
            .map(|(identity, dir)| {
                let saved = read_profile_of(identity, dir)?;
                if !cookies_belong_to(&saved.cookie_files(), identity, dir).unwrap_or(false) {
                    bail!("The saved Claude Desktop sign-in of this account is damaged or mixed up with another one, so nothing was switched. Sign in to this account once in Claude Desktop");
                }
                Ok(saved)
            })
            .transpose()?;
        self.check_sign_in_keys()?;
        ensure_closed(is_closed)?;
        if has_interrupted_swap(root) {
            bail!("An earlier switch of Claude Desktop was interrupted and is not resolved yet");
        }
        let backup_dir = new_backup_dir(root);
        copy_files(&self.snapshot()?, &backup_dir)?;
        self.settle_journal(is_closed)?;
        // Claude may add an entry, or even change the account, as it quits.
        self.check_sign_in_keys()?;
        // From here on only this snapshot counts, and it is saved as it is.
        let before = self.snapshot()?;
        let config = self.config_in(&before)?;
        if identity_of(&config)?.as_ref() != current.map(|(identity, _)| identity) {
            bail!("Claude Desktop changed its account as it quit, so no account was switched. Try again");
        }
        if let Some((identity, dir)) = current {
            // Claude saves the cookies of a new sign-in up to 30 seconds after
            // its tokens, and not at all when it quits before.
            if !cookies_belong_to(&before, identity, dir)
                .context("Could not check Claude's cookies")?
            {
                bail!("Claude Desktop has not saved this sign-in completely, so nothing was switched. Open Claude, check that the right account is signed in, wait half a minute and try again");
            }
            self.save_profile(&before, identity, dir, is_closed)?;
        }

        let changes = self.plan(saved.as_ref())?;
        let marker = SwapMarker {
            start: backup_dir.join("start"),
            before: hashes(&before),
            written: hashes(&changes),
            signed_out: sha256_hex(&self.signed_out_config(&before)?),
        };
        copy_files(&before, &marker.start)?;
        prune_backups(root, &backup_dir);
        write_private_file(&marker_path(root), &serde_json::to_vec_pretty(&marker)?)?;

        // Right before the first write: Claude must still be closed, and
        // nobody may have changed its files since they were read.
        if !is_closed() || !same_files(&before) {
            remove_if_present(&marker_path(root))?;
            bail!(STARTED_AGAIN);
        }
        let written = self.write_sign_in(&changes).and_then(|()| {
            if same_files(&changes) {
                Ok(())
            } else {
                bail!("Claude's sign-in files do not hold what was written")
            }
        });
        if let Err(error) = written {
            self.undo_swap(root, &marker, &before, is_closed)
                .with_context(|| format!("The switch failed ({error:#})"))?;
            return Err(error.context("The switch failed and Claude's files were put back"));
        }
        remove_if_present(&marker_path(root))
    }

    /// Put the files back after a swap that was cut off, for example by a crash.
    /// It is an error while that is not possible.
    pub fn recover_interrupted_swap(
        &self,
        root: &Path,
        is_closed: &dyn Fn() -> bool,
    ) -> Result<()> {
        let Some(raw) = read_optional(&marker_path(root))? else {
            return Ok(());
        };
        let marker: SwapMarker = serde_json::from_slice(&raw).with_context(|| {
            format!(
                "Unreadable Claude switch marker in {}",
                marker_path(root).display()
            )
        })?;
        if marker.is_complete() {
            return remove_if_present(&marker_path(root));
        }
        let mut start = Vec::new();
        for path in self.sign_in_files() {
            let name = path.file_name().context("Unnamed Claude file")?;
            let data = read_optional(&marker.start.join(name))?;
            start.push((path, data));
        }
        let is_backup_intact = hashes(&start) == marker.before;
        let can_undo = is_backup_intact && marker.owns(&start);
        // Only signing out clears up a mixed sign-in. A new account in
        // `config.json` does not: its cookies are saved up to 30 seconds later.
        if !can_undo && matches!(self.identity(), Ok(None)) {
            return remove_if_present(&marker_path(root));
        }
        if !is_backup_intact {
            bail!(
                "A switch of Claude Desktop was interrupted, and the files to undo it with in {} are damaged, so nothing was changed. {SIGN_IN_AGAIN}",
                marker.start.display()
            );
        }
        self.undo_swap(root, &marker, &start, is_closed)?;
        println!("[Claude] Undid a switch that was interrupted");
        Ok(())
    }

    fn sign_in_files(&self) -> Vec<PathBuf> {
        let cookies = self.cookie_dir();
        COOKIE_FILES
            .iter()
            .map(|name| cookies.join(name))
            .chain([self.journal_path(), self.config_path()])
            .collect()
    }

    fn snapshot(&self) -> Result<Vec<FileState>> {
        self.sign_in_files()
            .into_iter()
            .map(|path| {
                let data = read_optional(&path)?;
                Ok((path, data))
            })
            .collect()
    }

    /// What each file holds after the swap. `config.json` comes last.
    fn plan(&self, saved: Option<&Profile>) -> Result<Vec<FileState>> {
        let mut config = read_object(&self.config_path())?;
        for key in AUTH_KEYS {
            match saved.and_then(|profile| profile.config.get(key)) {
                Some(value) => config.insert(key.to_string(), value.clone()),
                None => config.remove(key),
            };
        }
        let cookies = self.cookie_dir();
        let mut files: Vec<FileState> = COOKIE_FILES
            .iter()
            .map(|name| {
                let data = saved.and_then(|profile| profile.cookies.get(*name).cloned());
                (cookies.join(name), data)
            })
            .collect();
        files.push((self.config_path(), Some(encode_object(&config)?)));
        Ok(files)
    }

    /// `config.json` of `files` without a sign-in.
    fn signed_out_config(&self, files: &[FileState]) -> Result<Vec<u8>> {
        let mut config = self.config_in(files)?;
        config.retain(|key, _| !AUTH_KEYS.contains(&key.as_str()));
        encode_object(&config)
    }

    /// Claude is signed out before its cookies change and signed in after it.
    /// Started in between, for example after a crash, it never finds the tokens
    /// of one account next to the cookies of another.
    fn write_sign_in(&self, files: &[FileState]) -> Result<()> {
        write_files(&self.in_write_order(files)?)
    }

    fn in_write_order(&self, files: &[FileState]) -> Result<Vec<FileState>> {
        let mut order = vec![(self.config_path(), Some(self.signed_out_config(files)?))];
        order.extend_from_slice(files);
        Ok(order)
    }

    /// Put `start` back over what the swap wrote. A file that holds neither was
    /// changed by Claude since, and then everything stays as it is.
    fn undo_swap(
        &self,
        root: &Path,
        marker: &SwapMarker,
        start: &[FileState],
        is_closed: &dyn Fn() -> bool,
    ) -> Result<()> {
        // Asked first: the files are looked at last before they are written.
        let is_closed = is_closed();
        if !marker.owns(start) {
            bail!(
                "A switch of Claude Desktop was interrupted and Claude changed its files since, so they were left alone. {SIGN_IN_AGAIN}. The files from before are in {}",
                marker.start.display()
            );
        }
        // Undoing a swap must not depend on files that never changed.
        if !same_files(start) {
            if !is_closed {
                bail!("A switch of Claude Desktop was interrupted. {QUIT_CLAUDE} so that it can be undone");
            }
            self.write_sign_in(start)
                .and_then(|()| {
                    if same_files(start) {
                        Ok(())
                    } else {
                        bail!("they do not hold what was written")
                    }
                })
                .with_context(|| {
                    format!(
                        "Claude's files could not be put back. Keep Claude closed and restore them from {}",
                        marker.start.display()
                    )
                })?;
        }
        remove_if_present(&marker_path(root))
    }

    fn config_in(&self, files: &[FileState]) -> Result<Map<String, Value>> {
        let path = self.config_path();
        let data = files.iter().find(|(file, _)| *file == path);
        let data = data.and_then(|(_, data)| data.as_deref());
        parse_object(data.context("Claude Desktop's settings are gone")?)
    }

    /// Save the sign-in in `files` to `dir`. The folder is replaced as a whole,
    /// so it never mixes the cookies of one moment with the tokens of another.
    fn save_profile(
        &self,
        files: &[FileState],
        identity: &Identity,
        dir: &Path,
        is_closed: &dyn Fn() -> bool,
    ) -> Result<()> {
        let config = self.config_in(files)?;
        let saved: Map<String, Value> = AUTH_KEYS
            .iter()
            .filter_map(|key| Some((key.to_string(), config.get(*key)?.clone())))
            .collect();
        let new = dir.with_extension("new");
        let old = dir.with_extension("old");
        remove_dir_if_present(&new)?;
        write_private_file(&new.join("config.json"), &encode_object(&saved)?)?;
        let cookies: Vec<FileState> = files
            .iter()
            .filter(|(path, _)| COOKIE_FILES.iter().any(|name| path.ends_with(name)))
            .cloned()
            .collect();
        copy_files(&cookies, &new)?;
        read_profile_of(identity, &new).context("Could not save the current Claude sign-in")?;
        if !is_closed() || !same_files(files) {
            remove_dir_if_present(&new)?;
            bail!(STARTED_AGAIN);
        }
        if dir.exists() {
            remove_dir_if_present(&old)?;
            fs::rename(dir, &old)?;
        }
        fs::rename(&new, dir)?;
        remove_dir_if_present(&old)
    }

    /// Stop when Claude keeps a token cache this app does not know, as a Claude
    /// update might add. Swapping only the known ones would leave Claude half
    /// on one account and half on the other.
    fn check_sign_in_keys(&self) -> Result<()> {
        let mut keys: Vec<String> = read_object(&self.config_path())?.keys().cloned().collect();
        if let Some(journal) = read_optional(&self.journal_path())? {
            if let Some(newline) = journal.iter().position(|byte| *byte == b'\n') {
                if let Ok(saved) = parse_object(&journal[newline + 1..]) {
                    keys.extend(saved.keys().cloned());
                }
            }
        }
        match keys
            .iter()
            .find(|key| key.starts_with("oauth:tokenCache") && !AUTH_KEYS.contains(&key.as_str()))
        {
            Some(key) => bail!("Claude keeps its sign-in in a way this version does not know ({key}), so nothing was changed. Update Codex Switcher"),
            None => Ok(()),
        }
    }

    /// Do with a leftover `config.json.journal` what Claude does on its next
    /// start. Claude saves a settings change there first, headed by the
    /// SHA-256 of the data and of the `config.json` it was written over. A
    /// fitting journal is applied, so the switch builds on Claude's last save;
    /// any other one is dropped, or it could fit again after the switch.
    fn settle_journal(&self, is_closed: &dyn Fn() -> bool) -> Result<()> {
        let Some(journal) = read_optional(&self.journal_path())? else {
            return Ok(());
        };
        let config = read_optional(&self.config_path())?;
        let mut apply = None;
        // Without a whole first line the journal is torn, and Claude drops it.
        if let Some(newline) = journal.iter().position(|byte| *byte == b'\n') {
            let head = String::from_utf8_lossy(&journal[..newline]).into_owned();
            let fields: Vec<&str> = head.split(' ').collect();
            let known = fields.len() >= 2
                && is_digest(fields[0])
                && fields[1..]
                    .iter()
                    .all(|field| matches!(*field, "-" | ".") || is_digest(field));
            if !known {
                bail!("Claude's settings journal is in a form this version does not know, so nothing was changed. Open and quit Claude once, then try again");
            }
            let data = &journal[newline + 1..];
            let current = config.as_deref().map_or("-".to_string(), sha256_hex);
            if fields[0] == sha256_hex(data)
                && parse_object(data).is_ok()
                && fields[1..].contains(&current.as_str())
            {
                apply = Some(data.to_vec());
            }
        }
        ensure_closed(is_closed)?;
        if !same_files(&[
            (self.journal_path(), Some(journal.clone())),
            (self.config_path(), config),
        ]) {
            bail!("Claude saved its settings during the switch, so nothing was changed. Try again");
        }
        if let Some(data) = apply {
            write_private_file(&self.config_path(), &data)?;
        }
        remove_if_present(&self.journal_path())
    }
}

pub fn has_interrupted_swap(root: &Path) -> bool {
    marker_path(root).exists()
}

fn hashes(files: &[FileState]) -> BTreeMap<PathBuf, Option<String>> {
    files
        .iter()
        .map(|(path, data)| (path.clone(), data.as_deref().map(sha256_hex)))
        .collect()
}

fn new_backup_dir(root: &Path) -> PathBuf {
    root.join("claude_desktop_backups")
        .join(Utc::now().format("%Y%m%d-%H%M%S%.3f").to_string())
}

fn copy_files(files: &[FileState], dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    for (path, data) in files {
        if let (Some(name), Some(data)) = (path.file_name(), data) {
            write_private_file(&dir.join(name), data)
                .context("Could not back up Claude's sign-in")?;
        }
    }
    Ok(())
}

/// A saved sign-in, complete enough to be put back.
struct Profile {
    config: Map<String, Value>,
    cookies: BTreeMap<String, Vec<u8>>,
}

impl Profile {
    fn cookie_files(&self) -> Vec<FileState> {
        self.cookies
            .iter()
            .map(|(name, data)| (PathBuf::from(name), Some(data.clone())))
            .collect()
    }
}

fn read_profile(dir: &Path) -> Result<Profile> {
    // A save that was cut off between its two renames.
    let old = dir.with_extension("old");
    if !dir.exists() && old.exists() {
        fs::rename(&old, dir)?;
    }
    const MISSING: &str = "This account has no complete saved Claude Desktop sign-in. Sign in to it once in Claude Desktop, and it is saved when you switch away";
    let config = read_object(&dir.join("config.json")).context(MISSING)?;
    let mut cookies = BTreeMap::new();
    for name in COOKIE_FILES {
        if let Some(data) = read_optional(&dir.join(name))? {
            cookies.insert(name.to_string(), data);
        }
    }
    let has_cookies = cookies
        .get(COOKIE_FILES[0])
        .is_some_and(|data| !data.is_empty());
    if identity_of(&config)?.is_none() || !has_cookies {
        bail!(MISSING);
    }
    Ok(Profile { config, cookies })
}

fn read_profile_of(identity: &Identity, dir: &Path) -> Result<Profile> {
    let profile = read_profile(dir)?;
    if identity_of(&profile.config)?.as_ref() != Some(identity) {
        bail!("The saved Claude Desktop sign-in belongs to another account. Sign in to this account once in Claude Desktop");
    }
    Ok(profile)
}

pub fn has_saved_profile(identity: &Identity, dir: &Path) -> bool {
    read_profile_of(identity, dir).is_ok()
}

pub fn profile_tokens(dir: &Path) -> Result<Vec<DesktopToken>> {
    tokens_of(&read_profile(dir)?.config)
}

/// Who is signed in. Signing out empties Claude's token caches but leaves the
/// last account's id behind, so signed out means that no token is left. The
/// organization Claude shows counts only when there is a token for it, and
/// without that note only a single organization is certain.
fn identity_of(config: &Map<String, Value>) -> Result<Option<Identity>> {
    let cache = token_cache(config, "oauth:tokenCacheV2")?;
    if cache.is_empty() && token_cache(config, "oauth:tokenCache")?.is_empty() {
        return Ok(None);
    }
    let account = config
        .get("lastKnownAccountUuid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .context("Claude Desktop does not say which account it is signed in to. Open Claude once, then try again")?;
    let orgs: BTreeSet<&str> = token_entries(&cache, account)
        .map(|(org, _, _)| org)
        .collect();
    let org = match config.get("lastActiveOrgUuid").and_then(Value::as_str) {
        Some(active) if orgs.contains(active) => Some(active),
        // An organization without Claude Code may only get a token of the older kind.
        Some(active) => token_entries(&token_cache(config, "oauth:tokenCache")?, account)
            .any(|(org, _, _)| org == active)
            .then_some(active),
        None if orgs.len() == 1 => orgs.first().copied(),
        None => None,
    };
    let org = org.context("Claude Desktop does not say for certain which organization it is signed in to. Open Claude once, then try again")?;
    Ok(Some(Identity {
        account: account.to_string(),
        org: org.to_string(),
    }))
}

/// The tokens Claude keeps under `key`; none when it is not there.
fn token_cache(config: &Map<String, Value>, key: &str) -> Result<Map<String, Value>> {
    const UNKNOWN: &str = "Unknown Claude Desktop token format";
    let encoded = match config.get(key) {
        None | Some(Value::Null) => return Ok(Map::new()),
        Some(value) => value.as_str().context(UNKNOWN)?,
    };
    if encoded.is_empty() {
        return Ok(Map::new());
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .context(UNKNOWN)?;
    parse_private(&read_secret(&data)?).context(UNKNOWN)
}

fn read_secret(data: &[u8]) -> Result<Vec<u8>> {
    // Tests store their secrets in the clear.
    #[cfg(test)]
    if !data.starts_with(b"v10") {
        return Ok(data.to_vec());
    }
    decrypt(data)
}

/// What the cookies tell about the sign-in on claude.ai.
struct WebSession {
    org: Option<String>,
    keys: BTreeSet<Vec<u8>>,
}

/// Whether the cookies in `files` can be this account's. They name only the
/// organization, so within one organization the session is compared with the
/// ones saved for the other accounts next to `dir`.
fn cookies_belong_to(files: &[FileState], identity: &Identity, dir: &Path) -> Result<bool> {
    let scratch = dir.with_extension("check");
    let session = web_session(files, &scratch)?;
    if session.org.as_ref() != Some(&identity.org) || session.keys.is_empty() {
        return Ok(false);
    }
    let profiles = match fs::read_dir(dir.parent().context("Unnamed profile folder")?) {
        Ok(profiles) => profiles,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error).context("Could not read the saved Claude sign-ins"),
    };
    for profile in profiles {
        let other = profile?.path();
        if !other.is_dir() || other.file_stem() == dir.file_stem() {
            continue;
        }
        // One user keeps the session when changing between organizations.
        let owner = read_object(&other.join("config.json")).ok();
        let owner = owner
            .as_ref()
            .and_then(|config| config.get("lastKnownAccountUuid"));
        if owner.and_then(Value::as_str) == Some(&identity.account) {
            continue;
        }
        let files: Result<Vec<FileState>> = COOKIE_FILES
            .iter()
            .map(|name| other.join(name))
            .map(|path| Ok((path.clone(), read_optional(&path)?)))
            .collect();
        // One damaged profile must not block every switch.
        let Ok(saved) = files.and_then(|files| web_session(&files, &scratch)) else {
            continue;
        };
        if !saved.keys.is_disjoint(&session.keys) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Read from a copy in `scratch`: SQLite may have to finish a cut-off write
/// first, and Claude's own files stay as they are.
fn web_session(files: &[FileState], scratch: &Path) -> Result<WebSession> {
    remove_dir_if_present(scratch)?;
    let session = copy_files(files, scratch).and_then(|()| query_web_session(scratch));
    remove_dir_if_present(scratch)?;
    session
}

fn query_web_session(dir: &Path) -> Result<WebSession> {
    let db = Connection::open(dir.join(COOKIE_FILES[0]))?;
    let state: String = db.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if state != "ok" {
        bail!("Damaged cookies");
    }
    let mut query = db.prepare(
        "SELECT host_key, name, encrypted_value FROM cookies
         WHERE host_key IN ('claude.ai', '.claude.ai')
         AND name IN ('lastActiveOrg', 'sessionKey', 'sessionKeyV3')",
    )?;
    let mut rows = query.query([])?;
    let mut session = WebSession {
        org: None,
        keys: BTreeSet::new(),
    };
    while let Some(row) = rows.next()? {
        let host: String = row.get(0)?;
        let name: String = row.get(1)?;
        let mut value = read_secret(&row.get::<_, Vec<u8>>(2)?)?;
        // Newer versions put a hash of the host in front.
        if value.starts_with(&Sha256::digest(host.as_bytes())) {
            value.drain(..32);
        }
        if value.is_empty() {
            continue;
        }
        if name == "lastActiveOrg" {
            session.org = Some(String::from_utf8(value)?);
        } else {
            session.keys.insert(value);
        }
    }
    Ok(session)
}

/// Organization, scopes and entry of the account's tokens. Keys look like
/// `acct:<account>|<client>:<org>:<audience>:<scopes>`.
fn token_entries<'a>(
    cache: &'a Map<String, Value>,
    account: &str,
) -> impl Iterator<Item = (&'a str, &'a str, &'a Value)> {
    let prefix = format!("acct:{account}|");
    cache.iter().filter_map(move |(key, entry)| {
        let mut parts = key.strip_prefix(&prefix)?.splitn(3, ':');
        let (_client, org, rest) = (parts.next()?, parts.next()?, parts.next()?);
        (!org.is_empty()).then_some((org, rest, entry))
    })
}

/// Only tokens that may both send a message and read the quota are of use here.
fn tokens_of(config: &Map<String, Value>) -> Result<Vec<DesktopToken>> {
    let identity = identity_of(config)?.context("Claude Desktop is signed out")?;
    let cache = token_cache(config, "oauth:tokenCacheV2")?;
    let tokens = token_entries(&cache, &identity.account).filter_map(|(org, scopes, entry)| {
        let has_scope = |scope: &str| {
            scopes
                .split_whitespace()
                .any(|part| part == scope || part.ends_with(&format!(":{scope}")))
        };
        if org != identity.org || !has_scope("user:inference") || !has_scope("user:profile") {
            return None;
        }
        Some(DesktopToken {
            identity: identity.clone(),
            token: entry.get("token")?.as_str()?.to_string(),
            expires_at: entry.get("expiresAt")?.as_i64()?,
            plan: super::extract_plan(Some(entry)),
        })
    });
    Ok(tokens.collect())
}

fn ensure_closed(is_closed: &dyn Fn() -> bool) -> Result<()> {
    if !is_closed() {
        bail!(RUNNING);
    }
    Ok(())
}

fn marker_path(root: &Path) -> PathBuf {
    root.join("claude_desktop_switch.json")
}

fn write_files(files: &[FileState]) -> Result<()> {
    for (path, data) in files {
        if read_optional(path).is_ok_and(|now| now == *data) {
            continue;
        }
        match data {
            Some(data) => write_private_file(path, data),
            None => remove_if_present(path),
        }
        .with_context(|| format!("Could not update {}", path.display()))?;
    }
    Ok(())
}

fn same_files(files: &[FileState]) -> bool {
    files
        .iter()
        .all(|(path, data)| read_optional(path).is_ok_and(|now| now == *data))
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Could not read {}", path.display())),
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("Could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn remove_dir_if_present(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("Could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Forget the saved sign-in of a removed account.
pub fn remove_profile(dir: &Path) -> Result<()> {
    remove_dir_if_present(dir)?;
    remove_dir_if_present(&dir.with_extension("old"))?;
    remove_dir_if_present(&dir.with_extension("check"))?;
    remove_dir_if_present(&dir.with_extension("new"))
}

/// `current` stays whatever the clock says.
fn prune_backups(root: &Path, current: &Path) {
    let Ok(entries) = fs::read_dir(root.join("claude_desktop_backups")) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    dirs.sort();
    for dir in dirs.iter().rev().skip(KEPT_BACKUPS) {
        if dir != current {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn read_object(path: &Path) -> Result<Map<String, Value>> {
    let data = fs::read(path).with_context(|| format!("Could not read {}", path.display()))?;
    parse_object(&data).with_context(|| format!("Could not parse {}", path.display()))
}

fn parse_object(data: &[u8]) -> Result<Map<String, Value>> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    parse_private(data)
}

/// Tab indented, the way Claude writes it.
fn encode_object(object: &Map<String, Value>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
    object.serialize(&mut serde_json::Serializer::with_formatter(
        &mut out, formatter,
    ))?;
    Ok(out)
}

fn sha256_hex(data: &[u8]) -> String {
    super::sha256_hex(data)
}

fn is_digest(field: &str) -> bool {
    field.len() == Sha256::output_size() * 2 && field.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(target_os = "macos")]
fn data_dir() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join("Library/Application Support/Claude"))
}

/// The Store version keeps its data inside its package folder, so the folder
/// Claude used last wins.
#[cfg(target_os = "windows")]
fn data_dir() -> Option<PathBuf> {
    let subfolders = |parent: PathBuf| -> Vec<PathBuf> {
        fs::read_dir(parent)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default()
    };
    let local = dirs::data_local_dir()?;
    let mut candidates: Vec<PathBuf> = subfolders(local.join("Packages"))
        .into_iter()
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| super::is_claude_package(&name.to_string_lossy()))
        })
        .map(|path| path.join("LocalCache").join("Roaming").join("Claude"))
        .collect();
    candidates.extend(subfolders(local.join("Claude-Data")));
    candidates.push(dirs::config_dir()?.join("Claude"));
    candidates
        .into_iter()
        .filter_map(|dir| {
            let modified = fs::metadata(dir.join("config.json"))
                .ok()?
                .modified()
                .ok()?;
            Some((modified, dir))
        })
        .max()
        .map(|(_, dir)| dir)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn data_dir() -> Option<PathBuf> {
    None
}

/// The package family whose sign-in is read and switched here, if it is the
/// Store version's.
#[cfg(target_os = "windows")]
pub fn store_package() -> Option<String> {
    package_of(&data_dir()?)
}

/// Both `Packages` and `Claude-Data` have a folder named after the package.
#[cfg(any(target_os = "windows", test))]
fn package_of(data_dir: &Path) -> Option<String> {
    let folder = data_dir.ancestors().find(|dir| {
        dir.parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "Packages" || name == "Claude-Data")
    })?;
    let name = folder.file_name()?.to_string_lossy().into_owned();
    super::is_claude_package(&name).then_some(name)
}

/// The key Claude encrypts its tokens with. It is read once per run and data
/// folder: macOS may ask the user, and a refusal must not bring the question
/// back every minute.
fn app_key() -> Result<Vec<u8>> {
    type Key = Result<Vec<u8>, String>;
    static KEY: Mutex<Option<(Option<PathBuf>, Key)>> = Mutex::new(None);
    let dir = data_dir();
    let mut known = KEY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Windows asks nobody, so there a file that was busy is simply read again.
    let is_known = known
        .as_ref()
        .is_some_and(|(of, key)| *of == dir && (key.is_ok() || !cfg!(target_os = "windows")));
    if !is_known {
        *known = Some((dir, load_app_key().map_err(|error| format!("{error:#}"))));
    }
    match known.as_ref() {
        Some((_, Ok(key))) => Ok(key.clone()),
        Some((_, Err(error))) => bail!("{error}"),
        None => bail!("Claude Desktop has no encryption key"),
    }
}

/// Chromium's scheme on macOS: a password from the login keychain stretched
/// with PBKDF2, then AES-128-CBC.
#[cfg(target_os = "macos")]
fn load_app_key() -> Result<Vec<u8>> {
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-w", "-s", "Claude Safe Storage"])
        .output()?;
    if !output.status.success() {
        bail!("Could not read \"Claude Safe Storage\" from the keychain. Restart Codex Switcher and allow it to see this account's quota");
    }
    let password = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let mut key = vec![0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
    Ok(key)
}

#[cfg(target_os = "macos")]
fn decrypt(data: &[u8]) -> Result<Vec<u8>> {
    use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};

    let encrypted = data
        .strip_prefix(b"v10")
        .context("Unknown Claude Desktop token format")?;
    cbc::Decryptor::<aes::Aes128>::new_from_slices(&app_key()?, &[b' '; 16])
        .map_err(|_| anyhow::anyhow!("Unexpected Claude Desktop key"))?
        .decrypt_padded_vec_mut::<Pkcs7>(encrypted)
        .map_err(|_| anyhow::anyhow!("Could not read Claude Desktop's tokens"))
}

/// Chromium's scheme on Windows: a key in `Local State` protected by DPAPI for
/// the current user, then AES-256-GCM.
#[cfg(target_os = "windows")]
fn load_app_key() -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    let state = read_object(
        &data_dir()
            .context("Claude Desktop is not set up")?
            .join("Local State"),
    )?;
    let encoded = state
        .get("os_crypt")
        .and_then(|value| value.get("encrypted_key"))
        .and_then(Value::as_str)
        .context("Claude Desktop has no encryption key")?;
    let blob = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    let blob = blob
        .strip_prefix(b"DPAPI")
        .context("Unknown Claude Desktop key format")?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: both blobs describe valid memory; Windows allocates the output,
    // which is copied and then released with LocalFree.
    unsafe {
        if CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut output,
        ) == 0
        {
            return Err(std::io::Error::last_os_error())
                .context("Could not unlock Claude Desktop's key");
        }
        if output.pbData.is_null() {
            bail!("Claude Desktop's key is empty");
        }
        let key = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(key)
    }
}

#[cfg(target_os = "windows")]
fn decrypt(data: &[u8]) -> Result<Vec<u8>> {
    use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};

    let encrypted = data
        .strip_prefix(b"v10")
        .filter(|rest| rest.len() > 12)
        .context("Unknown Claude Desktop token format")?;
    Aes256Gcm::new_from_slice(&app_key()?)
        .map_err(|_| anyhow::anyhow!("Unexpected Claude Desktop key"))?
        .decrypt(Nonce::from_slice(&encrypted[..12]), &encrypted[12..])
        .map_err(|_| anyhow::anyhow!("Could not read Claude Desktop's tokens"))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn load_app_key() -> Result<Vec<u8>> {
    bail!("Claude Desktop is only supported on macOS and Windows")
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn decrypt(_data: &[u8]) -> Result<Vec<u8>> {
    app_key()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn the_data_folder_tells_which_windows_package_is_used() {
        let local = Path::new("/Users/claude_x/AppData/Local");
        for (folder, package) in [
            (
                "Claude-Data/anthropicpbc.claude_fnn82j28hfe8t",
                Some("anthropicpbc.claude_fnn82j28hfe8t"),
            ),
            (
                "Packages/Claude_pzs8sxrjxfjjc/LocalCache/Roaming/Claude",
                Some("Claude_pzs8sxrjxfjjc"),
            ),
            ("Claude-Data/other", None),
            ("Claude", None),
        ] {
            assert_eq!(package_of(&local.join(folder)).as_deref(), package);
        }
    }

    fn identity(who: &str) -> Identity {
        Identity {
            account: who.into(),
            org: format!("{who}-org"),
        }
    }

    fn token_cache_of(account: &str, orgs: &[&str]) -> String {
        let cache: Map<String, Value> = orgs
            .iter()
            .map(|org| {
                let key = format!("acct:{account}|client:{org}:https://api.anthropic.com:user:inference user:profile");
                (key, json!({ "token": format!("{account}-{org}"), "expiresAt": 5, "subscriptionType": "pro" }))
            })
            .collect();
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&cache).unwrap())
    }

    fn signed_in_config(who: &str) -> Value {
        let org = format!("{who}-org");
        json!({
            "theme": "dark",
            "oauth:tokenCache": token_cache_of(who, &["legacy"]),
            "oauth:tokenCacheV2": token_cache_of(who, &[&org]),
            "lastKnownAccountUuid": who,
            "lastActiveOrgUuid": org,
        })
    }

    struct Fixture {
        root: PathBuf,
        desktop: Desktop,
    }

    impl Fixture {
        /// Signed in as b, with a and b saved.
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("claude-desktop-{}", uuid::Uuid::new_v4()));
            let desktop = Desktop::at(&root.join("Claude"));
            let fixture = Self { root, desktop };
            for who in ["a", "b"] {
                fixture.write_config(&signed_in_config(who));
                fixture.write_cookies(&format!("{who}-cookies"));
                fixture
                    .desktop
                    .save_profile(
                        &fixture.desktop.snapshot().unwrap(),
                        &identity(who),
                        &fixture.profile(who),
                        &|| true,
                    )
                    .unwrap();
            }
            fixture
        }

        fn write_config(&self, config: &Value) {
            write_private_file(&self.desktop.config_path(), config.to_string().as_bytes()).unwrap();
        }

        /// `session` starts with the account, whose organization it gets too.
        fn write_cookies(&self, session: &str) {
            let who = session.split('-').next().unwrap();
            self.write_cookies_of(session, &format!("{who}-org"));
        }

        fn write_cookies_of(&self, session: &str, org: &str) {
            let path = self.desktop.cookies_path();
            let _ = fs::remove_file(&path);
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "PRAGMA synchronous = OFF;
                 CREATE TABLE cookies (host_key TEXT, name TEXT, encrypted_value BLOB);",
            )
            .unwrap();
            for (name, value) in [("sessionKey", session), ("lastActiveOrg", org)] {
                let mut data = Sha256::digest(b".claude.ai").to_vec();
                data.extend(value.as_bytes());
                db.execute(
                    "INSERT INTO cookies VALUES ('.claude.ai', ?1, ?2)",
                    rusqlite::params![name, data],
                )
                .unwrap();
            }
        }

        /// A settings change Claude did not finish before it quit.
        fn write_journal(&self, data: &Value) {
            let data = data.to_string();
            let over = sha256_hex(&fs::read(self.desktop.config_path()).unwrap());
            let journal = format!("{} {over} .\n{data}", sha256_hex(data.as_bytes()));
            write_private_file(&self.desktop.journal_path(), journal.as_bytes()).unwrap();
        }

        fn profile(&self, who: &str) -> PathBuf {
            self.root.join("profiles").join(who)
        }

        fn session(&self, dir: &Path) -> Option<String> {
            let path = dir.join("Cookies");
            let files = [(path.clone(), read_optional(&path).unwrap())];
            let session = web_session(&files, &self.root.join("scratch")).ok()?;
            String::from_utf8(session.keys.first()?.clone()).ok()
        }

        fn live(&self) -> (Option<Identity>, String) {
            (
                self.desktop.identity().unwrap(),
                self.session(&self.desktop.cookie_dir()).unwrap_or_default(),
            )
        }

        fn swap(&self, from: Option<&str>, to: Option<&str>) -> Result<()> {
            self.swap_while(from, to, &|| true)
        }

        fn swap_while(
            &self,
            from: Option<&str>,
            to: Option<&str>,
            is_closed: &dyn Fn() -> bool,
        ) -> Result<()> {
            let from = from.map(|who| (identity(who), self.profile(who)));
            let to = to.map(|who| (identity(who), self.profile(who)));
            self.desktop.swap_sign_in(
                &self.root,
                from.as_ref().map(|(who, dir)| (who, dir.as_path())),
                to.as_ref().map(|(who, dir)| (who, dir.as_path())),
                is_closed,
            )
        }

        fn recover(&self, is_closed: bool) -> Result<()> {
            self.desktop
                .recover_interrupted_swap(&self.root, &|| is_closed)
        }

        /// Stop a switch from b to a after `writes` files, as a crash would.
        fn crash_after(&self, writes: usize) {
            let before = self.desktop.snapshot().unwrap();
            let saved = read_profile(&self.profile("a")).unwrap();
            let changes = self.desktop.plan(Some(&saved)).unwrap();
            let marker = SwapMarker {
                start: self.root.join("start"),
                before: hashes(&before),
                written: hashes(&changes),
                signed_out: sha256_hex(&self.desktop.signed_out_config(&before).unwrap()),
            };
            copy_files(&before, &marker.start).unwrap();
            write_private_file(
                &marker_path(&self.root),
                &serde_json::to_vec(&marker).unwrap(),
            )
            .unwrap();
            let order = self.desktop.in_write_order(&changes).unwrap();
            write_files(&order[..writes]).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn swap_moves_every_part_of_the_sign_in() {
        let fixture = Fixture::new();
        fixture.swap(Some("b"), Some("a")).unwrap();
        assert_eq!(fixture.live(), (Some(identity("a")), "a-cookies".into()));
        let config = read_object(&fixture.desktop.config_path()).unwrap();
        assert_eq!(Value::Object(config), signed_in_config("a"));
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn swap_saves_the_latest_sign_in_before_leaving_it() {
        let fixture = Fixture::new();
        fixture.write_cookies("b-newer");
        fixture.swap(Some("b"), Some("a")).unwrap();
        fixture.swap(Some("a"), Some("b")).unwrap();
        assert_eq!(fixture.live().1, "b-newer");
    }

    #[test]
    fn clearing_keeps_other_settings() {
        let fixture = Fixture::new();
        fixture.swap(Some("b"), None).unwrap();
        let config = read_object(&fixture.desktop.config_path()).unwrap();
        assert_eq!(config.keys().collect::<Vec<_>>(), ["theme"]);
        assert!(!fixture.desktop.cookies_path().exists());
        assert!(has_saved_profile(&identity("b"), &fixture.profile("b")));
    }

    #[test]
    fn incomplete_or_foreign_target_changes_nothing() {
        let fixture = Fixture::new();
        fs::remove_dir_all(fixture.profile("a")).unwrap();
        fs::rename(fixture.profile("b"), fixture.profile("a")).unwrap();
        assert!(fixture.swap(Some("b"), Some("a")).is_err());
        fs::remove_file(fixture.profile("a").join("Cookies")).unwrap();
        assert!(fixture.swap(Some("b"), Some("a")).is_err());
        assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
    }

    #[test]
    fn account_that_changed_as_claude_quit_is_never_saved_as_another() {
        // Signed in as a, or signed out, while the journal holds b's sign-in.
        for (from, config) in [
            (Some("a"), signed_in_config("a")),
            (None, json!({ "theme": "dark" })),
        ] {
            for to in [Some("a"), None] {
                let fixture = Fixture::new();
                fixture.write_config(&config);
                fixture.write_journal(&signed_in_config("b"));
                fixture.write_cookies("b-newest");
                assert!(fixture.swap(from, to).is_err());
                assert_eq!(fixture.live(), (Some(identity("b")), "b-newest".into()));
                assert!(has_saved_profile(&identity("a"), &fixture.profile("a")));
                // The next try starts from the right account.
                fixture.swap(Some("b"), to).unwrap();
                fixture.swap(to, Some("b")).unwrap();
                assert_eq!(fixture.live().1, "b-newest");
            }
        }
    }

    #[test]
    fn unknown_token_cache_stops_the_swap() {
        let fixture = Fixture::new();
        let mut config = signed_in_config("b");
        config["oauth:tokenCacheV3"] = json!("x");
        fixture.write_config(&config);
        assert!(fixture.swap(Some("b"), Some("a")).is_err());
        assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
    }

    #[test]
    fn claude_started_during_the_swap_stops_it() {
        let fixture = Fixture::new();
        let looks = Cell::new(0);
        let closed_once = || {
            looks.set(looks.get() + 1);
            looks.get() == 1
        };
        assert!(fixture
            .swap_while(Some("b"), Some("a"), &closed_once)
            .is_err());
        assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn failed_write_puts_the_files_back() {
        let fixture = Fixture::new();
        // A folder in place of the temporary file fails the last write.
        let config = fixture.desktop.config_path();
        fs::create_dir_all(crate::providers::storage::temp_path(&config)).unwrap();
        let error = fixture.swap(Some("b"), Some("a")).unwrap_err();
        assert!(format!("{error:#}").contains("files were put back"));
        assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn change_by_somebody_else_is_not_overwritten_by_the_undo() {
        let fixture = Fixture::new();
        let config = fixture.desktop.config_path();
        fs::create_dir_all(crate::providers::storage::temp_path(&config)).unwrap();
        // Looks: before the backup, the save, the first write and the undo.
        let looks = Cell::new(0);
        let changed_before_undo = || {
            looks.set(looks.get() + 1);
            if looks.get() == 4 {
                fixture.write_cookies("foreign");
            }
            true
        };
        assert!(fixture
            .swap_while(Some("b"), Some("a"), &changed_before_undo)
            .is_err());
        assert_eq!(fixture.live().1, "foreign");
        assert!(has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn interrupted_swap_ends_on_one_account_at_every_point() {
        // The first and the last of the six writes are `config.json`.
        for writes in 0..=6 {
            let fixture = Fixture::new();
            fixture.crash_after(writes);
            let who = if writes == 6 { "a" } else { "b" };
            // Never the tokens of one account next to the cookies of another.
            let (tokens, cookies) = fixture.live();
            assert!(match tokens {
                Some(tokens) => cookies == format!("{}-cookies", tokens.account),
                None => (1..6).contains(&writes),
            });
            if who == "b" && writes > 0 {
                assert!(fixture.recover(false).is_err());
                assert!(has_interrupted_swap(&fixture.root));
            }
            fixture.recover(true).unwrap();
            assert_eq!(
                fixture.live(),
                (Some(identity(who)), format!("{who}-cookies"))
            );
            assert!(!has_interrupted_swap(&fixture.root));
        }
    }

    #[test]
    fn cookies_claude_did_not_save_yet_never_replace_a_good_profile() {
        // a signed in over b, and Claude was quit before it saved a's cookies.
        for to in [Some("b"), None] {
            // The organization gives it away, or b's session does.
            for org in ["b-org", "a-org"] {
                let fixture = Fixture::new();
                fixture.write_config(&signed_in_config("a"));
                fixture.write_cookies_of("b-cookies", org);
                let error = fixture.swap(Some("a"), to).unwrap_err();
                assert!(format!("{error:#}").contains("not saved this sign-in completely"));
                assert_eq!(fixture.live(), (Some(identity("a")), "b-cookies".into()));
                let saved = fixture.session(&fixture.profile("a"));
                assert_eq!(saved.as_deref(), Some("a-cookies"));
                assert!(!has_interrupted_swap(&fixture.root));

                fixture.write_cookies("a-newest");
                fixture.swap(Some("a"), to).unwrap();
                fixture.swap(to, Some("a")).unwrap();
                assert_eq!(fixture.live(), (Some(identity("a")), "a-newest".into()));
            }
        }
    }

    #[test]
    fn claude_started_while_saving_keeps_the_good_profile() {
        let fixture = Fixture::new();
        fixture.write_cookies("b-newer");
        let looks = Cell::new(0);
        let changed_before_save = || {
            looks.set(looks.get() + 1);
            if looks.get() == 2 {
                fixture.write_cookies("foreign");
            }
            true
        };
        assert!(fixture
            .swap_while(Some("b"), Some("a"), &changed_before_save)
            .is_err());
        assert_eq!(fixture.live().1, "foreign");
        let saved = fixture.session(&fixture.profile("b"));
        assert_eq!(saved.as_deref(), Some("b-cookies"));
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn stray_files_and_damaged_profiles_do_not_block_a_swap() {
        let fixture = Fixture::new();
        fs::write(fixture.root.join("profiles").join(".DS_Store"), b"x").unwrap();
        fs::create_dir_all(fixture.profile("c").join("Cookies")).unwrap();
        fixture.swap(Some("b"), Some("a")).unwrap();
        assert_eq!(fixture.live(), (Some(identity("a")), "a-cookies".into()));
    }

    #[test]
    fn unreadable_cookies_stop_the_swap() {
        let fixture = Fixture::new();
        write_private_file(&fixture.desktop.cookies_path(), b"not a database").unwrap();
        assert!(fixture.swap(Some("b"), Some("a")).is_err());
        let cookies = fs::read(fixture.desktop.cookies_path()).unwrap();
        assert_eq!(cookies, b"not a database");
        let saved = fixture.session(&fixture.profile("b"));
        assert_eq!(saved.as_deref(), Some("b-cookies"));
        assert!(!fixture.profile("b").with_extension("check").exists());
    }

    #[test]
    fn complete_config_with_other_cookies_is_not_a_complete_swap() {
        // Newer cookies of b could end up in a's profile, so nothing is touched.
        let fixture = Fixture::new();
        fixture.crash_after(6);
        fixture.write_cookies("b-newer");
        assert!(fixture.recover(true).is_err());
        assert!(fixture.swap(Some("a"), Some("b")).is_err());
        assert_eq!(fixture.live(), (Some(identity("a")), "b-newer".into()));
        assert!(has_interrupted_swap(&fixture.root));

        // The very cookies from before can be undone like any other cut.
        let fixture = Fixture::new();
        fixture.crash_after(6);
        fixture.write_cookies("b-cookies");
        assert!(fixture.recover(false).is_err());
        assert!(has_interrupted_swap(&fixture.root));
        fixture.recover(true).unwrap();
        assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
    }

    #[test]
    fn damaged_backup_is_never_put_back() {
        for damage in [None, Some(&b"half"[..])] {
            for file in ["Cookies", "config.json"] {
                let fixture = Fixture::new();
                fixture.crash_after(2);
                let backup = fixture.root.join("start").join(file);
                match damage {
                    Some(data) => fs::write(&backup, data).unwrap(),
                    None => fs::remove_file(&backup).unwrap(),
                }
                // Signed in again as b, whose cookies are not saved yet.
                let signed_out = fs::read(fixture.desktop.config_path()).unwrap();
                fixture.write_config(&signed_in_config("b"));
                assert!(fixture.recover(true).is_err());
                assert_eq!(fixture.live(), (Some(identity("b")), "a-cookies".into()));
                assert!(has_interrupted_swap(&fixture.root));

                // Signed out there is nothing to mix up, and b was saved before.
                write_private_file(&fixture.desktop.config_path(), &signed_out).unwrap();
                fixture.recover(true).unwrap();
                assert_eq!(fixture.live(), (None, "a-cookies".into()));
                assert!(has_saved_profile(&identity("b"), &fixture.profile("b")));
            }
        }
    }

    #[test]
    fn saved_cookies_of_somebody_else_or_damaged_ones_are_never_put_back() {
        let saved = |fixture: &Fixture| fixture.profile("a").join("Cookies");
        let cases: [&dyn Fn(&Fixture); 3] = [
            &|fixture| {
                drop(fs::copy(
                    fixture.profile("b").join("Cookies"),
                    saved(fixture),
                ))
            },
            &|fixture| fs::write(saved(fixture), b"not a database").unwrap(),
            &|fixture| {
                let whole = fs::read(saved(fixture)).unwrap();
                fs::write(saved(fixture), &whole[..whole.len() / 2]).unwrap();
            },
        ];
        for damage in cases {
            let fixture = Fixture::new();
            damage(&fixture);
            assert!(fixture.swap(Some("b"), Some("a")).is_err());
            assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
            assert!(!has_interrupted_swap(&fixture.root));
        }
    }

    #[test]
    fn organizations_of_one_user_may_share_a_session() {
        let fixture = Fixture::new();
        let home = Identity {
            account: "b".into(),
            org: "home".into(),
        };
        let mut config = signed_in_config("b");
        config["oauth:tokenCacheV2"] = json!(token_cache_of("b", &["home"]));
        config["lastActiveOrgUuid"] = json!("home");
        fixture.write_config(&config);
        fixture.write_cookies_of("b-cookies", "home");
        let (work, target) = (fixture.profile("home"), fixture.profile("b"));
        fixture
            .desktop
            .swap_sign_in(
                &fixture.root,
                Some((&home, &work)),
                Some((&identity("b"), &target)),
                &|| true,
            )
            .unwrap();
        assert_eq!(fixture.live(), (Some(identity("b")), "b-cookies".into()));
        assert!(has_saved_profile(&home, &work));
    }

    /// An account without Claude Code: it has no newer token for its organization.
    fn config_with_older_token(who: &str, org: &str, newer: &[&str]) -> Value {
        let mut config = signed_in_config(who);
        config["oauth:tokenCache"] = json!(token_cache_of(who, &[org]));
        config["oauth:tokenCacheV2"] = json!(token_cache_of(who, newer));
        config
    }

    #[test]
    fn account_with_only_an_older_token_is_switched_like_any_other() {
        for newer in [&[][..], &["other"]] {
            let fixture = Fixture::new();
            fixture.write_config(&config_with_older_token("c", "c-org", newer));
            fixture.write_cookies("c-cookies");
            assert_eq!(fixture.live().0, Some(identity("c")));
            assert!(fixture.desktop.tokens().unwrap().is_empty());

            fixture.swap(Some("c"), Some("a")).unwrap();
            assert_eq!(fixture.live(), (Some(identity("a")), "a-cookies".into()));
            assert!(has_saved_profile(&identity("c"), &fixture.profile("c")));
            assert!(profile_tokens(&fixture.profile("c")).unwrap().is_empty());

            fixture.swap(Some("a"), Some("c")).unwrap();
            assert_eq!(fixture.live(), (Some(identity("c")), "c-cookies".into()));
        }
    }

    #[test]
    fn unreadable_older_tokens_do_not_matter_next_to_a_newer_one() {
        let mut config = signed_in_config("b");
        config["oauth:tokenCache"] = json!("???");
        let of = |config: &Value| identity_of(config.as_object().unwrap());
        assert_eq!(of(&config).unwrap(), Some(identity("b")));
        config["oauth:tokenCacheV2"] = json!(token_cache_of("b", &["other"]));
        assert!(of(&config).is_err());
    }

    #[test]
    fn organization_without_a_token_of_the_account_stays_unclear() {
        // c only has tokens for another organization, or the token is b's. What
        // the cookies say does not count: they can still be b's.
        let mut foreign = config_with_older_token("b", "b-org", &[]);
        foreign["lastKnownAccountUuid"] = json!("c");
        let mut elsewhere = config_with_older_token("c", "other", &["other"]);
        elsewhere["lastActiveOrgUuid"] = json!("b-org");
        for config in [foreign, elsewhere] {
            let fixture = Fixture::new();
            fixture.write_config(&config);
            fixture.write_cookies("b-unsaved");
            assert!(fixture.desktop.identity().is_err());
            assert!(fixture.swap(Some("c"), Some("a")).is_err());
            assert!(!fixture.profile("c").exists());
        }
    }

    #[test]
    fn mixed_sign_in_blocks_until_claude_signs_out() {
        // As after a crash with a's cookies and b's tokens, and Claude opened.
        let fixture = Fixture::new();
        fixture.crash_after(2);
        fixture.write_config(&signed_in_config("b"));
        fixture.write_cookies("a-newer");
        for is_closed in [false, true] {
            assert!(fixture.recover(is_closed).is_err());
        }
        assert!(fixture.swap(Some("b"), Some("a")).is_err());
        assert_eq!(fixture.live().1, "a-newer");
        assert!(has_interrupted_swap(&fixture.root));

        let mut other_org = signed_in_config("b");
        other_org["oauth:tokenCacheV2"] = json!(token_cache_of("b", &["other"]));
        other_org["lastActiveOrgUuid"] = json!("other");
        for config in [signed_in_config("a"), signed_in_config("c"), other_org] {
            fixture.write_config(&config);
            assert!(fixture.recover(true).is_err());
            assert!(fixture.swap(Some("c"), Some("b")).is_err());
            assert_eq!(fixture.live().1, "a-newer");
            assert!(!fixture.profile("c").exists());
            assert!(has_interrupted_swap(&fixture.root));
        }

        let mut signed_out = signed_in_config("b");
        signed_out["oauth:tokenCache"] = json!(token_cache_of("b", &[]));
        signed_out["oauth:tokenCacheV2"] = json!(token_cache_of("b", &[]));
        fixture.write_config(&signed_out);
        fixture.recover(false).unwrap();
        fixture.swap(None, Some("a")).unwrap();
        assert_eq!(fixture.live(), (Some(identity("a")), "a-cookies".into()));
    }

    #[test]
    fn unclear_sign_in_is_not_taken_for_signed_out() {
        let without = |key: &str| {
            let mut config = signed_in_config("b");
            config.as_object_mut().unwrap().remove(key);
            config
        };
        let mut wrong_type = signed_in_config("b");
        wrong_type["oauth:tokenCacheV2"] = json!({});
        let mut unreadable = signed_in_config("b");
        unreadable["oauth:tokenCacheV2"] = json!("???");
        for config in [
            without("lastKnownAccountUuid"),
            without("oauth:tokenCacheV2"),
            wrong_type,
            unreadable,
        ] {
            let fixture = Fixture::new();
            fixture.write_config(&config);
            assert!(fixture.desktop.identity().is_err());
            for to in [Some("a"), None] {
                assert!(fixture.swap(None, to).is_err());
            }
            assert_eq!(
                read_object(&fixture.desktop.config_path()).unwrap(),
                *config.as_object().unwrap()
            );
            assert!(fixture.desktop.cookies_path().exists());
        }
        // What Claude leaves after signing out, and a fresh installation.
        let mut signed_out = without("lastActiveOrgUuid");
        signed_out["oauth:tokenCache"] = json!(token_cache_of("b", &[]));
        signed_out["oauth:tokenCacheV2"] = json!(token_cache_of("b", &[]));
        for config in [signed_out, json!({ "theme": "dark" })] {
            assert_eq!(identity_of(config.as_object().unwrap()).unwrap(), None);
        }
    }

    #[test]
    fn stale_journal_is_dropped_and_an_unknown_one_stops() {
        let fixture = Fixture::new();
        fixture.write_journal(&json!({ "theme": "light" }));
        fixture.write_config(&signed_in_config("a"));
        fixture.desktop.settle_journal(&|| true).unwrap();
        assert_eq!(fixture.live().0, Some(identity("a")));
        assert!(!fixture.desktop.journal_path().exists());

        write_private_file(&fixture.desktop.journal_path(), b"v2 something\n{}").unwrap();
        assert!(fixture.desktop.settle_journal(&|| true).is_err());
        assert!(fixture.desktop.journal_path().exists());
    }

    #[test]
    fn organization_is_only_named_when_it_is_certain() {
        let config = |orgs: &[&str], active: Option<&str>| {
            let mut config = signed_in_config("u");
            config["oauth:tokenCacheV2"] = json!(token_cache_of("u", orgs));
            match active {
                Some(active) => config["lastActiveOrgUuid"] = json!(active),
                None => drop(config.as_object_mut().unwrap().remove("lastActiveOrgUuid")),
            }
            identity_of(config.as_object().unwrap()).map(|identity| identity.unwrap().org)
        };
        assert_eq!(config(&["work", "home"], Some("home")).unwrap(), "home");
        assert_eq!(config(&["work"], None).unwrap(), "work");
        assert!(config(&["work", "home"], None).is_err());
        assert!(config(&["work"], Some("home")).is_err());
    }

    #[test]
    fn picks_tokens_that_can_send_and_read_quota() {
        let cache = json!({
            "acct:u1|client:org1:https://api.anthropic.com:user:inference user:profile":
                { "token": "good", "expiresAt": 5, "subscriptionType": "pro" },
            "acct:u1|client:org1:https://api.anthropic.com:user:profile": { "token": "no", "expiresAt": 9 },
            "acct:u2|client:org1:https://api.anthropic.com:user:inference user:profile":
                { "token": "other", "expiresAt": 9 },
        });
        let config = json!({
            "oauth:tokenCacheV2": base64::engine::general_purpose::STANDARD.encode(cache.to_string()),
            "lastKnownAccountUuid": "u1",
        });
        let tokens = tokens_of(config.as_object().unwrap()).unwrap();
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].token, "good");
        assert_eq!(tokens[0].identity.org, "org1");
        assert_eq!(tokens[0].plan.as_deref(), Some("pro"));
    }
}
