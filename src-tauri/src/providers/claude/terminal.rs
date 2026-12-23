//! Claude Code's own sign-in (the `claude` command), kept apart from Claude
//! Desktop's.
//!
//! A running `claude` notices a swap by itself: it reads the stored sign-in
//! again before it refreshes a token.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{text_field, Identity};
use crate::providers::storage::{parse_private, write_private_file};

/// The credential entries of the signed-in account. Others, like the tokens of
/// MCP servers, stay where they are.
const CREDENTIAL_KEYS: [&str; 4] = [
    "claudeAiOauth",
    "organizationUuid",
    "trustedDeviceToken",
    "designOauth",
];
/// Caches Claude Code clears when the account changes. It fills them again.
const CACHE_KEYS: [&str; 14] = [
    "additionalModelOptionsCache",
    "additionalModelOptionsAnsweredAt",
    "additionalModelCostsCache",
    "modelAccessCache",
    "orgModelDefaultCache",
    "cachedArtifactRoster",
    "artifactRosterDenied",
    "lastSeenOrgDefaultUpdatedAt",
    "clientDataCache",
    "clientDataCacheSlots",
    "autoCompactWindowsCache",
    "cachedUsageUtilization",
    "githubWebConnectionStatusCache",
    "startupPrefetchedAt",
];
/// Claude Code treats its locks as abandoned after these times.
const REFRESH_LOCK_STALE: Duration = Duration::from_secs(60);
const CONFIG_LOCK_STALE: Duration = Duration::from_secs(10);
const LOCK_WAIT: Duration = Duration::from_secs(15);
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// The parts of Claude Code's files that belong to one account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignIn {
    pub credentials: Map<String, Value>,
    pub account: Option<Value>,
}

impl SignIn {
    pub fn oauth(&self) -> Option<&Value> {
        self.credentials
            .get("claudeAiOauth")
            .filter(|value| value.as_object().is_some_and(|oauth| !oauth.is_empty()))
    }

    /// Whose sign-in it is. `None` when that is missing or its parts disagree.
    pub fn identity(&self) -> Option<Identity> {
        let identity = Identity::from_oauth_account(self.account.as_ref()?)?;
        let org = self
            .credentials
            .get("organizationUuid")
            .and_then(Value::as_str);
        org.is_none_or(|org| org == identity.org)
            .then_some(identity)
    }

    pub fn refresh_token(&self) -> Option<String> {
        text_field(self.oauth()?, "refreshToken")
    }

    pub fn access_token(&self) -> Option<String> {
        text_field(self.oauth()?, "accessToken")
    }

    /// Whether it holds all that is needed to sign in with it later.
    pub fn is_complete(&self) -> bool {
        self.identity().is_some() && self.access_token().is_some() && self.refresh_token().is_some()
    }
}

/// The account's part of the stored credentials.
fn sign_in_keys(credentials: &Map<String, Value>) -> Map<String, Value> {
    CREDENTIAL_KEYS
        .iter()
        .filter_map(|key| Some((key.to_string(), credentials.get(*key)?.clone())))
        .collect()
}

/// `credentials` with another account's part. The rest stays as it is.
fn with_sign_in(
    mut credentials: Map<String, Value>,
    sign_in: &Map<String, Value>,
) -> Map<String, Value> {
    for key in CREDENTIAL_KEYS {
        match sign_in.get(key) {
            Some(value) => credentials.insert(key.to_string(), value.clone()),
            None => credentials.remove(key),
        };
    }
    credentials
}

/// Left on disk while a switch is under way. The tokens are taken out first and
/// put in last, so a crash leaves Claude Code signed out, never with the tokens
/// of one account under the name of the other.
#[derive(Serialize, Deserialize)]
struct SwapMarker {
    before: SignIn,
    after: SignIn,
}

impl SwapMarker {
    fn accounts(&self) -> [Option<&Value>; 2] {
        [self.before.account.as_ref(), self.after.account.as_ref()]
    }

    fn knows_credentials(&self, credentials: &Map<String, Value>) -> bool {
        credentials.is_empty()
            || *credentials == self.before.credentials
            || *credentials == self.after.credentials
    }

    /// Whether both parts are ones this switch found or wrote.
    fn knows(&self, sign_in: &SignIn) -> bool {
        self.knows_credentials(&sign_in.credentials)
            && self.accounts().contains(&sign_in.account.as_ref())
    }
}

/// What became of an interrupted switch.
pub enum Interrupted {
    /// There was none, or it is resolved now.
    Resolved,
    /// Only Claude can tell whose tokens these are.
    AskOwner(SignIn),
}

pub struct Terminal {
    dir: PathBuf,
    config: PathBuf,
    uses_keychain: bool,
}

/// The locks Claude Code holds while it refreshes its sign-in.
pub struct RefreshLock(#[allow(dead_code)] [FolderLock; 2]);
struct ConfigLock(#[allow(dead_code)] FolderLock);

impl Terminal {
    pub fn locate() -> Result<Self> {
        let home = dirs::home_dir().context("Could not find home directory")?;
        Ok(Self {
            dir: home.join(".claude"),
            config: home.join(".claude.json"),
            uses_keychain: cfg!(target_os = "macos"),
        })
    }

    fn credentials_file(&self) -> PathBuf {
        self.dir.join(".credentials.json")
    }

    /// The current sign-in, or `None` when Claude Code is signed out.
    pub fn read(&self) -> Result<Option<SignIn>> {
        let sign_in = self.read_parts()?;
        Ok(sign_in.oauth().is_some().then_some(sign_in))
    }

    fn read_parts(&self) -> Result<SignIn> {
        let (credentials, _) = self.read_credentials()?;
        let config = read_object(&self.config)?.unwrap_or_default();
        Ok(SignIn {
            credentials: sign_in_keys(&credentials),
            account: config.get("oauthAccount").cloned(),
        })
    }

    /// Same order as Claude Code: `.oauth_refresh.lock`, then the older lock
    /// next to the folder.
    pub fn lock_refresh(&self) -> Result<RefreshLock> {
        fs::create_dir_all(&self.dir)?;
        let first = FolderLock::take(self.dir.join(".oauth_refresh.lock"), REFRESH_LOCK_STALE)?;
        let second = FolderLock::take(with_suffix(&self.dir, ".lock"), REFRESH_LOCK_STALE)?;
        Ok(RefreshLock([first, second]))
    }

    /// Every running `claude` writes this file too.
    fn lock_config(&self) -> Result<ConfigLock> {
        let path = with_suffix(&self.config, ".lock");
        Ok(ConfigLock(FolderLock::take(path, CONFIG_LOCK_STALE)?))
    }

    /// Give Claude Code tokens that were refreshed for it. `replaces` is the
    /// refresh token it must still hold, or it has a newer sign-in by now.
    pub fn write_refreshed(
        &self,
        _lock: &RefreshLock,
        replaces: &str,
        oauth: &Value,
    ) -> Result<()> {
        let (mut credentials, in_keychain) = self.read_credentials()?;
        let current = credentials
            .get("claudeAiOauth")
            .and_then(|oauth| text_field(oauth, "refreshToken"));
        if current.as_deref() != Some(replaces) {
            bail!("Claude Code changed its sign-in meanwhile");
        }
        credentials.insert("claudeAiOauth".to_string(), oauth.clone());
        self.write_credentials(&credentials, in_keychain)
    }

    /// Sign Claude Code in with `target`. `keep_current` gets the sign-in that
    /// is about to be replaced and must save it.
    pub fn swap(
        &self,
        root: &Path,
        target: &SignIn,
        keep_current: impl FnOnce(Option<&SignIn>) -> Result<()>,
    ) -> Result<()> {
        if !target.is_complete() {
            bail!("no complete saved sign-in, run /login there once with this account");
        }
        if !self.config.exists() {
            bail!("it is not set up here, run claude once");
        }
        let _lock = self.lock_refresh()?;
        if has_interrupted_swap(root) {
            bail!("an earlier switch was interrupted and is not resolved yet");
        }
        let before = self.read_parts()?;
        keep_current(before.oauth().is_some().then_some(&before))?;
        // Taken before the first write, so that the tokens never wait for a
        // busy lock under the other account's name.
        let config_lock = self.lock_config()?;
        // Nothing is taken out that could not be put back.
        let (stored, in_keychain) = self.read_credentials()?;
        for credentials in [&before.credentials, &target.credentials] {
            check_size(&with_sign_in(stored.clone(), credentials), in_keychain)?;
        }

        let marker = SwapMarker {
            before,
            after: target.clone(),
        };
        write_private_file(&marker_path(root), &serde_json::to_vec_pretty(&marker)?)?;

        // A write that reports an error may still have gone through, so either
        // way the files have to hold what they should before this is over.
        if let Err(error) = self.write_sign_in(&config_lock, target, &marker) {
            self.put_back(&config_lock, &marker).with_context(|| {
                format!("{error:#}, and its sign-in could not be put back. Run /login there")
            })?;
            remove_marker(root)?;
            return Err(error);
        }
        remove_marker(root)
    }

    /// Undo what a switch wrote, unless Claude Code signed in anew meanwhile.
    fn put_back(&self, config_lock: &ConfigLock, marker: &SwapMarker) -> Result<()> {
        let current = self.read_parts()?;
        if current == marker.before {
            return Ok(());
        }
        if !marker.knows(&current) {
            bail!("Claude Code changed its sign-in meanwhile, so it was left alone");
        }
        self.write_sign_in(config_lock, &marker.before, marker)
    }

    fn write_sign_in(
        &self,
        config_lock: &ConfigLock,
        sign_in: &SignIn,
        marker: &SwapMarker,
    ) -> Result<()> {
        self.write_sign_in_keys(&Map::new(), marker)?;
        self.write_account(config_lock, sign_in.account.as_ref(), &marker.accounts())?;
        self.write_sign_in_keys(&sign_in.credentials, marker)?;
        self.expect(sign_in)
    }

    /// Replace the account's part of the stored credentials. The rest, such as
    /// sign-ins to MCP servers, stays as it is now. A newer sign-in stays too.
    fn write_sign_in_keys(&self, sign_in: &Map<String, Value>, marker: &SwapMarker) -> Result<()> {
        let (credentials, in_keychain) = self.read_credentials()?;
        if !marker.knows_credentials(&sign_in_keys(&credentials)) {
            bail!("Claude Code changed its sign-in meanwhile, so it was left alone");
        }
        self.write_credentials(&with_sign_in(credentials, sign_in), in_keychain)
    }

    fn expect(&self, sign_in: &SignIn) -> Result<()> {
        if self.read_parts()? != *sign_in {
            bail!("its files do not hold the sign-in that was written");
        }
        Ok(())
    }

    /// Finish or clear a switch that was cut off, for example by a crash.
    pub fn settle_interrupted_swap(&self, root: &Path) -> Result<Interrupted> {
        if !has_interrupted_swap(root) {
            return Ok(Interrupted::Resolved);
        }
        let _lock = self.lock_refresh()?;
        let marker = read_marker(root)?;
        let current = self.read_parts()?;
        if current.credentials.is_empty() && current.account.is_none() {
            // Signed out since. Both sign-ins are saved here.
            remove_marker(root)?;
            return Ok(Interrupted::Resolved);
        }
        if !marker.knows(&current) {
            // Claude Code went on with it, so the parts are no longer known.
            return Ok(Interrupted::AskOwner(current));
        }
        if current != marker.after {
            self.put_back(&self.lock_config()?, &marker)?;
        }
        remove_marker(root)?;
        Ok(Interrupted::Resolved)
    }

    /// Claude said that the tokens of `seen` belong to `owner`. Returns whether
    /// that resolves the interrupted switch.
    pub fn resolve_interrupted_swap(
        &self,
        root: &Path,
        seen: &SignIn,
        owner: &Identity,
    ) -> Result<bool> {
        let _lock = self.lock_refresh()?;
        let marker = read_marker(root)?;
        if self.read_parts()? != *seen {
            return Ok(false);
        }
        if seen.identity().as_ref() != Some(owner) {
            let account = [marker.after.account, marker.before.account]
                .into_iter()
                .flatten()
                .find(|account| Identity::from_oauth_account(account).as_ref() == Some(owner));
            let Some(account) = account else {
                return Ok(false);
            };
            self.write_account(
                &self.lock_config()?,
                Some(&account),
                &[seen.account.as_ref()],
            )?;
        }
        remove_marker(root)?;
        Ok(true)
    }

    /// The file is read again under its lock and replaced in one step. An
    /// account that is not in `replaces` is a newer sign-in and stays.
    fn write_account(
        &self,
        _lock: &ConfigLock,
        account: Option<&Value>,
        replaces: &[Option<&Value>],
    ) -> Result<()> {
        let mut config = read_object(&self.config)?.context("Claude Code's settings are gone")?;
        if !replaces.contains(&config.get("oauthAccount")) {
            bail!("Claude Code changed its sign-in meanwhile, so it was left alone");
        }
        if config.get("oauthAccount") == account {
            return Ok(());
        }
        match account {
            Some(account) => config.insert("oauthAccount".to_string(), account.clone()),
            None => config.remove("oauthAccount"),
        };
        for key in CACHE_KEYS {
            config.remove(key);
        }
        write_private_file(&self.config, &serde_json::to_vec_pretty(&config)?)
    }

    /// The stored credentials and whether they come from the keychain. Claude
    /// Code prefers the keychain on macOS and falls back to the file.
    fn read_credentials(&self) -> Result<(Map<String, Value>, bool)> {
        #[cfg(target_os = "macos")]
        if self.uses_keychain {
            if let Some(credentials) = read_keychain()? {
                return Ok((credentials, true));
            }
        }
        let file = read_object(&self.credentials_file())?;
        let in_keychain = self.uses_keychain && file.is_none();
        Ok((file.unwrap_or_default(), in_keychain))
    }

    fn write_credentials(&self, credentials: &Map<String, Value>, in_keychain: bool) -> Result<()> {
        #[cfg(target_os = "macos")]
        if in_keychain {
            return write_keychain(credentials);
        }
        let _ = in_keychain;
        write_private_file(&self.credentials_file(), &serde_json::to_vec(credentials)?)
    }
}

#[cfg(target_os = "macos")]
fn keychain_account() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".to_string())
}

#[cfg(target_os = "macos")]
fn read_keychain() -> Result<Option<Map<String, Value>>> {
    const NOT_FOUND: i32 = 44;
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-w", "-s", KEYCHAIN_SERVICE, "-a"])
        .arg(keychain_account())
        .output()?;
    if output.status.code() == Some(NOT_FOUND) {
        return Ok(None);
    }
    if !output.status.success() {
        bail!("Could not read Claude Code's sign-in from the keychain");
    }
    parse_private(&from_security(&output.stdout))
        .map(Some)
        .context("Unknown Claude Code sign-in format in the keychain")
}

/// `security` prints a secret with other than plain ASCII characters as hex.
#[cfg(target_os = "macos")]
fn from_security(printed: &[u8]) -> Vec<u8> {
    let printed = printed.trim_ascii();
    let bytes: Option<Vec<u8>> = printed
        .chunks(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair)
                .ok()
                .filter(|pair| pair.len() == 2)?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect();
    bytes.unwrap_or_else(|| printed.to_vec())
}

/// Whether the credentials can be written to where they are kept.
fn check_size(credentials: &Map<String, Value>, in_keychain: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    if in_keychain {
        keychain_command(credentials)?;
    }
    let _ = (credentials, in_keychain);
    Ok(())
}

/// The line for `security -i` that stores the credentials.
#[cfg(target_os = "macos")]
fn keychain_command(credentials: &Map<String, Value>) -> Result<String> {
    // shortcut: `security -i` reads at most 4096 bytes per line. Larger
    // sign-ins (many MCP servers) are refused; use the Security framework if
    // that turns out to happen.
    const MAX_LINE: usize = 4000;
    let hex: String = serde_json::to_vec(credentials)?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let account = keychain_account();
    let line =
        format!("add-generic-password -U -a \"{account}\" -s \"{KEYCHAIN_SERVICE}\" -X {hex}\n");
    if line.len() > MAX_LINE || account.contains(['"', '\\', '\n']) {
        bail!("its stored sign-in is too large to change safely, run /login there instead");
    }
    Ok(line)
}

/// Goes through `security` like Claude Code itself, so that Claude Code keeps
/// its access to the item. The secret is passed on stdin, not as an argument.
#[cfg(target_os = "macos")]
fn write_keychain(credentials: &Map<String, Value>) -> Result<()> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let line = keychain_command(credentials)?;
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("No input for security")?
        .write_all(line.as_bytes())?;
    child.wait()?;
    // `security -i` does not report a failed command in its exit code.
    if read_keychain()?.as_ref() != Some(credentials) {
        bail!("the keychain did not take the new sign-in");
    }
    Ok(())
}

fn marker_path(root: &Path) -> PathBuf {
    root.join("claude_terminal_switch.json")
}

pub fn has_interrupted_swap(root: &Path) -> bool {
    marker_path(root).exists()
}

fn read_marker(root: &Path) -> Result<SwapMarker> {
    let raw =
        fs::read(marker_path(root)).context("Could not read the Claude Code switch marker")?;
    parse_private(&raw).context("Unreadable Claude Code switch marker")
}

fn remove_marker(root: &Path) -> Result<()> {
    fs::remove_file(marker_path(root)).context("Could not remove the Claude Code switch marker")
}

/// The kind of lock Claude Code uses: a folder that exists while it is held.
/// The time tells this one from a later one at the same place.
struct FolderLock(PathBuf, Option<SystemTime>);

fn modified_at(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|info| info.modified()).ok()
}

impl FolderLock {
    fn take(path: PathBuf, stale: Duration) -> Result<Self> {
        Self::take_within(path, stale, LOCK_WAIT)
    }

    fn take_within(path: PathBuf, stale: Duration, wait: Duration) -> Result<Self> {
        let deadline = Instant::now() + wait;
        loop {
            match fs::create_dir(&path) {
                Ok(()) => {
                    let taken_at = modified_at(&path);
                    return Ok(Self(path, taken_at));
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("Could not lock {}", path.display()))
                }
            }
            let abandoned =
                modified_at(&path).is_some_and(|at| at.elapsed().is_ok_and(|age| age > stale));
            if abandoned && fs::remove_dir(&path).is_ok() {
                continue;
            }
            if Instant::now() >= deadline {
                bail!("Claude Code kept its sign-in locked, try again");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        // Held for too long, it may have been taken over by somebody else.
        if modified_at(&self.0) == self.1 {
            let _ = fs::remove_dir(&self.0);
        }
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn read_object(path: &Path) -> Result<Option<Map<String, Value>>> {
    match fs::read(path) {
        Ok(data) => parse_private(&data)
            .map(Some)
            .with_context(|| format!("Could not parse {}", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Could not read {}", path.display())),
    }
}

#[cfg(test)]
impl Terminal {
    pub(super) fn at(root: &Path) -> Self {
        Self {
            dir: root.join(".claude"),
            config: root.join(".claude.json"),
            uses_keychain: false,
        }
    }

    pub(super) fn sign_in(&self, sign_in: &SignIn) {
        self.write_credentials(&sign_in.credentials, false).unwrap();
        let config = serde_json::json!({
            "numStartups": 3,
            "modelAccessCache": 1,
            "oauthAccount": sign_in.account,
        });
        write_private_file(&self.config, config.to_string().as_bytes()).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture {
        root: PathBuf,
        terminal: Terminal,
    }

    impl Fixture {
        /// Claude Code signed in as a.
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("claude-terminal-{}", uuid::Uuid::new_v4()));
            let terminal = Terminal::at(&root);
            terminal.sign_in(&sign_in("a"));
            Self { root, terminal }
        }

        fn swap_to_b(&self) -> Result<()> {
            self.terminal.swap(&self.root, &sign_in("b"), |_| Ok(()))
        }

        /// Makes writing `path` fail.
        fn block(&self, path: &Path) {
            fs::create_dir_all(crate::providers::storage::temp_path(path)).unwrap();
        }

        fn unblock(&self, path: &Path) {
            fs::remove_dir_all(crate::providers::storage::temp_path(path)).unwrap();
        }

        fn live(&self) -> SignIn {
            self.terminal.read().unwrap().unwrap()
        }

        /// Stop a switch from a to b after `writes` of its three writes, as a
        /// crash would.
        fn crash_after(&self, writes: usize) -> SwapMarker {
            let (before, after) = (self.live(), sign_in("b"));
            let marker = SwapMarker { before, after };
            write_private_file(
                &marker_path(&self.root),
                &serde_json::to_vec(&marker).unwrap(),
            )
            .unwrap();
            let (terminal, after) = (&self.terminal, &marker.after);
            if writes > 0 {
                terminal.write_sign_in_keys(&Map::new(), &marker).unwrap();
            }
            if writes > 1 {
                let lock = terminal.lock_config().unwrap();
                terminal
                    .write_account(&lock, after.account.as_ref(), &marker.accounts())
                    .unwrap();
            }
            if writes > 2 {
                terminal
                    .write_sign_in_keys(&after.credentials, &marker)
                    .unwrap();
            }
            marker
        }

        fn settle(&self) -> Interrupted {
            self.terminal.settle_interrupted_swap(&self.root).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn sign_in(who: &str) -> SignIn {
        let credentials = json!({ "claudeAiOauth": { "accessToken": who, "refreshToken": who } });
        SignIn {
            credentials: credentials.as_object().unwrap().clone(),
            account: Some(json!({ "accountUuid": who, "organizationUuid": "org" })),
        }
    }

    fn owner(who: &str) -> Identity {
        sign_in(who).identity().unwrap()
    }

    #[test]
    fn swap_replaces_only_the_account() {
        let fixture = Fixture::new();
        let mut credentials = sign_in("a").credentials;
        credentials.insert("mcpOAuth".into(), json!({ "server": "secret" }));
        credentials.insert("trustedDeviceToken".into(), json!("a-device"));
        fixture
            .terminal
            .write_credentials(&credentials, false)
            .unwrap();
        let mut kept = None;
        fixture
            .terminal
            .swap(&fixture.root, &sign_in("b"), |current| {
                kept = current.cloned();
                Ok(())
            })
            .unwrap();
        assert_eq!(fixture.live(), sign_in("b"));
        assert_eq!(kept.unwrap().credentials["trustedDeviceToken"], "a-device");
        let (credentials, _) = fixture.terminal.read_credentials().unwrap();
        assert_eq!(credentials["mcpOAuth"]["server"], "secret");
        let config = read_object(&fixture.terminal.config).unwrap().unwrap();
        assert_eq!(config["numStartups"], 3);
        assert!(!config.contains_key("modelAccessCache"));
        assert!(!fixture.terminal.dir.join(".oauth_refresh.lock").exists());
        assert!(!with_suffix(&fixture.terminal.dir, ".lock").exists());
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sign_in_too_large_for_the_keychain_is_noticed_before_it_is_taken_out() {
        // The other entries alone fit, but not together with a sign-in.
        let mut sign_in = sign_in("a").credentials;
        sign_in["claudeAiOauth"]["accessToken"] = json!("x".repeat(500));
        let mut stored = Map::new();
        stored.insert("mcpOAuth".into(), json!("y".repeat(1500)));
        assert!(check_size(&stored, true).is_ok());
        let both = with_sign_in(stored, &sign_in);
        assert!(check_size(&both, true).is_err());
        assert!(check_size(&both, false).is_ok());
        assert!(check_size(&sign_in, true).is_ok());
    }

    #[test]
    fn swap_stops_before_writing_when_something_is_missing() {
        let fixture = Fixture::new();
        let unsaved = fixture
            .terminal
            .swap(&fixture.root, &sign_in("b"), |_| bail!("unknown"));
        assert!(unsaved.is_err());
        let mut ownerless = sign_in("b");
        ownerless.account = None;
        assert!(fixture
            .terminal
            .swap(&fixture.root, &ownerless, |_| Ok(()))
            .is_err());
        assert_eq!(fixture.live(), sign_in("a"));
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn sign_in_with_conflicting_organizations_has_no_owner() {
        let mut mixed = sign_in("a");
        mixed
            .credentials
            .insert("organizationUuid".into(), json!("other"));
        assert_eq!(mixed.identity(), None);
    }

    #[test]
    fn failed_account_write_puts_the_tokens_back() {
        let fixture = Fixture::new();
        fixture.block(&fixture.terminal.config);
        assert!(fixture.swap_to_b().is_err());
        assert_eq!(fixture.live(), sign_in("a"));
        assert!(!has_interrupted_swap(&fixture.root));
        fixture.unblock(&fixture.terminal.config);
        fixture.swap_to_b().unwrap();
        assert_eq!(fixture.live(), sign_in("b"));
    }

    #[test]
    fn swap_cut_off_anywhere_never_mixes_two_accounts() {
        for writes in 0..=3 {
            let fixture = Fixture::new();
            fixture.crash_after(writes);
            let expected = [Some("a"), None, None, Some("b")][writes];
            assert_eq!(fixture.terminal.read().unwrap(), expected.map(sign_in));
            assert!(matches!(fixture.settle(), Interrupted::Resolved));
            assert_eq!(fixture.live(), sign_in(expected.unwrap_or("a")));
            assert!(!has_interrupted_swap(&fixture.root));
        }
    }

    #[test]
    fn signing_out_after_a_crash_settles_the_swap() {
        let fixture = Fixture::new();
        fixture.crash_after(2);
        fs::write(&fixture.terminal.config, b"{}").unwrap();
        assert!(matches!(fixture.settle(), Interrupted::Resolved));
        assert_eq!(fixture.terminal.read().unwrap(), None);
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keychain_secret_printed_as_hex_is_read_too() {
        let secret = r#"{"name":"é"}"#.as_bytes();
        let hex: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(from_security(format!("{hex}\n").as_bytes()), secret);
        assert_eq!(from_security(b"{\"a\":1}\n"), b"{\"a\":1}");
    }

    #[test]
    fn undo_leaves_newer_changes_of_claude_code_alone() {
        // A change to another part of the credentials stays.
        let fixture = Fixture::new();
        fixture.crash_after(2);
        let other = json!({ "mcpOAuth": { "server": "new" } });
        fixture
            .terminal
            .write_credentials(other.as_object().unwrap(), false)
            .unwrap();
        fixture.settle();
        assert_eq!(fixture.live(), sign_in("a"));
        let (credentials, _) = fixture.terminal.read_credentials().unwrap();
        assert_eq!(credentials["mcpOAuth"]["server"], "new");

        // Another sign-in stays as a whole, and the switch stays unresolved.
        let fixture = Fixture::new();
        let marker = fixture.crash_after(2);
        fixture.terminal.sign_in(&sign_in("c"));
        let lock = fixture.terminal.lock_config().unwrap();
        assert!(fixture.terminal.put_back(&lock, &marker).is_err());
        assert!(fixture
            .terminal
            .write_account(&lock, sign_in("b").account.as_ref(), &marker.accounts())
            .is_err());
        assert!(fixture
            .terminal
            .write_sign_in_keys(&sign_in("a").credentials, &marker)
            .is_err());
        assert_eq!(fixture.live(), sign_in("c"));
        assert!(has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn tokens_claude_code_wrote_after_the_crash_go_to_their_owner() {
        // A `claude` that still ran as a saves its refreshed tokens.
        let fixture = Fixture::new();
        fixture.crash_after(2);
        let refreshed = sign_in("a-refreshed");
        fixture
            .terminal
            .write_credentials(&refreshed.credentials, false)
            .unwrap();
        let Interrupted::AskOwner(seen) = fixture.settle() else {
            panic!("the owner is not known yet");
        };
        let resolve = |who| {
            fixture
                .terminal
                .resolve_interrupted_swap(&fixture.root, &seen, &owner(who))
                .unwrap()
        };
        assert!(!resolve("stranger"));
        assert!(has_interrupted_swap(&fixture.root));
        assert!(resolve("a"));
        assert_eq!(fixture.live().identity(), Some(owner("a")));
        assert_eq!(fixture.live().credentials, refreshed.credentials);
        assert!(!has_interrupted_swap(&fixture.root));
    }

    #[test]
    fn refreshed_tokens_never_replace_a_newer_sign_in() {
        let fixture = Fixture::new();
        let lock = fixture.terminal.lock_refresh().unwrap();
        let oauth = json!({ "accessToken": "new", "refreshToken": "new" });
        assert!(fixture
            .terminal
            .write_refreshed(&lock, "older", &oauth)
            .is_err());
        assert_eq!(fixture.live(), sign_in("a"));
        fixture
            .terminal
            .write_refreshed(&lock, "a", &oauth)
            .unwrap();
        assert_eq!(fixture.live().refresh_token().as_deref(), Some("new"));
    }

    #[test]
    fn held_lock_is_respected_and_an_abandoned_one_is_taken() {
        let fixture = Fixture::new();
        let path = fixture.terminal.dir.join("test.lock");
        let held = FolderLock::take(path.clone(), REFRESH_LOCK_STALE).unwrap();
        assert!(FolderLock::take_within(path.clone(), REFRESH_LOCK_STALE, Duration::ZERO).is_err());
        std::thread::sleep(Duration::from_millis(20));
        let taken = FolderLock::take_within(path.clone(), Duration::from_millis(5), Duration::ZERO);
        assert!(taken.is_ok());
        // The one it was taken from does not give it away.
        drop(held);
        assert!(path.exists());
        drop(taken);
        assert!(!path.exists());

        // An abandoned one that cannot be removed is not waited for forever.
        fs::create_dir_all(path.join("file")).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let wait = Duration::from_millis(5);
        assert!(FolderLock::take_within(path, wait, wait).is_err());
    }

    #[test]
    fn busy_settings_stop_a_swap_before_the_tokens_change() {
        let fixture = Fixture::new();
        let busy = fixture.terminal.lock_config().unwrap();
        let looks = std::thread::scope(|scope| {
            let swap = scope.spawn(|| fixture.swap_to_b());
            std::thread::sleep(Duration::from_millis(300));
            let looks = (fixture.live(), has_interrupted_swap(&fixture.root));
            drop(busy);
            swap.join().unwrap().unwrap();
            looks
        });
        assert_eq!(looks, (sign_in("a"), false));
        assert_eq!(fixture.live(), sign_in("b"));
    }

    #[test]
    fn unreadable_sign_in_is_not_repeated_in_the_error() {
        let fixture = Fixture::new();
        // Encoded twice, the whole sign-in is one unexpected string.
        let twice = json!(json!({ "claudeAiOauth": { "accessToken": "secret" } }).to_string());
        fs::write(fixture.terminal.credentials_file(), twice.to_string()).unwrap();
        let error = fixture.terminal.read().unwrap_err();
        assert!(!format!("{error:#}").contains("secret"));
    }

    #[test]
    fn sign_in_without_all_its_tokens_is_not_complete() {
        assert!(sign_in("a").is_complete());
        for key in ["accessToken", "refreshToken"] {
            let mut partial = sign_in("a");
            partial.credentials["claudeAiOauth"]
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(!partial.is_complete());
        }
        let mut empty = sign_in("a");
        empty.credentials["claudeAiOauth"] = json!({});
        assert!(empty.oauth().is_none());
    }
}
