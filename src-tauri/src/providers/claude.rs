//! Claude Desktop & Claude Code accounts: discovery, switching, quota & warmup

pub mod auto;
mod chats;
mod desktop;
mod terminal;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::auth::get_config_dir;
use crate::auto_warmup::now_ms;
use crate::providers::storage::{
    check_account_id, claim_accounts, find_account, get_provider_account, load_provider_accounts,
    parse_private, unique_account_name, update_provider_store, write_private_file,
};
use crate::providers::types::{
    KillProviderProcessesResult, ProviderAccountInfo, ProviderAccountsStore, ProviderCredentials,
    ProviderKind, ProviderProcessInfo, ProviderStoredAccount, SignInState, WarmupOutcome,
};
use crate::types::{AccountResetCredit, AccountResetCredits, UsageInfo, UsageWindow};
use desktop::Desktop;
pub use terminal::SignIn;
use terminal::{Interrupted, Terminal};

const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_OAUTH_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// `cedar_ember` asks for the resets the account holds. Claude may answer that this
/// app is not `eligible` for them (`ineligible_reason: "surface"`); then none show.
const CLAUDE_USAGE_URL: &str =
    "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";
const CLAUDE_MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";
const CLAUDE_OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";
const USER_AGENT: &str = concat!("codex-switcher/", env!("CARGO_PKG_VERSION"));
/// The second model is only tried when the first one no longer exists.
const CLAUDE_WARMUP_MODELS: &[&str] = &["claude-haiku-4-5-20251001", "claude-haiku-5-5"];
/// Seen with a Pro account in December 2026: "hi" with an answer of one token was
/// accepted, but did not open the 5h window. This message did.
const CLAUDE_WARMUP_MESSAGE: &str = "Say hello and tell me in one sentence what you can help with.";
const CLAUDE_WARMUP_MAX_TOKENS: u32 = 64;
/// When the quota is read after a warm-up. A new window shows up within seconds.
const WARMUP_CHECKS: [Duration; 3] = [
    Duration::from_secs(3),
    Duration::from_secs(7),
    Duration::from_secs(20),
];
const UNNAMED_ACCOUNT: &str = "Claude account";
/// `/login` writes the account and its tokens one after the other, so a new
/// terminal sign-in is used once it looks the same after this pause.
const TERMINAL_SETTLE: Duration = Duration::from_secs(2);
/// Claude keeps new cookies in memory for up to 30 seconds and does not save
/// them when it quits. The rest allows for a busy computer.
const COOKIE_COMMIT: Duration = Duration::from_secs(35);

/// Sign-ins kept per account until Claude names their owner. More than one or
/// two only come up when it cannot be asked for days.
const MAX_UNCONFIRMED: usize = 5;

/// Held while sign-ins are read, refreshed or swapped.
static SIGN_IN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Hash of the terminal sign-in seen last.
static SEEN_TERMINAL: Mutex<Option<String>> = Mutex::new(None);
/// Claude Desktop's account at the last look, and when it changed since the first.
static SEEN_DESKTOP: Mutex<Option<(Option<String>, Option<SystemTime>)>> = Mutex::new(None);
/// Tokens Claude could not name an owner for, by their hash, and when to ask
/// again; never for ones it does not accept.
static UNNAMED: LazyLock<Mutex<HashMap<String, Option<Instant>>>> = LazyLock::new(Default::default);
/// Whose token it is, by the token's hash.
static VERIFIED: LazyLock<Mutex<HashMap<String, Identity>>> = LazyLock::new(Default::default);
/// When each account's quota was last asked for, whatever came of it.
static QUOTA_ASKED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
static LAST_QUOTA: LazyLock<Mutex<HashMap<String, (Instant, Quota)>>> =
    LazyLock::new(Default::default);
/// When the last warm-up of an account finished, and how.
type WarmupSlot = Option<(Instant, Result<WarmupOutcome, String>)>;
static WARMUPS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<WarmupSlot>>>>> =
    LazyLock::new(Default::default);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A Claude user can belong to several organizations, each with its own plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub account: String,
    pub org: String,
}

impl Identity {
    fn from_oauth_account(account: &Value) -> Option<Self> {
        Some(Self {
            account: text_field(account, "accountUuid")?,
            org: text_field(account, "organizationUuid")?,
        })
    }

    fn of(account: &ProviderStoredAccount) -> Option<Self> {
        let ProviderCredentials::Claude {
            account_uuid,
            organization_uuid,
            ..
        } = &account.credentials;
        Some(Self {
            account: account_uuid.clone(),
            org: organization_uuid.clone(),
        })
    }

    fn key(&self) -> String {
        format!("{}:{}", self.account, self.org)
    }
}

fn match_account(store: &ProviderAccountsStore, identity: &Identity) -> Option<usize> {
    store
        .accounts
        .iter()
        .position(|account| Identity::of(account).as_ref() == Some(identity))
}

fn desktop_profile_dir(account_id: &str) -> Result<PathBuf> {
    check_account_id(account_id)?;
    Ok(get_config_dir()?
        .join("claude_desktop_profiles")
        .join(account_id))
}

/// What a look at one of Claude's sign-ins showed.
#[derive(Debug, Clone, PartialEq)]
enum Seen<T> {
    SignedOut,
    Found(T),
    /// Not to be mistaken for signed out: nothing may be concluded from it.
    Unclear(String),
}

impl<T> Seen<T> {
    fn found(&self) -> Option<&T> {
        match self {
            Seen::Found(value) => Some(value),
            _ => None,
        }
    }

    fn of(result: Result<Option<T>>) -> Self {
        match result {
            Ok(Some(value)) => Seen::Found(value),
            Ok(None) => Seen::SignedOut,
            Err(error) => Seen::Unclear(format!("{error:#}")),
        }
    }
}

/// Who is signed in right now.
struct Live {
    desktop: Seen<Identity>,
    desktop_plan: Option<String>,
    terminal: Seen<SignIn>,
}

impl Live {
    fn terminal_identity(&self) -> Option<Identity> {
        self.terminal.found()?.identity()
    }
}

fn read_live() -> Live {
    let desktop = Seen::of(read_live_desktop());
    let desktop_plan = desktop.found().and_then(|_| {
        let tokens = Desktop::locate()?.tokens().ok()?;
        tokens.into_iter().find_map(|token| token.plan)
    });
    Live {
        desktop,
        desktop_plan,
        terminal: Seen::of(read_live_terminal()),
    }
}

fn read_live_desktop() -> Result<Option<Identity>> {
    let Some(desktop) = Desktop::locate() else {
        return Ok(None);
    };
    desktop.recover_interrupted_swap(&get_config_dir()?, &desktop_is_closed)?;
    let identity = desktop.identity()?;
    let account = identity.as_ref().map(|identity| identity.account.clone());
    let mut seen = lock(&SEEN_DESKTOP);
    let changed_at = match seen.as_ref() {
        Some((before, at)) if *before == account => *at,
        Some(_) => account.is_some().then(SystemTime::now),
        None => None,
    };
    *seen = Some((account, changed_at));
    Ok(identity)
}

fn read_live_terminal() -> Result<Option<SignIn>> {
    if terminal::has_interrupted_swap(&get_config_dir()?) {
        bail!("A switch of Claude Code was interrupted. Run claude in a terminal and use /login");
    }
    let sign_in = read_settled_terminal(&Terminal::locate()?)?;
    if let Some(sign_in) = &sign_in {
        if !sign_in.is_complete() {
            bail!("Claude Code's sign-in is not complete, or does not say for certain whose it is");
        }
        let owner = sign_in.access_token().and_then(|token| known_owner(&token));
        if owner.is_some() && owner != sign_in.identity() {
            bail!("Claude Code holds the sign-in of another account than it says. Run claude in a terminal and use /login");
        }
    }
    Ok(sign_in)
}

/// Finish a terminal switch that was cut off. When Claude Code went on with it,
/// Claude has to say whose tokens it holds now.
async fn settle_terminal_swap() -> Result<()> {
    let settled = blocking(|| Terminal::locate()?.settle_interrupted_swap(&get_config_dir()?));
    let Interrupted::AskOwner(seen) = settled.await? else {
        return Ok(());
    };
    let Some(token) = seen.access_token() else {
        return Ok(());
    };
    let Some(profile) = fetch_profile(&http_client(), &token).await? else {
        return Ok(());
    };
    blocking(move || {
        Terminal::locate()?.resolve_interrupted_swap(&get_config_dir()?, &seen, &profile.identity)
    })
    .await?;
    Ok(())
}

fn read_settled_terminal(terminal: &Terminal) -> Result<Option<SignIn>> {
    let fingerprint = |sign_in: &Option<SignIn>| {
        let sign_in = sign_in.as_ref()?;
        let whole = json!([sign_in.credentials, sign_in.account]);
        Some(sha256_hex(whole.to_string().as_bytes()))
    };
    let mut current = terminal.read()?;
    let mut seen = lock(&SEEN_TERMINAL);
    if fingerprint(&current) != *seen {
        std::thread::sleep(TERMINAL_SETTLE);
        let again = terminal.read()?;
        if again != current {
            bail!("Claude Code is changing its sign-in, try again in a moment");
        }
        current = again;
        *seen = fingerprint(&current);
    }
    Ok(current)
}

/// Add signed-in accounts that are not saved yet and keep the saved terminal
/// sign-in current: a refresh uses up the previous tokens.
fn record_live(store: &mut ProviderAccountsStore, live: &Live) {
    if let Some(identity) = live.desktop.found() {
        if let Some(account) = upsert(store, identity, None) {
            fill_plan(account, live.desktop_plan.clone());
        }
    }
    if let (Some(sign_in), Some(identity)) = (live.terminal.found(), live.terminal_identity()) {
        upsert(store, &identity, Some(sign_in));
    }
}

/// The plan noted next to a token is the one from when it was issued, so it only
/// counts until Claude says the current one.
fn fill_plan(account: &mut ProviderStoredAccount, noted: Option<String>) {
    account.plan_type = account.plan_type.take().or(noted);
}

/// Note that the account is signed in to Claude Desktop, or in the terminal when
/// there is a `sign_in`. Returns `None` for an account the user removed.
fn upsert<'a>(
    store: &'a mut ProviderAccountsStore,
    identity: &Identity,
    sign_in: Option<&SignIn>,
) -> Option<&'a mut ProviderStoredAccount> {
    let index = match match_account(store, identity) {
        Some(index) => index,
        None if store.dismissed.contains(&identity.key()) => return None,
        None => {
            let mut account = ProviderStoredAccount::new(
                ProviderKind::Claude,
                String::new(),
                extract_email(sign_in.and_then(|sign_in| sign_in.account.as_ref())),
                None,
                ProviderCredentials::Claude {
                    terminal: None,
                    oauth_account: None,
                    unconfirmed: Vec::new(),
                    is_unproven: false,
                    desktop: false,
                    account_uuid: identity.account.clone(),
                    organization_uuid: identity.org.clone(),
                    spent_refresh_tokens: Vec::new(),
                },
            );
            account.name = unique_account_name(store, &account.name);
            store.accounts.push(account);
            store.accounts.len() - 1
        }
    };
    if let Some(token) = sign_in.and_then(SignIn::refresh_token) {
        // Seen under another name before, when `/login` was only half done.
        // Kept twice, it would be used up for one behind the other's back.
        for (other, account) in store.accounts.iter_mut().enumerate() {
            let ProviderCredentials::Claude { unconfirmed, .. } = &mut account.credentials;
            if other != index {
                unconfirmed.retain(|other| other.refresh_token().as_ref() != Some(&token));
            }
        }
    }
    if let Some(email) = sign_in.and_then(|sign_in| extract_email(sign_in.account.as_ref())) {
        add_email(store, index, email);
    }
    let account = &mut store.accounts[index];
    let ProviderCredentials::Claude {
        terminal,
        oauth_account,
        unconfirmed,
        is_unproven,
        desktop,
        spent_refresh_tokens,
        ..
    } = &mut account.credentials;
    match sign_in {
        None => *desktop = true,
        Some(sign_in) if is_spent(spent_refresh_tokens, sign_in) => {}
        Some(sign_in) => {
            // Claude Code writes the tokens and their owner one after the other,
            // so new tokens may still be another account's than the one named.
            let token = sign_in.access_token();
            let saved = terminal
                .as_ref()
                .and_then(|saved| text_field(saved.get("claudeAiOauth")?, "accessToken"));
            let saved_refresh_token = terminal
                .as_ref()
                .and_then(|saved| text_field(saved.get("claudeAiOauth")?, "refreshToken"));
            let plan = extract_plan(sign_in.oauth());
            if (token.is_some() && token == saved)
                || token.and_then(|token| known_owner(&token)).as_ref() == Some(identity)
            {
                *terminal = Some(sign_in.credentials.clone());
                *oauth_account = sign_in.account.clone();
                spent_refresh_tokens.clear();
                // Seen again, a refused refresh token is still a refused one.
                *is_unproven &= sign_in.refresh_token() == saved_refresh_token;
                unconfirmed.retain(|other| !has_same_tokens(other, sign_in));
                mark_outdated(unconfirmed);
            } else {
                add_unconfirmed(unconfirmed, sign_in.clone());
            }
            fill_plan(account, plan);
        }
    }
    Some(account)
}

/// Claude Desktop does not say the email, so it can come later than the account.
fn add_email(store: &mut ProviderAccountsStore, index: usize, email: String) {
    let account = &mut store.accounts[index];
    let email = account.email.get_or_insert(email).clone();
    if has_made_up_name(account) {
        store.accounts[index].name = unique_account_name(store, &email);
    }
}

fn has_made_up_name(account: &ProviderStoredAccount) -> bool {
    !account.is_name_chosen && is_placeholder(&account.name)
}

/// "Claude account" or "Claude account (2)", but not a name that only starts so.
fn is_placeholder(name: &str) -> bool {
    name.strip_prefix(UNNAMED_ACCOUNT).is_some_and(|rest| {
        let number = rest
            .strip_prefix(" (")
            .and_then(|rest| rest.strip_suffix(')'));
        let is_generated = |number: &str| {
            number
                .parse::<u32>()
                .is_ok_and(|parsed| parsed >= 2 && parsed.to_string() == number)
        };
        rest.is_empty() || number.is_some_and(is_generated)
    })
}

fn add_unconfirmed(unconfirmed: &mut Vec<SignIn>, sign_in: SignIn) {
    if unconfirmed
        .iter()
        .any(|other| has_same_tokens(other, &sign_in))
    {
        return;
    }
    if unconfirmed.len() == MAX_UNCONFIRMED {
        unconfirmed.remove(0);
    }
    unconfirmed.push(sign_in);
}

fn has_same_tokens(one: &SignIn, other: &SignIn) -> bool {
    one.access_token() == other.access_token() && one.refresh_token() == other.refresh_token()
}

/// Stands in for the end of a sign-in that is older than the confirmed one.
const OUTDATED: i64 = -1;

/// These were seen before a sign-in that is confirmed now. Claude Code may have
/// renewed them to it, so only a renewal can show that they are still of use.
fn mark_outdated(unconfirmed: &mut [SignIn]) {
    for sign_in in unconfirmed {
        if let Some(oauth) = sign_in.credentials.get_mut("claudeAiOauth") {
            oauth["expiresAt"] = json!(OUTDATED);
        }
    }
}

/// Whether the owner of `token` settles this sign-in. For an outdated one only
/// that of its renewed token does.
fn is_waiting_with(sign_in: &SignIn, token: &str) -> bool {
    !is_outdated(sign_in) && sign_in.access_token().as_deref() == Some(token)
}

fn is_outdated(sign_in: &SignIn) -> bool {
    expires_at(sign_in.oauth()) == OUTDATED
}

fn is_spent(spent: &[String], sign_in: &SignIn) -> bool {
    sign_in
        .refresh_token()
        .is_some_and(|token| spent.contains(&sha256_hex(token.as_bytes())))
}

/// The newer tokens for a terminal sign-in this app used up but could not
/// replace at that time.
fn pending_refresh(store: &ProviderAccountsStore, sign_in: &SignIn) -> Option<Value> {
    let account = &store.accounts[match_account(store, &sign_in.identity()?)?];
    match &account.credentials {
        ProviderCredentials::Claude {
            spent_refresh_tokens,
            ..
        } if is_spent(spent_refresh_tokens, sign_in) => latest_oauth(account).cloned(),
        _ => None,
    }
}

/// Only tokens Claude confirmed get there. Until then Claude Code has to do with
/// the ones that no longer work, or it could go on as somebody else.
fn give_pending_refresh(
    terminal: &Terminal,
    store: &ProviderAccountsStore,
    sign_in: &SignIn,
) -> Result<bool> {
    let account = sign_in
        .identity()
        .and_then(|identity| match_account(store, &identity))
        .map(|index| &store.accounts[index])
        // One that is newer than the confirmed one may be what it was renewed to.
        .filter(|account| is_proven(account));
    let (Some(oauth), Some(replaces)) =
        (account.and_then(confirmed_oauth), sign_in.refresh_token())
    else {
        return Ok(false);
    };
    let is_newer = pending_refresh(store, sign_in).is_some()
        && text_field(oauth, "refreshToken").is_some_and(|token| token != replaces);
    if !is_newer {
        return Ok(false);
    }
    let oauth = oauth.clone();
    terminal.write_refreshed(&terminal.lock_refresh()?, &replaces, &oauth)?;
    Ok(true)
}

/// Look at the sign-ins on this computer and bring the saved accounts up to date.
fn look() -> Result<Live> {
    let live = read_live();
    for (side, reason) in [
        ("Desktop", unclear_reason(&live.desktop)),
        ("Code", unclear_reason(&live.terminal)),
    ] {
        if let Some(reason) = reason {
            eprintln!("[Claude] Could not tell who is signed in to Claude {side}: {reason}");
        }
    }
    update_provider_store(ProviderKind::Claude, |store| {
        record_live(store, &live);
        Ok(())
    })?;
    Ok(live)
}

/// Ask Claude whose the unconfirmed sign-ins are, as far as their tokens still
/// work. Returns whether it named an owner.
async fn confirm_sign_ins() -> Result<bool> {
    const PAUSE: Duration = Duration::from_secs(60);
    let now = Utc::now().timestamp_millis();
    let mut is_named = false;
    for account in load_provider_accounts(ProviderKind::Claude)?.accounts {
        for sign_in in unconfirmed(&account) {
            let Some(token) = sign_in.access_token() else {
                continue;
            };
            let hash = sha256_hex(token.as_bytes());
            let has_to_wait = lock(&UNNAMED)
                .get(&hash)
                .is_some_and(|again_at| again_at.is_none_or(|at| at > Instant::now()));
            if expires_at(sign_in.oauth()) <= now || has_to_wait {
                continue;
            }
            let result = verify_token(&http_client(), &account, &token).await;
            if known_owner(&token).is_some() {
                lock(&UNNAMED).remove(&hash);
                is_named = true;
                continue;
            }
            let again_at = result.is_err().then(|| Instant::now() + PAUSE);
            lock(&UNNAMED).insert(hash, again_at);
            if let Err(error) = result {
                eprintln!("[Claude] Could not check whose a new sign-in is yet: {error:#}");
                let is_offline = |cause: &reqwest::Error| cause.is_connect() || cause.is_timeout();
                if error
                    .chain()
                    .any(|cause| cause.downcast_ref().is_some_and(is_offline))
                {
                    // Offline: the others would only wait for the same.
                    return Ok(is_named);
                }
            }
        }
    }
    Ok(is_named)
}

/// Whether Claude can only name the owner of an unconfirmed sign-in once it is
/// renewed. While its token works, asking again later is enough.
fn needs_renewal(sign_in: &SignIn) -> bool {
    let is_refused = sign_in.access_token().is_none_or(|token| {
        matches!(
            lock(&UNNAMED).get(&sha256_hex(token.as_bytes())),
            Some(None)
        )
    });
    is_refused || expires_at(sign_in.oauth()) <= Utc::now().timestamp_millis() + 60_000
}

/// The account's newest sign-in turned out to be another one's or used up, and
/// no longer stands in the way of the one before it.
#[derive(Debug)]
struct SetAside(String);

impl std::fmt::Display for SetAside {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SetAside {}

/// Before Claude Code is signed in with an account: renew its sign-ins of which
/// only that shows whose they are. Claude Code uses another account then.
async fn prove_sign_in(account_id: &str) -> Result<()> {
    for _ in 0..=MAX_UNCONFIRMED {
        let account = get_provider_account(ProviderKind::Claude, account_id)?
            .with_context(|| format!("Account not found: {account_id}"))?;
        if is_proven(&account) {
            break;
        }
        let Err(error) = refresh_terminal(&http_client(), &account, false, &[]).await else {
            continue;
        };
        let newest = |account: &ProviderStoredAccount| {
            latest_oauth(account).and_then(|oauth| text_field(oauth, "refreshToken"))
        };
        let after = get_provider_account(ProviderKind::Claude, account_id)?;
        let has_another = after.is_some_and(|after| newest(&after) != newest(&account));
        if !error.is::<SetAside>() || !has_another {
            return Err(error);
        }
    }
    Ok(())
}

/// Whether Claude Code can be signed in with the account's saved sign-in.
fn is_proven(account: &ProviderStoredAccount) -> bool {
    unconfirmed(account).iter().all(is_outdated) && !is_unproven(account)
}

fn is_unproven(account: &ProviderStoredAccount) -> bool {
    let ProviderCredentials::Claude { is_unproven, .. } = &account.credentials;
    *is_unproven
}

fn unclear_reason<T>(seen: &Seen<T>) -> Option<&str> {
    match seen {
        Seen::Unclear(reason) => Some(reason),
        _ => None,
    }
}

/// `look`, after what an interrupted switch left was settled, and with the
/// owners of new sign-ins confirmed.
async fn observe() -> Result<Live> {
    claim_accounts()?;
    if let Err(error) = settle_terminal_swap().await {
        eprintln!("[Claude] Could not resolve an interrupted switch: {error:#}");
    }
    let mut live = blocking(look).await?;
    let is_named = confirm_sign_ins().await?;
    blocking(move || {
        let mut has_changed = is_named;
        if let Some(sign_in) = live.terminal.found() {
            let store = load_provider_accounts(ProviderKind::Claude)?;
            match give_pending_refresh(&Terminal::locate()?, &store, sign_in) {
                Ok(is_given) => has_changed |= is_given,
                // Tried again on the next look; the newer tokens stay saved here.
                Err(error) => eprintln!("[Claude] Claude Code still has old tokens: {error:#}"),
            }
        }
        if has_changed {
            live.terminal = Seen::of(read_live_terminal());
        }
        Ok(live)
    })
    .await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .context("Claude task failed")?
}

pub async fn list_accounts() -> Result<Vec<ProviderAccountInfo>> {
    let _guard = SIGN_IN_LOCK.lock().await;
    let live = observe().await?;
    blocking(move || {
        let store = load_provider_accounts(ProviderKind::Claude)?;
        Ok(store
            .accounts
            .iter()
            .map(|account| account_info(account, &live))
            .collect())
    })
    .await
}

fn account_info(account: &ProviderStoredAccount, live: &Live) -> ProviderAccountInfo {
    let mut info = ProviderAccountInfo::from_stored(account, None);
    info.is_name_missing = account.email.is_none() && has_made_up_name(account);
    let (
        ProviderCredentials::Claude {
            terminal,
            unconfirmed,
            desktop,
            ..
        },
        Some(identity),
    ) = (&account.credentials, Identity::of(account))
    else {
        return info;
    };
    if *desktop {
        info.desktop = Some(match &live.desktop {
            Seen::Unclear(_) => SignInState::Unknown,
            Seen::Found(active) if *active == identity => SignInState::Active,
            _ if desktop_profile_dir(&account.id)
                .is_ok_and(|dir| desktop::has_saved_profile(&identity, &dir)) =>
            {
                SignInState::Saved
            }
            _ => SignInState::Missing,
        });
    }
    if terminal.is_some() || !unconfirmed.is_empty() {
        info.terminal = Some(match &live.terminal {
            Seen::Unclear(_) => SignInState::Unknown,
            _ if live.terminal_identity().as_ref() == Some(&identity) => SignInState::Active,
            _ => SignInState::Saved,
        });
    }
    // Active once there is nothing left to switch.
    let sides = [info.desktop, info.terminal];
    info.is_active = sides.contains(&Some(SignInState::Active))
        && !sides.contains(&Some(SignInState::Saved))
        && !sides.contains(&Some(SignInState::Unknown));
    info
}

/// Save the signed-in accounts, also ones the user removed before. After a new
/// sign-in to Claude Desktop, `name` must not end up on the terminal's account.
pub async fn import_current_account(
    name: String,
    is_desktop_expected: bool,
) -> Result<ProviderAccountInfo> {
    let _guard = SIGN_IN_LOCK.lock().await;
    let live = observe().await?;
    blocking(move || {
        if let Some(reason) = unclear_reason(&live.desktop) {
            bail!("{reason}");
        }
        if is_desktop_expected && live.desktop.found().is_none() {
            bail!("Claude Desktop is not signed in yet. Sign in there, then try again");
        }
        let terminal = live.terminal_identity();
        let known: Vec<Identity> = live
            .desktop
            .found()
            .cloned()
            .into_iter()
            .chain(terminal)
            .collect();
        let Some(identity) = known.first() else {
            match unclear_reason(&live.terminal) {
                Some(reason) => bail!("{reason}"),
                None => bail!("No signed-in Claude Desktop or Claude Code account found"),
            }
        };
        update_provider_store(ProviderKind::Claude, |store| {
            store
                .dismissed
                .retain(|key| known.iter().all(|identity| identity.key() != *key));
            record_live(store, &live);
            let index = match_account(store, identity).context("Could not save the account")?;
            rename_if_given(store, index, &name);
            Ok(account_info(&store.accounts[index], &live))
        })
    })
    .await
}

fn rename_if_given(store: &mut ProviderAccountsStore, index: usize, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    if store.accounts[index].name != name {
        store.accounts[index].name = unique_account_name(store, name);
    }
    store.accounts[index].is_name_chosen = true;
}

/// The sign-in is renewed right away: only that shows that it works and whose it
/// is. The copy in the file is of no use afterwards.
pub async fn import_from_file(path: &str, name: String) -> Result<ProviderAccountInfo> {
    let raw = fs::read(path).with_context(|| format!("Failed to read {path}"))?;
    let file: Value = parse_private(&raw).with_context(|| format!("Invalid JSON in {path}"))?;
    let (mut oauth, token, refresh_token) = tokens_in_file(&file)?;
    let client = http_client();

    let _guard = SIGN_IN_LOCK.lock().await;
    let live = observe().await?;
    // Asked first, so that nothing is used up when Claude cannot name an owner.
    // For an expired token the file has to say where the sign-in can wait.
    let named = match fetch_profile(&client, &token).await? {
        Some(profile) => profile,
        None => Profile {
            identity: file
                .get("oauthAccount")
                .and_then(Identity::from_oauth_account)
                .context("The sign-in in this file has expired, and the file does not say whose it is. Sign in with that account instead")?,
            email: None,
            plan: None,
        },
    };
    // Claude Code's own sign-in would take the place of the imported one on the
    // next look, and may even be the same.
    if let Some(reason) = unclear_reason(&live.terminal) {
        bail!("{reason}");
    }
    if live.terminal_identity().as_ref() == Some(&named.identity)
        || is_used_by_claude_code(&refresh_token, Some(&named.identity)).await?
    {
        bail!("Claude Code is signed in with this account right now, so there is nothing to import. Save the current session instead");
    }
    let token = request_renewal(&client, &mut oauth).await?;

    let account = update_provider_store(ProviderKind::Claude, |store| {
        store.dismissed.retain(|key| *key != named.identity.key());
        save_import(store, &named, &oauth, &refresh_token)
    })?;
    let is_accepted = verify_token(&client, &account, &token)
        .await
        .context("The sign-in was added, but Claude could not say yet whose it is")?;
    if !is_accepted && known_owner(&token).is_none() {
        bail!("The sign-in was added, but Claude did not accept it yet when asked whose it is. It is checked again before it is used");
    }
    if !is_accepted {
        // Nothing is left of an account that was only added for this.
        update_provider_store(ProviderKind::Claude, |store| {
            store.accounts.retain(|saved| {
                let ProviderCredentials::Claude {
                    terminal,
                    unconfirmed,
                    desktop,
                    ..
                } = &saved.credentials;
                saved.id != account.id || *desktop || terminal.is_some() || !unconfirmed.is_empty()
            });
            Ok(())
        })?;
        bail!("The file mixes the sign-ins of two accounts. Sign in with that account instead");
    }
    update_provider_store(ProviderKind::Claude, |store| {
        let index = match_account(store, &named.identity).context("Could not save the account")?;
        rename_if_given(store, index, &name);
        Ok(account_info(&store.accounts[index], &live))
    })
}

/// Keep the renewed sign-in of a file until its owner is confirmed. `used_up` is
/// the refresh token it had in the file.
fn save_import(
    store: &mut ProviderAccountsStore,
    named: &Profile,
    oauth: &Value,
    used_up: &str,
) -> Result<ProviderStoredAccount> {
    for account in &mut store.accounts {
        // The file can be a copy of a sign-in that is saved here.
        let is_copy = confirmed_oauth(account)
            .and_then(|oauth| text_field(oauth, "refreshToken"))
            .is_some_and(|token| token == used_up);
        let ProviderCredentials::Claude {
            unconfirmed,
            spent_refresh_tokens,
            ..
        } = &mut account.credentials;
        unconfirmed.retain(|sign_in| sign_in.refresh_token().as_deref() != Some(used_up));
        if is_copy && text_field(oauth, "refreshToken").as_deref() != Some(used_up) {
            spent_refresh_tokens.push(sha256_hex(used_up.as_bytes()));
        }
    }
    upsert(store, &named.identity, Some(&named.sign_in(oauth)));
    let index = match_account(store, &named.identity).context("Could not save the account")?;
    Ok(store.accounts[index].clone())
}

/// The sign-in in a credentials file, and its access and refresh token.
fn tokens_in_file(file: &Value) -> Result<(Value, String, String)> {
    let oauth = file.get("claudeAiOauth").unwrap_or(file);
    let token = text_field(oauth, "accessToken")
        .context("File does not contain valid Claude OAuth credentials")?;
    let refresh_token = text_field(oauth, "refreshToken")
        .context("The sign-in in this file has no refresh token, so it would stop working within hours. Sign in with that account instead")?;
    Ok((oauth.clone(), token, refresh_token))
}

/// Sign Claude in with this account wherever the account has a sign-in: in
/// Claude Desktop, in the terminal, or in both. Returns what is left to tell.
pub async fn switch_account(account_id: String, carry_chats: bool) -> Result<Option<String>> {
    let _guard = SIGN_IN_LOCK.lock().await;
    let mut live = observe().await?;
    let account = get_provider_account(ProviderKind::Claude, &account_id)?
        .with_context(|| format!("Account not found: {account_id}"))?;
    let mut unusable = None;
    if !is_proven(&account)
        && !matches!(live.terminal, Seen::Unclear(_))
        && live.terminal_identity() != Identity::of(&account)
    {
        unusable = prove_sign_in(&account_id).await.err();
        live = observe().await?;
    }
    blocking(move || {
        let store = load_provider_accounts(ProviderKind::Claude)?;
        let account = store
            .accounts
            .iter()
            .find(|account| account.id == account_id)
            .with_context(|| format!("Account not found: {account_id}"))?;
        let info = account_info(account, &live);
        let mut done = Vec::new();
        let mut problems = Vec::new();

        match (info.desktop, &live.desktop) {
            (Some(SignInState::Saved), _) => {
                let desktop = swap_desktop(&store, &live, Some(account))?;
                done.push("Claude Desktop");
                if let Some(target) = Identity::of(account).filter(|_| carry_chats) {
                    let accounts: Vec<Identity> =
                        store.accounts.iter().filter_map(Identity::of).collect();
                    // The account is switched all the same.
                    if let Err(error) = chats::carry_over(
                        &desktop.sessions_dir(),
                        &accounts,
                        &target,
                        &desktop_is_closed,
                    ) {
                        problems.push(format!(
                            "Not all Claude Code chats were carried over: {error:#}"
                        ));
                    }
                }
            }
            (Some(SignInState::Missing), _) => problems.push(
                "Claude Desktop has no saved sign-in for this account, sign in there once"
                    .to_string(),
            ),
            (Some(SignInState::Unknown), Seen::Unclear(reason)) => {
                if reason.contains(desktop::QUIT_CLAUDE) && !desktop_is_closed() {
                    bail!(desktop::RUNNING);
                }
                bail!("{reason}");
            }
            _ => {}
        }
        match (info.terminal, &live.terminal) {
            _ if unusable.is_some() => {
                problems.extend(unusable.map(|error| {
                    format!("Claude Code in the terminal was not switched: {error:#}")
                }))
            }
            (Some(SignInState::Saved), _) => match swap_terminal(account) {
                Ok(()) => done.push("Claude Code"),
                Err(error) => problems.push(format!(
                    "Claude Code in the terminal was not switched: {error:#}"
                )),
            },
            (Some(SignInState::Unknown), Seen::Unclear(reason)) => problems.push(reason.clone()),
            _ => {}
        }
        let is_active = [info.desktop, info.terminal].contains(&Some(SignInState::Active));
        if done.is_empty() && problems.is_empty() && !is_active {
            bail!(NO_SIGN_IN);
        }
        if done.is_empty() && !problems.is_empty() {
            bail!("{}", problems.join(". "));
        }
        update_provider_store(ProviderKind::Claude, |store| {
            find_account(store, &account_id)?.last_used_at = Some(Utc::now());
            Ok(())
        })?;
        Ok((!problems.is_empty())
            .then(|| format!("{} switched. {}", done.join(" and "), problems.join(". "))))
    })
    .await
}

/// Sign Claude Desktop out locally, so that another account can sign in. The
/// saved sign-ins stay valid, and the terminal is left alone.
pub async fn clear_live_auth() -> Result<()> {
    if Desktop::locate().is_none() {
        bail!("Claude Desktop is not set up here. Run claude in a terminal and use /login; the account is added on its own");
    }
    let _guard = SIGN_IN_LOCK.lock().await;
    let live = observe().await?;
    blocking(move || {
        swap_desktop(&load_provider_accounts(ProviderKind::Claude)?, &live, None).map(|_| ())
    })
    .await
}

fn swap_desktop(
    store: &ProviderAccountsStore,
    live: &Live,
    target: Option<&ProviderStoredAccount>,
) -> Result<Desktop> {
    let saved_at = |account: &ProviderStoredAccount| -> Result<(Identity, PathBuf)> {
        let identity = Identity::of(account).context("Not a Claude account")?;
        Ok((identity, desktop_profile_dir(&account.id)?))
    };
    let current = match &live.desktop {
        Seen::SignedOut => None,
        Seen::Found(identity) => {
            let index = match_account(store, identity).context(
                "The account signed in to Claude Desktop is not saved here. Add it first, or its sign-in would be lost",
            )?;
            Some(saved_at(&store.accounts[index])?)
        }
        Seen::Unclear(reason) => bail!("{reason}"),
    };
    let target = target.map(saved_at).transpose()?;
    let desktop = Desktop::locate().context("Claude Desktop is not set up here")?;
    desktop.swap_sign_in(
        &get_config_dir()?,
        current.as_ref().map(|(who, dir)| (who, dir.as_path())),
        target.as_ref().map(|(who, dir)| (who, dir.as_path())),
        &desktop_is_closed,
    )?;
    Ok(desktop)
}

fn swap_terminal(account: &ProviderStoredAccount) -> Result<()> {
    if !is_proven(account) {
        bail!("Claude could not be asked yet whether its newest sign-in belongs to this account, try again later");
    }
    let ProviderCredentials::Claude {
        terminal: Some(credentials),
        oauth_account,
        ..
    } = &account.credentials
    else {
        bail!("it has no saved sign-in");
    };
    let target = SignIn {
        credentials: credentials.clone(),
        account: oauth_account.clone(),
    };
    if target.identity() != Identity::of(account) {
        bail!("the saved sign-in does not belong to this account, run /login there once");
    }
    Terminal::locate()?.swap(&get_config_dir()?, &target, |current| {
        let Some(current) = current else {
            return Ok(());
        };
        let identity = current
            .identity()
            .filter(|_| current.is_complete())
            .context(
                "its current sign-in is not complete, or does not say for certain whose it is",
            )?;
        update_provider_store(ProviderKind::Claude, |store| {
            upsert(store, &identity, Some(current))
                .context("the account signed in there is not saved here, add it first")?;
            Ok(())
        })
    })
}

/// Forget an account here. Claude's own sign-ins are not touched.
pub async fn delete_account(account_id: &str) -> Result<()> {
    let _guard = SIGN_IN_LOCK.lock().await;
    if get_provider_account(ProviderKind::Claude, account_id)?.is_none() {
        bail!("Account not found: {account_id}");
    }
    // The account goes last: while it is listed, a failed removal can be repeated.
    desktop::remove_profile(&desktop_profile_dir(account_id)?)?;
    auto::forget(account_id)?;
    update_pending_warmups(|pending| pending.remove(account_id))?;
    lock(&LAST_QUOTA).remove(account_id);
    lock(&QUOTA_ASKED).remove(account_id);
    update_provider_store(ProviderKind::Claude, |store| {
        let identity = Identity::of(find_account(store, account_id)?);
        store.accounts.retain(|account| account.id != account_id);
        store
            .dismissed
            .extend(identity.map(|identity| identity.key()));
        Ok(())
    })
}

fn text_field(value: &Value, key: &str) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn extract_email(oauth_account: Option<&Value>) -> Option<String> {
    text_field(oauth_account?, "emailAddress")
}

pub fn extract_plan(claude_ai_oauth: Option<&Value>) -> Option<String> {
    let oauth = claude_ai_oauth?;
    let sub_type = oauth
        .get("subscriptionType")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let rate_tier = oauth
        .get("rateLimitTier")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    if let Some(idx) = rate_tier.find("max_") {
        let rest = &rate_tier[idx + 4..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest[digits.len()..].starts_with('x') {
            return Some(format!("max {digits}x"));
        }
    }
    sub_type
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// It is shown and logged, so nothing long or secret gets through.
fn parse_anthropic_error(body_text: &str) -> Option<String> {
    const MAX_CHARS: usize = 300;
    let val = serde_json::from_str::<Value>(body_text).ok()?;
    let error = val.get("error");
    let message = error
        .and_then(|error| text_field(error, "message"))
        .or_else(|| text_field(&val, "error_description"))?;
    let code = error
        .and_then(|error| text_field(error.get("details")?, "error_code"))
        .map(|code| format!(" ({code})"))
        .unwrap_or_default();
    let text = message + &code;
    (!text.contains("sk-ant-")).then(|| text.chars().take(MAX_CHARS).collect())
}

// ============================================================================
// Tokens
// ============================================================================

struct Profile {
    identity: Identity,
    email: Option<String>,
    plan: Option<String>,
}

impl Profile {
    /// `oauth` as Claude Code keeps it for this account.
    fn sign_in(&self, oauth: &Value) -> SignIn {
        SignIn {
            credentials: Map::from_iter([("claudeAiOauth".to_string(), oauth.clone())]),
            account: Some(json!({
                "accountUuid": self.identity.account,
                "organizationUuid": self.identity.org,
                "emailAddress": self.email,
            })),
        }
    }
}

/// Whose token it is, if Claude said so since this app was started.
fn known_owner(token: &str) -> Option<Identity> {
    lock(&VERIFIED).get(&sha256_hex(token.as_bytes())).cloned()
}

fn remember_owner(token: &str, owner: &Identity) {
    lock(&VERIFIED).insert(sha256_hex(token.as_bytes()), owner.clone());
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT)
        .build()
        .unwrap_or_default()
}

fn authorized(request: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    request
        .bearer_auth(token)
        .header("anthropic-beta", CLAUDE_OAUTH_BETA_HEADER)
}

/// Whose token it is, or `None` when it is no longer valid.
async fn fetch_profile(client: &reqwest::Client, token: &str) -> Result<Option<Profile>> {
    let response = authorized(client.get(CLAUDE_PROFILE_URL), token)
        .send()
        .await
        .context("Failed to check the Claude account")?;
    if response.status() == StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!(
            "Could not check which Claude account this is ({})",
            response.status()
        );
    }
    let body: Value = response
        .json()
        .await
        .context("Invalid Claude profile response")?;
    let id = |key: &str| text_field(body.get(key)?, "uuid");
    Ok(Some(Profile {
        identity: Identity {
            account: id("account").context("Claude did not say which account this is")?,
            org: id("organization").context("Claude did not say which organization this is")?,
        },
        email: body
            .get("account")
            .and_then(|account| text_field(account, "email")),
        plan: body.get("organization").and_then(current_plan),
    }))
}

/// The limits an account had with an earlier plan can still be noted here, so
/// they count only for the plan that comes in more than one size.
fn current_plan(organization: &Value) -> Option<String> {
    let kind = text_field(organization, "organization_type")?;
    let plan = kind.strip_prefix("claude_")?;
    let tier = organization
        .get("rate_limit_tier")
        .filter(|_| plan == "max");
    extract_plan(Some(
        &json!({ "subscriptionType": plan, "rateLimitTier": tier }),
    ))
}

/// Claude named the owner of `token`. When it is from an unconfirmed sign-in,
/// that goes to its owner now. Returns whether it was.
fn settle_unconfirmed(
    store: &mut ProviderAccountsStore,
    account_id: &str,
    token: &str,
    owner: &Profile,
) -> Result<bool> {
    let account = find_account(store, account_id)?;
    let is_owner = Identity::of(account).as_ref() == Some(&owner.identity);
    let ProviderCredentials::Claude {
        terminal,
        oauth_account,
        unconfirmed,
        is_unproven,
        ..
    } = &mut account.credentials;
    // Should there be two with other refresh tokens, the newer one counts and
    // the older one is kept for the case that it does not work.
    let Some(index) = unconfirmed
        .iter()
        .rposition(|sign_in| is_waiting_with(sign_in, token))
    else {
        return Ok(false);
    };
    let sign_in = unconfirmed.remove(index);
    if is_owner {
        mark_outdated(&mut unconfirmed[..index]);
        *is_unproven = false;
        account.plan_type = owner
            .plan
            .clone()
            .or(account.plan_type.take())
            .or_else(|| extract_plan(sign_in.oauth()));
        *terminal = Some(sign_in.credentials);
        *oauth_account = sign_in.account;
        return Ok(true);
    }
    let Some(oauth) = sign_in.oauth() else {
        return Ok(true);
    };
    let mut sign_in = owner.sign_in(oauth);
    match match_account(store, &owner.identity).map(|index| &mut store.accounts[index]) {
        // Which of the two is newer is not known, so a renewal has to show it.
        Some(account) if confirmed_oauth(account).is_some() => {
            let ProviderCredentials::Claude {
                unconfirmed,
                is_unproven,
                ..
            } = &mut account.credentials;
            *is_unproven = true;
            mark_outdated(std::slice::from_mut(&mut sign_in));
            add_unconfirmed(unconfirmed, sign_in);
        }
        _ => {
            upsert(store, &owner.identity, Some(&sign_in));
        }
    }
    Ok(true)
}

/// Check that the token belongs to the account before anything is sent with it.
/// Returns false when the token is no longer valid, or was found to be from
/// another account's sign-in.
async fn verify_token(
    client: &reqwest::Client,
    account: &ProviderStoredAccount,
    token: &str,
) -> Result<bool> {
    let is_unconfirmed = unconfirmed(account)
        .iter()
        .any(|sign_in| is_waiting_with(sign_in, token));
    let known = known_owner(token);
    if !is_unconfirmed && known.is_some() && known == Identity::of(account) {
        return Ok(true);
    }
    let Some(profile) = fetch_profile(client, token).await? else {
        return Ok(false);
    };
    remember_owner(token, &profile.identity);
    let was_unconfirmed = update_provider_store(ProviderKind::Claude, |store| {
        settle_unconfirmed(store, &account.id, token, &profile)
    })?;
    if Some(&profile.identity) != Identity::of(account).as_ref() {
        if was_unconfirmed {
            return Ok(false);
        }
        bail!("The saved Claude sign-in belongs to another account, so it was not used. Sign in with this account again");
    }
    let email = profile.email.filter(|_| account.email.is_none());
    let plan = profile
        .plan
        .filter(|plan| account.plan_type.as_ref() != Some(plan));
    if email.is_some() || plan.is_some() {
        update_provider_store(ProviderKind::Claude, |store| {
            let index = store
                .accounts
                .iter()
                .position(|other| other.id == account.id)
                .context("This account was removed meanwhile")?;
            if plan.is_some() {
                store.accounts[index].plan_type = plan;
            }
            if let Some(email) = email {
                add_email(store, index, email);
            }
            Ok(())
        })?;
    }
    Ok(true)
}

/// A token of the account that is not in `rejected`. Tokens that are still
/// valid come first; a terminal sign-in is refreshed only when there is none.
async fn find_token(
    client: &reqwest::Client,
    account_id: &str,
    rejected: &[String],
) -> Result<(ProviderStoredAccount, String)> {
    let _guard = SIGN_IN_LOCK.lock().await;
    let id = account_id.to_string();
    let live = observe().await?;
    let (account, live, tokens) = blocking(move || {
        let account = get_provider_account(ProviderKind::Claude, &id)?
            .with_context(|| format!("Account not found: {id}"))?;
        let is_live_desktop = live.desktop.found() == Identity::of(&account).as_ref();
        let tokens = account_tokens(&account, is_live_desktop);
        Ok((account, live, tokens))
    })
    .await?;
    let now = Utc::now().timestamp_millis();
    let mut desktop_error = None;
    let has_token = tokens.as_ref().is_ok_and(|tokens| !tokens.is_empty());
    let mut usable = match tokens {
        Ok(tokens) => tokens,
        Err(error) => {
            desktop_error = Some(error);
            terminal_token(&account).into_iter().collect()
        }
    };
    usable.retain(|(token, expires_at)| *expires_at > now + 60_000 && !rejected.contains(token));
    if let Some((token, _)) = usable.into_iter().max_by_key(|(_, expires_at)| *expires_at) {
        return Ok((account, token));
    }
    if latest_oauth(&account)
        .and_then(|oauth| text_field(oauth, "refreshToken"))
        .is_some()
    {
        // Claude Code may be using the same sign-in, and then it needs the new
        // tokens as well.
        if let Seen::Unclear(reason) = &live.terminal {
            bail!("This account's sign-in has to be renewed, which has to wait: {reason}");
        }
        let is_live = live.terminal_identity() == Identity::of(&account);
        return refresh_terminal(client, &account, is_live, rejected).await;
    }
    match desktop_error {
        Some(error) => Err(error),
        None => {
            let info = blocking(move || Ok(account_info(&account, &live))).await?;
            bail!(describe_run_out(&info, has_token))
        }
    }
}

const NO_SIGN_IN: &str =
    "This account has no saved sign-in any more. Sign in with it once in Claude";

/// There is nothing to warm up then, so it is not a failure.
pub const NO_CLAUDE_CODE: &str = "Claude Desktop has no Claude Code token for this account, its plan may not include Claude Code. Limits and warm-up are not available";

/// What to do about an account without a token that works or can be renewed
/// here. Only Claude Desktop can renew its own.
fn describe_run_out(info: &ProviderAccountInfo, has_token: bool) -> &'static str {
    match info.desktop {
        None | Some(SignInState::Missing) => NO_SIGN_IN,
        Some(SignInState::Active | SignInState::Saved) if !has_token => NO_CLAUDE_CODE,
        Some(_) => {
            "This account's saved sign-in has run out. Switch to it once and Claude renews it"
        }
    }
}

fn unconfirmed(account: &ProviderStoredAccount) -> &[SignIn] {
    let ProviderCredentials::Claude { unconfirmed, .. } = &account.credentials;
    unconfirmed
}

fn confirmed_oauth(account: &ProviderStoredAccount) -> Option<&Value> {
    let ProviderCredentials::Claude { terminal, .. } = &account.credentials;
    terminal.as_ref()?.get("claudeAiOauth")
}

/// The one to go on with. Older ones than the confirmed one only have a turn
/// when that does not work.
fn latest_oauth(account: &ProviderStoredAccount) -> Option<&Value> {
    let last = unconfirmed(account).last();
    let newer = unconfirmed(account)
        .iter()
        .rfind(|sign_in| !is_outdated(sign_in));
    let current = confirmed_oauth(account).filter(|_| !is_unproven(account));
    newer
        .and_then(SignIn::oauth)
        .or(current)
        .or_else(|| last.and_then(SignIn::oauth))
        .or_else(|| confirmed_oauth(account))
}

/// In milliseconds. Zero when it is not known.
fn expires_at(oauth: Option<&Value>) -> i64 {
    oauth
        .and_then(|oauth| oauth.get("expiresAt")?.as_i64())
        .unwrap_or(0)
}

/// The token and when it runs out, in milliseconds.
fn terminal_token(account: &ProviderStoredAccount) -> Option<(String, i64)> {
    let oauth = confirmed_oauth(account)?;
    Some((text_field(oauth, "accessToken")?, expires_at(Some(oauth))))
}

fn account_tokens(
    account: &ProviderStoredAccount,
    is_live_desktop: bool,
) -> Result<Vec<(String, i64)>> {
    let mut tokens: Vec<_> = terminal_token(account).into_iter().collect();
    let identity = Identity::of(account);
    if matches!(
        account.credentials,
        ProviderCredentials::Claude { desktop: true, .. }
    ) {
        let found = if is_live_desktop {
            Desktop::locate()
                .context("Claude Desktop is not set up here")?
                .tokens()?
        } else {
            let dir = desktop_profile_dir(&account.id)?;
            if identity
                .as_ref()
                .is_some_and(|identity| desktop::has_saved_profile(identity, &dir))
            {
                desktop::profile_tokens(&dir)?
            } else {
                Vec::new()
            }
        };
        tokens.extend(
            found
                .into_iter()
                .filter(|token| identity.as_ref() == Some(&token.identity))
                .map(|token| (token.token, token.expires_at)),
        );
    }
    Ok(tokens)
}

/// Refresh the saved terminal sign-in. While Claude Code itself is signed in
/// with it, its locks are held and it gets the new tokens too, because a
/// refresh uses up the old ones.
async fn refresh_terminal(
    client: &reqwest::Client,
    account: &ProviderStoredAccount,
    is_live: bool,
    rejected: &[String],
) -> Result<(ProviderStoredAccount, String)> {
    let mut oauth = latest_oauth(account)
        .cloned()
        .context("No Claude Code sign-in is saved for this account")?;
    let mut held = None;
    if is_live {
        let (current, lock) = blocking(|| {
            let terminal = Terminal::locate()?;
            let lock = terminal.lock_refresh()?;
            Ok((terminal.read()?, lock))
        })
        .await?;
        let current = current
            .filter(|sign_in| sign_in.identity() == Identity::of(account))
            .context("Claude Code changed its account meanwhile, try again")?;
        let store = load_provider_accounts(ProviderKind::Claude)?;
        // Claude Code may hold tokens this app used up before; then the ones
        // saved here are the newer ones.
        oauth = pending_refresh(&store, &current)
            .or(current.oauth().cloned())
            .context("Claude Code signed out meanwhile")?;
        if let Some(token) = text_field(&oauth, "accessToken") {
            // Claude Code refreshed it while this waited for the lock.
            if expires_at(Some(&oauth)) > Utc::now().timestamp_millis() + 60_000
                && !rejected.contains(&token)
            {
                return Ok((account.clone(), token));
            }
        }
        let replaces = current
            .refresh_token()
            .context("This Claude Code sign-in cannot be renewed")?;
        held = Some((lock, replaces));
    }

    let refresh_token =
        text_field(&oauth, "refreshToken").context("This Claude Code sign-in cannot be renewed")?;
    if unconfirmed(account).iter().any(|sign_in| {
        sign_in.refresh_token().as_ref() == Some(&refresh_token) && !needs_renewal(sign_in)
    }) {
        bail!("Claude could not be asked yet whose this account's newest sign-in is. Try again in a minute");
    }
    if !is_live {
        // Under another name it would lose its sign-in without getting a new one.
        if is_used_by_claude_code(&refresh_token, None).await? {
            bail!("Claude Code uses this sign-in under another account's name right now. Try again later");
        }
    }
    let token = match request_renewal(client, &mut oauth).await {
        Err(error) if error.is::<SetAside>() => {
            update_provider_store(ProviderKind::Claude, |store| {
                set_aside(find_account(store, &account.id)?, &refresh_token);
                Ok(())
            })?;
            return Err(error);
        }
        result => result?,
    };

    // Saved here first, together with the note that the old ones are used up:
    // whatever happens next, a later look goes on from here. Only when Claude
    // named the owner do they become this account's and go to Claude Code, whose
    // locks are held until then.
    let saved = update_provider_store(ProviderKind::Claude, |store| {
        save_refreshed(find_account(store, &account.id)?, &refresh_token, &oauth)
    })?;
    if !verify_token(client, &saved, &token).await? {
        let message =
            "The renewed sign-in belongs to another account. Sign in with this account again";
        return Err(SetAside(message.to_string()).into());
    }
    if let Some((lock, replaces)) = held {
        let written =
            blocking(move || Terminal::locate()?.write_refreshed(&lock, &replaces, &oauth)).await;
        if let Err(error) = written {
            eprintln!("[Claude] Claude Code did not get its renewed sign-in yet: {error:#}");
        }
    }
    let account = get_provider_account(ProviderKind::Claude, &account.id)?
        .with_context(|| format!("Account not found: {}", account.id))?;
    Ok((account, token))
}

/// Whether Claude Code is signed in with this refresh token, or as `named`.
async fn is_used_by_claude_code(refresh_token: &str, named: Option<&Identity>) -> Result<bool> {
    let refresh_token = refresh_token.to_string();
    let named = named.cloned();
    blocking(move || {
        let terminal = Terminal::locate()?;
        let _lock = terminal.lock_refresh()?;
        let Some(current) = terminal.read()? else {
            return Ok(false);
        };
        if named.is_some() && !current.is_complete() {
            bail!("Claude Code is changing its sign-in, try again in a moment");
        }
        Ok(current.refresh_token() == Some(refresh_token)
            || named.is_some() && current.identity() == named)
    })
    .await
}

/// Renew `oauth` in place and return its new access token. This uses up the old
/// refresh token. The error is `SetAside` when that is of no use any more.
async fn request_renewal(client: &reqwest::Client, oauth: &mut Value) -> Result<String> {
    let refresh_token =
        text_field(oauth, "refreshToken").context("This Claude Code sign-in cannot be renewed")?;
    let response = client
        .post(CLAUDE_OAUTH_TOKEN_URL)
        .json(&json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "client_id": CLAUDE_OAUTH_CLIENT_ID
        }))
        .send()
        .await
        .context("Failed to renew the Claude sign-in")?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let detail = parse_anthropic_error(&body).unwrap_or_else(|| status.to_string());
        if status == StatusCode::TOO_MANY_REQUESTS {
            bail!("Claude is limiting sign-in renewals right now: {detail}. Try again in a minute");
        }
        let message = format!("The Claude sign-in could not be renewed ({status}): {detail}. Sign in with this account again");
        if is_grant_invalid(&body) {
            return Err(SetAside(message).into());
        }
        bail!(message);
    }
    let body: Value = response
        .json()
        .await
        .context("Invalid refresh token response")?;
    let token =
        text_field(&body, "access_token").context("Refresh response missing access_token")?;
    let now = Utc::now().timestamp_millis();
    let lifetime = |key: &str| {
        body.get(key)
            .and_then(Value::as_i64)
            .map(|secs| now + secs * 1000)
    };
    let fields = oauth
        .as_object_mut()
        .context("Unknown Claude Code sign-in format")?;
    fields.insert("accessToken".into(), json!(token));
    if let Some(refresh_token) = text_field(&body, "refresh_token") {
        fields.insert("refreshToken".into(), json!(refresh_token));
    }
    let expires_at = lifetime("expires_in").unwrap_or(now + 3_600_000);
    fields.insert("expiresAt".into(), json!(expires_at));
    if let Some(expires_at) = lifetime("refresh_token_expires_in") {
        fields.insert("refreshTokenExpiresAt".into(), json!(expires_at));
    }
    Ok(token)
}

/// Only this says that a refresh token is of no use any more. Other refusals can
/// have passing reasons.
fn is_grant_invalid(body_text: &str) -> bool {
    let body = serde_json::from_str::<Value>(body_text).unwrap_or_default();
    let error = &body["error"];
    [error, &error["type"], &error["details"]["error_code"]]
        .iter()
        .any(|code| code.as_str() == Some("invalid_grant"))
}

/// Claude refused this refresh token for good. An unconfirmed sign-in is dropped,
/// unless it is the last one: then it still shows that the account is known here.
/// The confirmed one is kept too, but has to be renewed before it is used: it is
/// the refused one itself, or may be used up by a newer one.
fn set_aside(account: &mut ProviderStoredAccount, refresh_token: &str) {
    let ProviderCredentials::Claude {
        terminal,
        unconfirmed,
        is_unproven,
        ..
    } = &mut account.credentials;
    let is_it = |sign_in: &SignIn| sign_in.refresh_token().as_deref() == Some(refresh_token);
    let is_confirmed = terminal
        .as_ref()
        .and_then(|saved| text_field(saved.get("claudeAiOauth")?, "refreshToken"))
        .is_some_and(|token| token == refresh_token);
    let is_older = unconfirmed
        .iter()
        .any(|sign_in| is_it(sign_in) && is_outdated(sign_in));
    if is_confirmed || terminal.is_some() && !is_older {
        *is_unproven = true;
    }
    if terminal.is_some() || unconfirmed.len() > 1 {
        unconfirmed.retain(|sign_in| !is_it(sign_in));
    }
}

fn save_refreshed(
    account: &mut ProviderStoredAccount,
    used_up: &str,
    oauth: &Value,
) -> Result<ProviderStoredAccount> {
    let ProviderCredentials::Claude {
        terminal,
        oauth_account,
        unconfirmed,
        spent_refresh_tokens,
        ..
    } = &mut account.credentials;
    // Not every refresh hands out a new refresh token.
    if text_field(oauth, "refreshToken").as_deref() != Some(used_up) {
        spent_refresh_tokens.push(sha256_hex(used_up.as_bytes()));
    }
    let renewed = unconfirmed
        .iter()
        .position(|sign_in| sign_in.refresh_token().as_deref() == Some(used_up))
        .map(|index| unconfirmed.remove(index));
    let mut renewed = renewed.unwrap_or_else(|| SignIn {
        credentials: terminal.clone().unwrap_or_default(),
        account: oauth_account.clone(),
    });
    renewed
        .credentials
        .insert("claudeAiOauth".to_string(), oauth.clone());
    add_unconfirmed(unconfirmed, renewed);
    Ok(account.clone())
}

/// Send a request with one of the account's tokens. A token that turns out to
/// be invalid is replaced by the next one.
async fn send_as_account(
    account_id: &str,
    build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
) -> Result<(ProviderStoredAccount, reqwest::Response)> {
    const MAX_TOKENS: usize = 4;
    let client = http_client();
    let mut rejected = Vec::new();
    while rejected.len() < MAX_TOKENS {
        let (account, token) = find_token(&client, account_id, &rejected).await?;
        if verify_token(&client, &account, &token).await? {
            let response = authorized(build(&client), &token).send().await?;
            if response.status() != StatusCode::UNAUTHORIZED {
                return Ok((account, response));
            }
        }
        rejected.push(token);
    }
    bail!("Claude no longer accepts this account's sign-in. Sign in with it again")
}

// ============================================================================
// Quota & warm-up
// ============================================================================

fn parse_claude_usage_payload(
    account_id: &str,
    plan_type: Option<String>,
    body: &Value,
) -> UsageInfo {
    let parse_window = |node: Option<&Value>| -> Option<(f64, Option<i64>)> {
        let obj = node?;
        let util = obj.get("utilization").and_then(|v| v.as_f64())?;
        if !util.is_finite() {
            return None;
        }
        let reset = obj
            .get("resets_at")
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());
        Some((util.clamp(0.0, 100.0), reset))
    };

    let five_hour = parse_window(body.get("five_hour"));
    let seven_day = parse_window(body.get("seven_day"));
    let seven_day_sonnet = parse_window(body.get("seven_day_sonnet"));
    let seven_day_opus = parse_window(body.get("seven_day_opus"));

    if five_hour.is_none()
        && seven_day.is_none()
        && seven_day_sonnet.is_none()
        && seven_day_opus.is_none()
    {
        return UsageInfo::error(
            account_id.to_string(),
            "Anthropic returned no usage windows for this account (Free plan or no active subscription)."
                .to_string(),
        );
    }

    let mut windows = Vec::new();
    if let Some((used, reset)) = five_hour {
        windows.push(UsageWindow {
            id: "five_hour".to_string(),
            label: "5h limit".to_string(),
            used_percent: used,
            window_minutes: Some(300),
            resets_at: reset,
        });
    }
    if let Some((used, reset)) = seven_day {
        windows.push(UsageWindow {
            id: "seven_day".to_string(),
            label: "7d limit".to_string(),
            used_percent: used,
            window_minutes: Some(10080),
            resets_at: reset,
        });
    }
    if let Some((used, reset)) = seven_day_sonnet {
        windows.push(UsageWindow {
            id: "seven_day_sonnet".to_string(),
            label: "7d Sonnet".to_string(),
            used_percent: used,
            window_minutes: Some(10080),
            resets_at: reset,
        });
    }
    if let Some((used, reset)) = seven_day_opus {
        windows.push(UsageWindow {
            id: "seven_day_opus".to_string(),
            label: "7d Opus".to_string(),
            used_percent: used,
            window_minutes: Some(10080),
            resets_at: reset,
        });
    }

    let has_model_specific = seven_day_sonnet.is_some() || seven_day_opus.is_some();

    UsageInfo {
        account_id: account_id.to_string(),
        plan_type,
        primary_used_percent: five_hour.map(|(u, _)| u),
        primary_window_minutes: five_hour.map(|_| 300),
        primary_resets_at: five_hour.and_then(|(_, r)| r),
        secondary_used_percent: seven_day.map(|(u, _)| u),
        secondary_window_minutes: seven_day.map(|_| 10080),
        secondary_resets_at: seven_day.and_then(|(_, r)| r),
        windows: if has_model_specific {
            Some(windows)
        } else {
            None
        },
        has_credits: None,
        unlimited_credits: None,
        credits_balance: None,
        reset_credits: parse_resets(body, Utc::now()),
        error: None,
    }
}

/// The resets the account holds, also those that only work once a limit is reached.
fn parse_resets(body: &Value, now: DateTime<Utc>) -> Option<AccountResetCredits> {
    #[derive(Deserialize)]
    struct Grant {
        id: String,
        resets_left: u8,
        ends_at: Option<DateTime<Utc>>,
        #[serde(default)]
        paused: bool,
        #[serde(default)]
        gives_back_weekly: bool,
        #[serde(rename = "type")]
        kind: Option<String>,
        #[serde(default)]
        clears: Vec<String>,
    }

    let resets = body.get("cedar_ember")?;
    if resets.get("eligible")? != true {
        return None;
    }
    let mut credits = Vec::new();
    for grant in resets.get("grants")?.as_array()? {
        let Ok(grant) = Grant::deserialize(grant) else {
            continue;
        };
        if grant.paused || grant.ends_at.is_some_and(|at| at <= now) {
            continue;
        }
        let clears = |limit: &str| grant.clears.iter().any(|it| it == limit);
        let title = match grant.kind.as_deref() {
            _ if grant.gives_back_weekly => "Fable reset",
            Some("session") => "5-hour reset",
            Some("weekly") => "Weekly reset",
            Some("full") => "Full reset",
            _ => match (clears("five_hour"), clears("seven_day")) {
                (true, true) => "Full reset",
                (true, false) => "5-hour reset",
                (false, true) => "Weekly reset",
                (false, false) => "Usage reset",
            },
        };
        credits.extend((1..=grant.resets_left).map(|number| AccountResetCredit {
            id: format!("{}-{number}", grant.id),
            reset_type: "claude".to_string(),
            status: "available".to_string(),
            granted_at: None,
            expires_at: grant.ends_at.map(|at| at.to_rfc3339()),
            redeem_started_at: None,
            redeemed_at: None,
            title: Some(title.to_string()),
            description: None,
        }));
    }
    Some(AccountResetCredits {
        available_count: credits.len() as i64,
        // The card takes it from the credits, which it still has when this is over.
        next_expires_at: None,
        credits,
    })
}

/// A quota reading, and whether it can be relied on to tell that the 5h window
/// is closed.
#[derive(Clone)]
pub struct Quota {
    pub info: UsageInfo,
    pub is_session_valid: bool,
}

/// Claude reports a closed window with an explicit `null` as its reset time. A
/// missing or unreadable one says nothing.
fn is_session_valid(body: &Value) -> bool {
    let Some(session) = body.get("five_hour") else {
        return false;
    };
    let has_reset = match session.get("resets_at") {
        Some(Value::Null) => true,
        Some(Value::String(at)) => DateTime::parse_from_rfc3339(at).is_ok(),
        _ => false,
    };
    let used = session.get("utilization").and_then(Value::as_f64);
    has_reset && used.is_some_and(|used| used >= 0.0)
}

/// Fetch Claude OAuth 5h and 7d quota remaining via `GET /api/oauth/usage`.
pub async fn get_usage(account_id: &str) -> Result<UsageInfo> {
    // Claude refuses the question for minutes when it is asked too often, so a
    // look that auto or a warm-up just had counts for the tab as well.
    const SHARED_FOR: Duration = Duration::from_secs(30);
    let shared = lock(&LAST_QUOTA)
        .get(account_id)
        .filter(|(asked_at, quota)| {
            asked_at.elapsed() < SHARED_FOR && is_window_open(quota) == Some(true)
        })
        .map(|(_, quota)| quota.info.clone());
    match shared {
        Some(info) => Ok(info),
        None => Ok(read_quota(account_id).await?.info),
    }
}

pub async fn read_quota(account_id: &str) -> Result<Quota> {
    let asked_at = Instant::now();
    lock(&QUOTA_ASKED).insert(account_id.to_string(), asked_at);
    let mut quota = ask_quota(account_id).await?;
    // Read afterwards: Claude may just have said another one.
    quota.info.plan_type = get_provider_account(ProviderKind::Claude, account_id)?
        .and_then(|account| account.plan_type);
    if quota.info.error.is_none() {
        remember_quota(account_id, asked_at, &quota);
    }
    Ok(quota)
}

async fn ask_quota(account_id: &str) -> Result<Quota> {
    let failed = |message: String| {
        Ok(Quota {
            info: UsageInfo::error(account_id.to_string(), message),
            is_session_valid: false,
        })
    };
    let sent = send_as_account(account_id, |client| client.get(CLAUDE_USAGE_URL)).await;
    let (_, response) = match sent {
        Ok(sent) => sent,
        Err(error) => return failed(format!("{error:#}")),
    };
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return failed("Rate limited (429) — try again in a minute.".to_string());
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return failed(
            parse_anthropic_error(&body).unwrap_or_else(|| format!("Claude API error: {status}")),
        );
    }
    let body: Value = response
        .json()
        .await
        .context("Failed to parse Claude usage response")?;
    Ok(Quota {
        info: parse_claude_usage_payload(account_id, None, &body),
        is_session_valid: is_session_valid(&body),
    })
}

/// What Claude said last, as long as it can still be true: no window that is over,
/// and only for a while one that was not open.
pub fn last_usage(account_id: &str) -> Option<UsageInfo> {
    const CLOSED_FOR: Duration = Duration::from_secs(10 * 60);
    const KEPT_FOR: Duration = Duration::from_secs(5 * 60 * 60);
    let last = lock(&LAST_QUOTA);
    let (asked_at, quota) = last.get(account_id)?;
    let age = asked_at.elapsed();
    let now = now_ms() / 1000;
    (age < KEPT_FOR).then(|| quota.info.clone().only_current(now, age < CLOSED_FOR))
}

/// Whether nobody asked for the account's quota for that long.
pub fn is_quota_unasked_for(account_id: &str, time: Duration) -> bool {
    lock(&QUOTA_ASKED)
        .get(account_id)
        .is_none_or(|asked_at| asked_at.elapsed() >= time)
}

/// Whether the last question about the account's quota was answered.
pub fn is_quota_answered(account_id: &str) -> bool {
    let asked_at = lock(&QUOTA_ASKED).get(account_id).copied();
    let answered = lock(&LAST_QUOTA).get(account_id).map(|(at, _)| *at);
    answered.is_some() && answered == asked_at
}

/// Answers can come back in another order than they were asked for.
fn remember_quota(account_id: &str, asked_at: Instant, quota: &Quota) {
    let mut last = lock(&LAST_QUOTA);
    if last.get(account_id).is_none_or(|(at, _)| *at <= asked_at) {
        last.insert(account_id.to_string(), (asked_at, quota.clone()));
    }
}

/// Whether the 5h window is open. `None` when the reading does not tell or
/// contradicts itself.
fn is_window_open(quota: &Quota) -> Option<bool> {
    let now = now_ms();
    if auto::is_window_closed(quota, now) {
        return Some(false);
    }
    let resets_at = quota.info.primary_resets_at?;
    (quota.is_session_valid && resets_at * 1000 > now).then_some(true)
}

const PENDING_WARMUPS_FILE: &str = "claude-pending-warmups.json";
static PENDING_WARMUPS: Mutex<()> = Mutex::new(());

/// Accounts with a warm-up that was sent, or about to be, and of which it is not
/// known yet whether it opened the window, with the time in milliseconds. On disk, so that a crash or a
/// restart does not lead to a second message.
fn update_pending_warmups<T>(change: impl FnOnce(&mut HashMap<String, i64>) -> T) -> Result<T> {
    let _guard = lock(&PENDING_WARMUPS);
    let path = get_config_dir()?.join(PENDING_WARMUPS_FILE);
    let before: HashMap<String, i64> = match fs::read(&path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .with_context(|| format!("Unreadable warm-up record in {}", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(error) => return Err(error).context("Could not read the warm-up record"),
    };
    let mut pending = before.clone();
    let result = change(&mut pending);
    if pending != before {
        write_private_file(&path, &serde_json::to_vec(&pending)?)?;
    }
    Ok(result)
}

/// When the pending warm-up was sent. A window it may have opened is over after
/// five hours.
fn pending_warmup(account_id: &str) -> Result<Option<i64>> {
    let expired = now_ms() - auto::WINDOW_MINUTES * 60_000;
    update_pending_warmups(|pending| pending.get(account_id).copied().filter(|at| *at > expired))
}

/// The look at the quota that led to this warm-up, if it was taken after the
/// last attempt ended, so that it does not need two in a row. Else a new one,
/// also when a warm-up is pending from before this app was started.
async fn look_since<Q>(
    account_id: &str,
    last_attempt: Option<Instant>,
    is_pending: bool,
    read: impl FnOnce() -> Q,
) -> Result<Quota>
where
    Q: std::future::Future<Output = Result<Quota>>,
{
    const RECENT: Duration = Duration::from_secs(60);
    let look = lock(&LAST_QUOTA)
        .get(account_id)
        .filter(|(asked_at, _)| {
            last_attempt.map_or(!is_pending, |ended_at| *asked_at > ended_at)
                && asked_at.elapsed() < RECENT
        })
        .map(|(_, quota)| quota.clone());
    match look {
        Some(quota) => Ok(quota),
        None => read().await,
    }
}

/// Send one short message so that the account's 5h window starts. Requests for
/// an account that is already being warmed up wait and share its result.
pub async fn warmup(account_id: &str) -> Result<WarmupOutcome> {
    claim_accounts()?;
    let slot = lock(&WARMUPS)
        .entry(account_id.to_string())
        .or_default()
        .clone();
    share_attempt(&slot, |last_attempt| async move {
        let quota = |is_pending| {
            look_since(account_id, last_attempt, is_pending, || {
                read_quota(account_id)
            })
        };
        warmup_once(account_id, quota, || send_warmup(account_id))
            .await
            .map_err(|error| format!("{error:#}"))
    })
    .await
    .map_err(anyhow::Error::msg)
}

/// Run `attempt`, unless one finished since this was called; then its result
/// counts for this call too. `attempt` is told when the one before it ended.
async fn share_attempt<F>(
    slot: &tokio::sync::Mutex<WarmupSlot>,
    attempt: impl FnOnce(Option<Instant>) -> F,
) -> Result<WarmupOutcome, String>
where
    F: std::future::Future<Output = Result<WarmupOutcome, String>>,
{
    let asked_at = Instant::now();
    let mut last = slot.lock().await;
    if let Some((finished_at, result)) = last.as_ref() {
        if *finished_at >= asked_at {
            return result.clone();
        }
    }
    // Taken out, so that an attempt that is cut off leaves no older end behind.
    let last_attempt = last.take().map(|(ended_at, _)| ended_at);
    let result = attempt(last_attempt).await;
    *last = Some((Instant::now(), result.clone()));
    result
}

/// Send the message, unless the window is open, the week is used up, or the
/// message before may have opened the window and the quota does not rule that
/// out. A quota that cannot be read stops it, as it does for Codex at set times.
async fn warmup_once<Q, S>(
    account_id: &str,
    quota: impl FnOnce(bool) -> Q,
    send: impl FnOnce() -> S,
) -> Result<WarmupOutcome>
where
    Q: std::future::Future<Output = Result<Quota>>,
    S: std::future::Future<Output = (Result<WarmupOutcome>, bool)>,
{
    let sent_before = pending_warmup(account_id)?;
    let look = quota(sent_before.is_some()).await;
    // When Claude does not answer, what it said last still counts.
    let last = lock(&LAST_QUOTA)
        .get(account_id)
        .map(|(_, quota)| quota.clone());
    let is_used_up = match &look {
        Ok(quota) if quota.info.error.is_none() => auto::is_week_used_up(quota),
        _ => last.as_ref().is_some_and(auto::is_week_used_up),
    };
    if let Some(sent_at) = sent_before {
        let quota = look?;
        if let Some(error) = &quota.info.error {
            bail!("Whether the last warm-up opened the window could not be checked: {error}");
        }
        match is_window_open(&quota) {
            Some(true) => {
                auto::record_warmup(account_id, sent_at, quota.info.primary_resets_at)?;
                update_pending_warmups(|pending| pending.remove(account_id))?;
                return Ok(WarmupOutcome::AlreadyOpen);
            }
            Some(false) => {}
            None => {
                bail!("Claude does not say whether the last warm-up opened the window")
            }
        }
    } else {
        let told = match look {
            Ok(quota) => match &quota.info.error {
                Some(error) => Err(error.clone()),
                None => is_window_open(&quota).ok_or("the answer is not clear".to_string()),
            },
            Err(error) => Err(format!("{error:#}")),
        };
        match told {
            Ok(true) => return Ok(WarmupOutcome::AlreadyOpen),
            Ok(false) => {}
            Err(_)
                if last.is_some_and(|quota| is_window_open(&quota) == Some(true))
                    || auto::is_warmed(account_id) =>
            {
                return Ok(WarmupOutcome::AlreadyOpen)
            }
            Err(_) if is_used_up => {}
            Err(error) => bail!(
                "Whether the 5h window is open could not be checked, so nothing was sent: {error}"
            ),
        }
    }
    if is_used_up {
        return Ok(WarmupOutcome::WeeklyLimit);
    }
    update_pending_warmups(|pending| pending.insert(account_id.to_string(), now_ms()))?;
    let (result, may_have_arrived) = send().await;
    if !may_have_arrived {
        // Left behind, it only means one more look at the quota next time.
        if let Err(error) = update_pending_warmups(|pending| pending.remove(account_id)) {
            eprintln!("[Claude] {error:#}");
        }
    }
    result
}

/// Whether the window is open after a warm-up, and until when. Only the quota
/// tells: the answer to a message names a reset time for a closed window too.
async fn confirm_window<Q>(
    quota: impl Fn() -> Q,
    checks: &[Duration],
) -> (Option<bool>, Option<i64>)
where
    Q: std::future::Future<Output = Result<Quota>>,
{
    let mut is_open = None;
    for pause in checks {
        tokio::time::sleep(*pause).await;
        let quota = quota().await.ok();
        is_open = quota.as_ref().and_then(is_window_open);
        if is_open == Some(true) {
            return (
                is_open,
                quota.and_then(|quota| quota.info.primary_resets_at),
            );
        }
    }
    (is_open, None)
}

/// The result, and whether the quota still has to tell what the message did.
async fn send_warmup(account_id: &str) -> (Result<WarmupOutcome>, bool) {
    // Whether the window was open can only be told from a look right before.
    const RECENT: Duration = Duration::from_secs(60);
    let was_open = lock(&LAST_QUOTA)
        .remove(account_id)
        .filter(|(seen_at, _)| seen_at.elapsed() <= RECENT)
        .and_then(|(_, quota)| is_window_open(&quota));
    let mut failure = String::new();
    for model in CLAUDE_WARMUP_MODELS {
        let sent = send_as_account(account_id, |client| {
            client
                .post(CLAUDE_MESSAGES_URL)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": CLAUDE_WARMUP_MAX_TOKENS,
                    "messages": [{ "role": "user", "content": CLAUDE_WARMUP_MESSAGE }]
                }))
        })
        .await;
        let response = match sent {
            Ok((_, response)) => response,
            Err(error) => {
                let may_have_arrived = error.chain().any(|cause| {
                    cause.downcast_ref::<reqwest::Error>().is_some_and(|cause| {
                        !cause.is_connect()
                            && cause
                                .url()
                                .is_some_and(|url| url.as_str() == CLAUDE_MESSAGES_URL)
                    })
                });
                return (
                    Err(error.context("Claude warm-up failed")),
                    may_have_arrived,
                );
            }
        };
        let status = response.status();
        if status.is_success() {
            let (is_open, resets_at) =
                confirm_window(|| read_quota(account_id), &WARMUP_CHECKS).await;
            if is_open == Some(false) {
                let error = "Claude answered the warm-up, but the 5h window did not open";
                return (Err(anyhow!(error)), false);
            }
            if is_open.is_none() {
                // Left as pending: the next look at the quota decides.
                return (Ok(WarmupOutcome::Unconfirmed), true);
            }
            if let Err(error) = auto::record_warmup(account_id, now_ms(), resets_at) {
                eprintln!("[Claude] Could not record the warm-up: {error:#}");
            }
            let outcome = match was_open {
                Some(false) => WarmupOutcome::Started,
                _ => WarmupOutcome::Open,
            };
            return (Ok(outcome), false);
        }
        let body = response.text().await.unwrap_or_default();
        let detail = parse_anthropic_error(&body).unwrap_or_else(|| "no details".to_string());
        failure = format!("Claude warm-up failed ({status}): {detail}");
        if status.is_server_error() {
            return (Err(anyhow!(failure)), true);
        }
        if status != StatusCode::NOT_FOUND {
            break;
        }
    }
    (Err(anyhow!(failure)), false)
}

// ============================================================================
// Process detection, close, and reopen
// ============================================================================

/// A question that gets no answer counts as running: the safe mistake is a
/// switch that waits.
fn desktop_is_closed() -> bool {
    find_claude_processes().is_ok_and(|found| found.desktop().is_empty())
}

pub fn check_processes() -> Result<ProviderProcessInfo> {
    let found = find_claude_processes()?;
    let background_count = found.terminals;
    let pids = found.desktop().to_vec();
    let count = pids.len();
    Ok(ProviderProcessInfo {
        count,
        background_count,
        can_switch: count == 0,
        pids,
    })
}

/// Claude Desktop's processes, and how many `claude` commands run besides. The
/// latter do not get in the way of a switch and are never closed.
fn find_claude_processes() -> Result<ClaudeProcesses> {
    let mut found = ClaudeProcesses::default();
    #[cfg(unix)]
    {
        let output = Command::new("ps")
            // Only this user's: another one's Claude has its own files.
            .args(["xo", "pid=,comm="])
            .output()
            .context("Failed to inspect processes")?;
        if !output.status.success() {
            bail!("Failed to inspect processes");
        }
        let my_pid = std::process::id();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Some((pid, program)) = line.trim().split_once(' ') else {
                continue;
            };
            let Ok(pid) = pid.parse::<u32>() else {
                continue;
            };
            if pid == my_pid {
                continue;
            }
            match claude_process_kind(program.trim()) {
                Some(ClaudeProcess::Desktop) => found.app.push(pid),
                Some(ClaudeProcess::DesktopHelper) => found.helpers.push(pid),
                Some(ClaudeProcess::Terminal) => found.terminals += 1,
                None => {}
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let my_pid = std::process::id();
        for process in crate::commands::windows_native::processes_named(&["claude.exe"])
            .context("Failed to inspect Windows processes")?
        {
            if process.process_id == my_pid {
                continue;
            }
            match windows_process_kind(
                &process.executable_path,
                &process.command_line,
                is_windows_claude_desktop_process(&process),
            ) {
                Some(ClaudeProcess::Desktop) => found.app.push(process.process_id),
                Some(ClaudeProcess::DesktopHelper) => found.helpers.push(process.process_id),
                Some(ClaudeProcess::Terminal) => found.terminals += 1,
                None => {}
            }
        }
    }

    Ok(found)
}

#[derive(Default)]
struct ClaudeProcesses {
    app: Vec<u32>,
    /// On macOS they have another name, on Windows a `--type=` argument.
    helpers: Vec<u32>,
    terminals: usize,
}

impl ClaudeProcesses {
    /// What still runs of Claude Desktop. One of the helpers writes the cookies,
    /// so it is closed only once they are gone too.
    fn desktop(&self) -> &[u32] {
        if self.app.is_empty() {
            &self.helpers
        } else {
            &self.app
        }
    }
}

#[derive(Debug, PartialEq)]
enum ClaudeProcess {
    Desktop,
    DesktopHelper,
    Terminal,
}

/// `program` is the path of what runs, without its arguments. Claude Desktop's
/// main process is `.../Contents/MacOS/Claude`, and the Claude Code it brings
/// along is `.../Contents/MacOS/claude`.
#[cfg(unix)]
fn claude_process_kind(program: &str) -> Option<ClaudeProcess> {
    if program.ends_with("/Contents/MacOS/Claude") {
        return Some(ClaudeProcess::Desktop);
    }
    if program.contains("/Contents/Frameworks/Claude Helper") {
        return Some(ClaudeProcess::DesktopHelper);
    }
    // Claude Desktop runs its chats with these.
    if program.contains("/Claude/claude-code") {
        return None;
    }
    (program == "claude" || program.ends_with("/claude")).then_some(ClaudeProcess::Terminal)
}

/// Let Claude finish saving a sign-in it just made, or quitting would lose it.
fn wait_for_new_sign_in() {
    let Some((_, Some(signed_in_at))) = *lock(&SEEN_DESKTOP) else {
        return;
    };
    let Some(cookies) = Desktop::locate().map(|desktop| desktop.cookies_path()) else {
        return;
    };
    let is_saved = || {
        signed_in_at.elapsed().is_ok_and(|age| age >= COOKIE_COMMIT)
            || fs::metadata(&cookies)
                .and_then(|info| info.modified())
                .is_ok_and(|at| at > signed_in_at)
    };
    while !is_saved() && !desktop_is_closed() {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Ask Claude Desktop to quit, or end it when `force_close` is set. Claude Code
/// in a terminal keeps running.
pub fn kill_processes(force_close: bool) -> Result<KillProviderProcessesResult> {
    // Without the right to switch there is nothing to close it for.
    claim_accounts()?;
    if !find_claude_processes()?.app.is_empty() {
        wait_for_new_sign_in();
    }
    // Looked up again right before closing: a number may be another program's
    // after the wait.
    let found = find_claude_processes()?;
    let targeted = found.desktop().to_vec();
    let targeted_count = targeted.len();
    let pids = found.app;

    #[cfg(target_os = "macos")]
    {
        /// With chats running, Claude first asks whether to stop them.
        const QUIT_WAIT: Duration = Duration::from_secs(60);
        /// The helpers end by themselves after the app.
        const HELPER_WAIT: Duration = Duration::from_secs(10);
        const QUIT_GRACE: Duration = Duration::from_millis(700);
        let kill = |pids: &[u32]| {
            for pid in pids {
                let _ = Command::new("/bin/kill")
                    .args(["-9", &pid.to_string()])
                    .status();
            }
        };

        if force_close {
            kill(&pids);
            wait_for_exit(&pids, Duration::from_secs(3));
        } else if !pids.is_empty() {
            // Not waited for: it only returns once Claude has answered.
            let mut request = Command::new("/usr/bin/osascript")
                .args([
                    "-e",
                    r#"tell application id "com.anthropic.claudefordesktop" to quit"#,
                ])
                .spawn()
                .context("Could not ask Claude to quit")?;
            wait_for_exit(&pids, QUIT_WAIT);
            let _ = request.kill();
            let _ = request.wait();
        }
        let start = Instant::now();
        loop {
            let left = find_claude_processes()?;
            // Still open, or opened again: its helpers belong to it.
            if !left.app.is_empty() || left.helpers.is_empty() || start.elapsed() >= HELPER_WAIT {
                break;
            }
            if force_close {
                kill(&left.helpers);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        std::thread::sleep(QUIT_GRACE);

        let killed_pids: Vec<u32> = targeted
            .iter()
            .copied()
            .filter(|pid| !process_exists(*pid))
            .collect();
        let failed_pids: Vec<u32> = targeted
            .iter()
            .copied()
            .filter(|pid| process_exists(*pid))
            .collect();

        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids,
            failed_pids,
        })
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        if force_close {
            // Without /T: that would also end what was started from Claude.
            for pid in pids.iter().chain(&found.helpers) {
                // Ending the main process ends the others, and then their
                // numbers may be another program's.
                let left = find_claude_processes()?;
                if !left.app.contains(pid) && !left.helpers.contains(pid) {
                    continue;
                }
                let _ = Command::new("taskkill")
                    .args(["/F", "/PID", &pid.to_string()])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            }
        } else {
            // Claude takes a plain close request as hiding to the tray.
            crate::commands::windows_native::end_session(&pids);
        }
        // Quitting stops every running chat first, which can take a while.
        let wait_limit = Duration::from_secs(if force_close { 10 } else { 60 });
        let start = Instant::now();
        let mut remaining = find_claude_processes()?.desktop().to_vec();
        while !remaining.is_empty() && start.elapsed() < wait_limit {
            std::thread::sleep(Duration::from_millis(300));
            remaining = find_claude_processes()?.desktop().to_vec();
        }
        // Time for Windows to release the cookie file.
        std::thread::sleep(Duration::from_millis(700));
        let killed_pids: Vec<u32> = targeted
            .iter()
            .copied()
            .filter(|pid| !remaining.contains(pid))
            .collect();

        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids,
            // A helper can be left without the app.
            failed_pids: remaining,
        })
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        Ok(KillProviderProcessesResult {
            targeted_count,
            killed_pids: Vec::new(),
            failed_pids: pids,
        })
    }
}

/// Waits for a switch that is under way, and first undoes one that was cut off.
/// With `is_intact_required`, Claude stays closed when that does not work.
pub async fn open_app(is_intact_required: bool) -> Result<()> {
    claim_accounts()?;
    let _guard = SIGN_IN_LOCK.lock().await;
    blocking(move || {
        let recovery = match Desktop::locate() {
            Some(desktop) => {
                desktop.recover_interrupted_swap(&get_config_dir()?, &desktop_is_closed)
            }
            None if desktop::has_interrupted_swap(&get_config_dir()?) => Err(anyhow!(
                "A switch of Claude Desktop was interrupted, and its settings were not found to undo it"
            )),
            None => Ok(()),
        };
        launch_after(recovery, is_intact_required, launch_app)
    })
    .await
}

fn launch_after(
    recovery: Result<()>,
    is_intact_required: bool,
    launch: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let Err(error) = recovery {
        if is_intact_required {
            return Err(error);
        }
        // The user asked for Claude, and it may take signing out there.
        eprintln!("[Claude] {error:#}");
    }
    launch()
}

fn launch_app() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        if Command::new("open")
            .args(["-b", "com.anthropic.claudefordesktop"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        if Command::new("open")
            .args(["-a", "Claude"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return Ok(());
        }
        anyhow::bail!("Claude app is not installed or could not be opened");
    }

    #[cfg(target_os = "windows")]
    {
        let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let candidates = [
            PathBuf::from(&local_app)
                .join("AnthropicClaude")
                .join("claude.exe"),
            PathBuf::from(&local_app)
                .join("Programs")
                .join("claude-desktop")
                .join("Claude.exe"),
            PathBuf::from(&local_app)
                .join("Programs")
                .join("Claude")
                .join("Claude.exe"),
        ];
        // With both versions installed, the one whose sign-in is switched here.
        let store_package = desktop::store_package();
        for exe in candidates {
            if store_package.is_none() && exe.exists() {
                Command::new(&exe)
                    .spawn()
                    .with_context(|| format!("Failed to launch {}", exe.display()))?;
                return Ok(());
            }
        }

        if let Some(app_id) = find_windows_claude_desktop_app_id(store_package.as_deref()) {
            let shell_target = format!("shell:AppsFolder\\{app_id}");
            match crate::commands::windows_native::shell_open(&shell_target) {
                crate::commands::windows_native::ShellOpen::Opened
                | crate::commands::windows_native::ShellOpen::TimedOut => return Ok(()),
                crate::commands::windows_native::ShellOpen::Failed => {}
            }

            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            let status = Command::new("powershell.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "$ErrorActionPreference = 'Stop'; Start-Process ('shell:AppsFolder\\' + $env:CODEX_SWITCHER_CLAUDE_APP_ID)",
                ])
                .env("CODEX_SWITCHER_CLAUDE_APP_ID", &app_id)
                .status()
                .context("Failed to launch Claude Desktop on Windows")?;
            if status.success() {
                return Ok(());
            }
        }

        anyhow::bail!("Claude Desktop app is not installed or could not be opened");
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        anyhow::bail!("Opening Claude is currently supported on macOS and Windows");
    }
}

#[cfg(target_os = "windows")]
fn is_windows_claude_desktop_process(
    proc: &crate::commands::windows_native::NativeProcess,
) -> bool {
    let is_app_folder = PathBuf::from(&proc.executable_path)
        .parent()
        .is_some_and(|dir| dir.join("resources").join("app.asar").exists());
    is_app_folder || is_windows_desktop_path(&proc.executable_path)
}

/// Whether the program is where Claude Desktop is installed. Claude Code, which
/// has the same file name, can be in a folder further down.
#[cfg(any(target_os = "windows", test))]
fn is_windows_desktop_path(executable: &str) -> bool {
    let path = executable.to_ascii_lowercase();
    let mut folders = path.rsplit('\\').skip(1);
    let (Some(folder), Some(parent)) = (folders.next(), folders.next()) else {
        return false;
    };
    matches!(folder, "anthropicclaude" | "claude-desktop")
        || folder.starts_with("app-") && parent == "anthropicclaude"
        || folder == "app" && is_claude_package(parent) && folders.next() == Some("windowsapps")
}

/// Whether a package's full or family name is the one of Claude Desktop, which
/// was `Claude_...` before it became `AnthropicPBC.Claude_...`.
#[cfg(any(target_os = "windows", test))]
fn is_claude_package(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("claude_") || name.starts_with("anthropicpbc.claude_")
}

/// Every process of the app has the same program, so its helpers are told apart
/// by their arguments.
#[cfg(any(target_os = "windows", test))]
fn windows_process_kind(
    executable: &str,
    command_line: &str,
    is_desktop: bool,
) -> Option<ClaudeProcess> {
    if is_desktop {
        return Some(if command_line.contains("--type=") {
            ClaudeProcess::DesktopHelper
        } else {
            ClaudeProcess::Desktop
        });
    }
    is_windows_terminal_path(executable).then_some(ClaudeProcess::Terminal)
}

/// Whether it is Claude Code, but not one that Claude Desktop brings along.
#[cfg(any(target_os = "windows", test))]
fn is_windows_terminal_path(executable: &str) -> bool {
    let path = executable.to_ascii_lowercase();
    path.ends_with(r"\claude.exe")
        && ![r"\claude\claude-code", r"\claude-data\", r"\resources\"]
            .iter()
            .any(|folder| path.contains(folder))
}

/// Only the package of `family`, if there is one: another one has its own
/// sign-in, which was not switched.
#[cfg(target_os = "windows")]
fn find_windows_claude_desktop_app_id(family: Option<&str>) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let script = r#"
$ErrorActionPreference = 'Stop'
$family = $env:CODEX_SWITCHER_CLAUDE_FAMILY
$packages = @(Get-AppxPackage -Name 'AnthropicPBC.Claude') + @(Get-AppxPackage -Name 'Claude')
foreach ($pkg in ($packages | Where-Object { -not $family -or $_.PackageFamilyName -eq $family })) {
  foreach ($app in (Get-AppxPackageManifest -Package $pkg.PackageFullName).Package.Applications.Application) {
    if ($app.Id) {
      Write-Output ($pkg.PackageFamilyName + '!' + $app.Id)
      exit 0
    }
  }
}
$start = Get-StartApps | Where-Object { $_.AppID -like 'AnthropicPBC.Claude_*!*' -or $_.AppID -like 'Claude_*!*' } | Where-Object { -not $family -or ($_.AppID -split '!')[0] -eq $family } | Select-Object -First 1
if ($start -and $start.AppID) {
  Write-Output $start.AppID
  exit 0
}
exit 1
"#;
    let output = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("CODEX_SWITCHER_CLAUDE_FAMILY", family.unwrap_or_default())
        .output()
        .ok()?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let valid = output.status.success()
        && !id.is_empty()
        && id.split('!').count() == 2
        && !id.ends_with('!')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-!".contains(c));
    valid.then_some(id)
}

#[cfg(target_os = "macos")]
fn process_exists(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .any(|v| v == pid.to_string())
        })
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn wait_for_exit(pids: &[u32], timeout: Duration) {
    let start = Instant::now();
    while pids.iter().any(|&p| process_exists(p)) && start.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn counts_only_the_users_own_claude_code_as_a_terminal() {
        let in_desktop = "/Users/u/Library/Application Support/Claude/claude-code/2.1.0/claude.app/Contents/MacOS/claude";
        assert_eq!(claude_process_kind(in_desktop), None);
        for program in ["claude", "/Users/u/.local/bin/claude"] {
            assert_eq!(claude_process_kind(program), Some(ClaudeProcess::Terminal));
        }
        assert_eq!(
            claude_process_kind("/Applications/Claude.app/Contents/MacOS/Claude"),
            Some(ClaudeProcess::Desktop)
        );
    }

    #[test]
    fn extracts_max_multiplier_and_pro_plans() {
        assert_eq!(
            extract_plan(Some(&json!({
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_5x"
            }))),
            Some("max 5x".to_string())
        );
        assert_eq!(
            extract_plan(Some(&json!({
                "subscriptionType": "pro",
                "rateLimitTier": "default_claude_ai"
            }))),
            Some("pro".to_string())
        );
    }

    #[test]
    fn counts_claude_code_in_a_windows_terminal() {
        for (path, is_terminal) in [
            (r"C:\Users\u\.local\bin\claude.exe", true),
            (
                r"C:\Users\u\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe",
                true,
            ),
            (
                r"C:\Users\u\AppData\Roaming\Claude\claude-code\2.1.0\claude.exe",
                false,
            ),
            (
                r"C:\Users\u\AppData\Local\Claude-Data\anthropicpbc.claude_fnn82j28hfe8t\claude-code\2.1.355\3a052a0fad0a\claude.exe",
                false,
            ),
            (
                r"C:\Program Files\WindowsApps\Claude_1_x64__abc\app\resources\claude.exe",
                false,
            ),
            (
                r"C:\Users\u\AppData\Local\Programs\claude-desktop\resources\bin\claude.exe",
                false,
            ),
            ("", false),
        ] {
            assert_eq!(is_windows_terminal_path(path), is_terminal, "{path}");
        }
    }

    #[test]
    fn the_plan_is_the_current_one_and_not_what_an_old_token_says() {
        let plan = |kind: &str| {
            current_plan(&json!({
                "organization_type": kind,
                "rate_limit_tier": "default_claude_max_5x"
            }))
        };
        assert_eq!(plan("claude_max").as_deref(), Some("max 5x"));
        assert_eq!(plan("claude_free").as_deref(), Some("free"));
        assert_eq!(plan("claude_pro").as_deref(), Some("pro"));
        assert_eq!(current_plan(&json!({})), None);

        let mut store = ProviderAccountsStore::default();
        let identity = Identity {
            account: "a".to_string(),
            org: "org".to_string(),
        };
        let account = upsert(&mut store, &identity, None).unwrap();
        fill_plan(account, Some("max 5x".to_string()));
        assert_eq!(account.plan_type.as_deref(), Some("max 5x"));
        account.plan_type = Some("free".to_string());
        fill_plan(account, Some("max 5x".to_string()));
        assert_eq!(account.plan_type.as_deref(), Some("free"));

        // A renewed sign-in still has the old note.
        let id = account.id.clone();
        for (said, expected) in [(None, "free"), (Some("team"), "team")] {
            let token = format!("plan-{expected}");
            let sign_in = terminal_sign_in("a", "org", &token);
            assert_eq!(extract_plan(sign_in.oauth()).as_deref(), Some("pro"));
            upsert(&mut store, &identity, Some(&sign_in));
            let owner = Profile {
                identity: identity.clone(),
                email: None,
                plan: said.map(str::to_string),
            };
            settle_unconfirmed(&mut store, &id, &token, &owner).unwrap();
            assert_eq!(store.accounts[0].plan_type.as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_quota_is_only_shown_while_it_can_still_be_true() {
        let now = Instant::now();
        let before = now - Duration::from_secs(11 * 60);
        let open = || quota(3.0, json!("2100-01-01T00:00:00Z"));
        let over = || quota(3.0, json!("2020-01-01T00:00:00Z"));
        let closed = || quota(0.0, Value::Null);
        for (asked_at, last, is_shown) in [
            (before, open(), true),
            (now, over(), false),
            (now, closed(), true),
            (before, closed(), false),
        ] {
            lock(&LAST_QUOTA).insert("title".into(), (asked_at, last));
            let session = last_usage("title").unwrap().primary_used_percent;
            assert_eq!(session.is_some(), is_shown);
        }
        let old = now - Duration::from_secs(5 * 60 * 60);
        lock(&LAST_QUOTA).insert("title".into(), (old, open()));
        assert!(last_usage("title").is_none());
        lock(&LAST_QUOTA).remove("title");

        // A failed question leaves the answer before it in place.
        for (answered, asked, is_answered) in [(now, now, true), (before, now, false)] {
            lock(&LAST_QUOTA).insert("answer".into(), (answered, open()));
            lock(&QUOTA_ASKED).insert("answer".into(), asked);
            assert_eq!(is_quota_answered("answer"), is_answered);
        }
        assert!(!is_quota_answered("never asked"));
        lock(&LAST_QUOTA).remove("answer");
        lock(&QUOTA_ASKED).remove("answer");
    }

    #[test]
    fn parses_claude_usage_windows_including_model_limits() {
        let body = json!({
            "five_hour": { "utilization": 12.0, "resets_at": "2026-12-13T18:00:00Z" },
            "seven_day": { "utilization": 45.0, "resets_at": "2026-12-19T00:00:00Z" },
            "seven_day_sonnet": { "utilization": 20.0, "resets_at": "2026-12-19T00:00:00Z" }
        });
        let info = parse_claude_usage_payload("acc-1", Some("pro".into()), &body);
        assert!(info.error.is_none());
        assert_eq!(info.primary_used_percent, Some(12.0));
        assert_eq!(info.secondary_used_percent, Some(45.0));
        assert_eq!(info.windows.as_ref().map(Vec::len), Some(3));
        assert!(info.reset_credits.is_none());
    }

    #[test]
    fn counts_only_the_resets_the_account_still_holds() {
        let now = "2026-12-25T00:00:00Z".parse().unwrap();
        let mut body = json!({ "cedar_ember": { "eligible": true, "grants": [
            { "id": "a", "resets_left": 2, "ends_at": "2027-01-10T00:00:00Z", "usable_now": false,
              "clears": ["five_hour"] },
            { "id": "b", "resets_left": 1, "ends_at": "2027-01-05T00:00:00+00:00", "type": "full" },
            { "id": "c", "resets_left": 1, "ends_at": null, "gives_back_weekly": true },
            { "id": "d", "resets_left": 1, "type": "new", "clears": ["new"] },
            { "id": "used", "resets_left": 0 },
            { "id": "over", "resets_left": 1, "ends_at": "2026-12-24T00:00:00Z" },
            { "id": "paused", "resets_left": 1, "paused": true },
            { "id": "damaged", "resets_left": -1 },
        ]}});
        let resets = parse_resets(&body, now).unwrap();
        let held: Vec<_> = resets
            .credits
            .iter()
            .map(|it| (it.id.as_str(), it.title.as_deref().unwrap()))
            .collect();
        let expected = [
            ("a-1", "5-hour reset"),
            ("a-2", "5-hour reset"),
            ("b-1", "Full reset"),
            ("c-1", "Fable reset"),
            ("d-1", "Usage reset"),
        ];
        assert_eq!(held, expected);
        assert_eq!(resets.available_count, 5);
        assert_eq!(
            resets.credits[2].expires_at.as_deref(),
            Some("2027-01-05T00:00:00+00:00")
        );

        body["cedar_ember"]["eligible"] = json!(false);
        assert!(parse_resets(&body, now).is_none());
        assert!(parse_resets(&json!({ "cedar_ember": null }), now).is_none());
    }

    fn identity(account: &str, org: &str) -> Identity {
        Identity {
            account: account.into(),
            org: org.into(),
        }
    }

    fn terminal_sign_in(account: &str, org: &str, token: &str) -> SignIn {
        SignIn {
            credentials: Map::from_iter([(
                "claudeAiOauth".to_string(),
                json!({ "accessToken": token, "refreshToken": token, "subscriptionType": "pro" }),
            )]),
            account: Some(json!({
                "accountUuid": account,
                "organizationUuid": org,
                "emailAddress": format!("{account}@example.com"),
            })),
        }
    }

    fn live(desktop: Option<Identity>, terminal: Option<SignIn>) -> Live {
        Live {
            desktop: Seen::of(Ok(desktop)),
            desktop_plan: None,
            terminal: Seen::of(Ok(terminal)),
        }
    }

    #[test]
    fn organizations_of_one_user_stay_apart() {
        let mut store = ProviderAccountsStore::default();
        record_live(
            &mut store,
            &live(
                Some(identity("u", "work")),
                Some(terminal_sign_in("u", "home", "t")),
            ),
        );
        assert_eq!(store.accounts.len(), 2);
        assert_eq!(match_account(&store, &identity("u", "home")), Some(1));
        assert_eq!(match_account(&store, &identity("u", "other")), None);
        assert!(latest_oauth(&store.accounts[0]).is_none());
    }

    #[test]
    fn found_accounts_are_added_once_and_removed_ones_stay_away() {
        let mut store = ProviderAccountsStore::default();
        let live = live(
            Some(identity("a", "org")),
            Some(terminal_sign_in("a", "org", "one")),
        );
        record_live(&mut store, &live);
        record_live(&mut store, &live);
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(store.accounts[0].email.as_deref(), Some("a@example.com"));

        store.accounts.clear();
        store.dismissed = vec![identity("a", "org").key()];
        record_live(&mut store, &live);
        assert!(store.accounts.is_empty());
    }

    #[test]
    fn file_needs_both_tokens() {
        let sign_in = terminal_sign_in("a", "org", "t");
        let whole = json!({ "claudeAiOauth": sign_in.oauth() });
        for file in [&whole, &whole["claudeAiOauth"]] {
            let (_, token, refresh_token) = tokens_in_file(file).unwrap();
            assert_eq!((token.as_str(), refresh_token.as_str()), ("t", "t"));
        }
        for file in [
            json!({ "accessToken": "t" }),
            json!({ "refreshToken": "t" }),
            json!([]),
        ] {
            assert!(tokens_in_file(&file).is_err());
        }
    }

    #[test]
    fn imported_sign_in_replaces_the_saved_one_only_once_its_owner_is_known() {
        let mut store = ProviderAccountsStore::default();
        let owner = |who: &str| Profile {
            identity: identity(who, "org"),
            email: None,
            plan: None,
        };
        let import = |store: &mut ProviderAccountsStore, token: &str| {
            let renewed = terminal_sign_in("a", "org", token);
            save_import(store, &owner("a"), renewed.oauth().unwrap(), "file").unwrap();
        };
        remember_owner("import-1", &identity("a", "org"));
        import(&mut store, "import-1");
        let id = store.accounts[0].id.clone();
        import(&mut store, "import-2");
        assert_eq!(terminal_token(&store.accounts[0]).unwrap().0, "import-1");
        remember_owner("import-2", &identity("b", "org"));
        settle_unconfirmed(&mut store, &id, "import-2", &owner("b")).unwrap();
        assert_eq!(terminal_token(&store.accounts[0]).unwrap().0, "import-1");
        assert!(is_proven(&store.accounts[0]));
    }

    #[test]
    fn renewed_sign_in_replaces_the_used_up_one_whatever_its_end() {
        let mut store = ProviderAccountsStore::default();
        remember_owner("late-1", &identity("a", "org"));
        let mut first = terminal_sign_in("a", "org", "late-1");
        first.credentials["claudeAiOauth"]["expiresAt"] = json!(9_000_000_000_000_000_i64);
        record_live(&mut store, &live(None, Some(first)));
        refresh(&mut store, "late-1", "late-2");
        let owner = Profile {
            identity: identity("a", "org"),
            email: None,
            plan: None,
        };
        let id = store.accounts[0].id.clone();
        let mut imported = store.clone();
        settle_unconfirmed(&mut store, &id, "late-2", &owner).unwrap();
        assert_eq!(terminal_token(&store.accounts[0]).unwrap().0, "late-2");

        // The same when it was renewed from a copy in a file.
        let ProviderCredentials::Claude {
            unconfirmed,
            spent_refresh_tokens,
            ..
        } = &mut imported.accounts[0].credentials;
        // Also waiting from an earlier look, it is not renewed a second time.
        *unconfirmed = vec![terminal_sign_in("a", "org", "late-1")];
        spent_refresh_tokens.clear();
        let renewed = terminal_sign_in("a", "org", "late-3");
        save_import(&mut imported, &owner, renewed.oauth().unwrap(), "late-1").unwrap();
        settle_unconfirmed(&mut imported, &id, "late-3", &owner).unwrap();
        assert_eq!(terminal_token(&imported.accounts[0]).unwrap().0, "late-3");
        assert!(is_proven(&imported.accounts[0]));
    }

    /// What `refresh_terminal` does once Claude answered.
    fn refresh(store: &mut ProviderAccountsStore, used_up: &str, token: &str) {
        let sign_in = terminal_sign_in("a", "org", token);
        save_refreshed(&mut store.accounts[0], used_up, sign_in.oauth().unwrap()).unwrap();
    }

    #[test]
    fn refresh_claude_code_did_not_get_survives_looks_and_a_restart() {
        let root = std::env::temp_dir().join(format!("claude-refresh-{}", uuid::Uuid::new_v4()));
        let terminal = Terminal::at(&root);
        terminal.sign_in(&terminal_sign_in("a", "org", "first"));
        let mut store = ProviderAccountsStore::default();
        let look = |store: &mut ProviderAccountsStore| {
            let sign_in = terminal.read().unwrap();
            record_live(store, &live(None, sign_in.clone()));
            sign_in.unwrap()
        };
        look(&mut store);
        // Two refreshes, neither of which reached Claude Code.
        refresh(&mut store, "first", "second");
        look(&mut store);
        refresh(&mut store, "second", "third");
        look(&mut store);
        let mut store: ProviderAccountsStore =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        let stale = look(&mut store);
        assert_eq!(
            latest_oauth(&store.accounts[0]).unwrap()["accessToken"],
            "third"
        );

        // Claude Code gets it once Claude said whose it is.
        assert!(!give_pending_refresh(&terminal, &store, &stale).unwrap());
        let owner = Profile {
            identity: identity("a", "org"),
            email: None,
            plan: None,
        };
        let id = store.accounts[0].id.clone();
        assert!(settle_unconfirmed(&mut store, &id, "third", &owner).unwrap());
        assert!(give_pending_refresh(&terminal, &store, &stale).unwrap());
        let current = look(&mut store);
        assert_eq!(current.refresh_token().as_deref(), Some("third"));
        assert!(!give_pending_refresh(&terminal, &store, &current).unwrap());

        // Claude Code's own refresh wins from here on.
        terminal.sign_in(&terminal_sign_in("a", "org", "fourth"));
        look(&mut store);
        assert_eq!(
            latest_oauth(&store.accounts[0]).unwrap()["accessToken"],
            "fourth"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn different_accounts_in_desktop_and_terminal_are_both_shown() {
        let _home = crate::auth::test_support::TestHome::new();
        let mut store = ProviderAccountsStore::default();
        let mut now = live(
            Some(identity("a", "org")),
            Some(terminal_sign_in("b", "org", "t")),
        );
        record_live(&mut store, &now);
        // a was used in the terminal before, so it can still be switched to there.
        let earlier = terminal_sign_in("a", "org", "earlier");
        upsert(&mut store, &identity("a", "org"), Some(&earlier));
        let infos: Vec<_> = store
            .accounts
            .iter()
            .map(|account| account_info(account, &now))
            .collect();
        assert_eq!(infos[0].desktop, Some(SignInState::Active));
        assert_eq!(infos[0].terminal, Some(SignInState::Saved));
        assert!(!infos[0].is_active);
        assert_eq!(infos[1].desktop, None);
        assert!(infos[1].is_active);

        now.terminal = Seen::Unclear("locked".into());
        let info = account_info(&store.accounts[1], &now);
        assert_eq!(info.terminal, Some(SignInState::Unknown));
        assert!(!info.is_active);
    }

    #[test]
    fn a_switch_is_only_suggested_when_the_desktop_app_can_renew_the_sign_in() {
        let mut store = ProviderAccountsStore::default();
        upsert(&mut store, &identity("a", "org"), None);
        let mut info = ProviderAccountInfo::from_stored(&store.accounts[0], None);
        assert_eq!(describe_run_out(&info, false), NO_SIGN_IN);
        info.desktop = Some(SignInState::Missing);
        assert_eq!(describe_run_out(&info, false), NO_SIGN_IN);
        info.desktop = Some(SignInState::Saved);
        assert!(describe_run_out(&info, true).contains("Switch to it once"));
        assert_eq!(describe_run_out(&info, false), NO_CLAUDE_CODE);
    }

    #[test]
    fn missing_or_broken_reset_time_is_not_a_closed_window() {
        let session =
            |reset: Value| json!({ "five_hour": { "utilization": 0, "resets_at": reset } });
        assert!(is_session_valid(&session(Value::Null)));
        assert!(is_session_valid(&session(json!("2026-12-13T18:00:00Z"))));
        assert!(!is_session_valid(&session(json!("soon"))));
        assert!(!is_session_valid(&session(json!(12))));
        assert!(!is_session_valid(
            &json!({ "five_hour": { "utilization": 0 } })
        ));
        assert!(!is_session_valid(
            &json!({ "five_hour": { "resets_at": null } })
        ));
        assert!(!is_session_valid(&json!({ "seven_day": {} })));
    }

    fn quota(used: f64, resets_at: Value) -> Quota {
        let body = json!({ "five_hour": { "utilization": used, "resets_at": resets_at } });
        Quota {
            info: parse_claude_usage_payload("a", None, &body),
            is_session_valid: is_session_valid(&body),
        }
    }

    #[test]
    fn contradictory_window_is_neither_open_nor_closed() {
        assert_eq!(is_window_open(&quota(0.0, Value::Null)), Some(false));
        let past = json!("2020-01-01T00:00:00Z");
        assert_eq!(is_window_open(&quota(80.0, past)), Some(false));
        let future = json!("2100-01-01T00:00:00Z");
        assert_eq!(is_window_open(&quota(0.0, future)), Some(true));
        assert_eq!(is_window_open(&quota(12.0, Value::Null)), None);
        assert_eq!(is_window_open(&quota(-1.0, Value::Null)), None);
        assert_eq!(is_window_open(&quota(0.0, json!("soon"))), None);
    }

    #[tokio::test]
    async fn waiting_warmups_share_one_attempt_also_when_it_fails() {
        let slot = tokio::sync::Mutex::new(None);
        let sent = std::cell::Cell::new(0);
        let time_out = |_| async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            sent.set(sent.get() + 1);
            Err("timed out".to_string())
        };
        let (first, second) = tokio::join!(
            share_attempt(&slot, time_out),
            share_attempt(&slot, time_out)
        );
        assert_eq!(sent.get(), 1);
        assert_eq!(first, Err("timed out".to_string()));
        assert_eq!(second, first);
        let next = share_attempt(&slot, |_| async { Ok(WarmupOutcome::Open) });
        assert_eq!(next.await, Ok(WarmupOutcome::Open));

        // Cut off: the next one is not told of an end from before it.
        let cut_off = share_attempt(&slot, |last| {
            assert!(last.is_some());
            std::future::pending()
        });
        assert!(tokio::time::timeout(Duration::from_millis(5), cut_off)
            .await
            .is_err());
        let next = share_attempt(&slot, |last| async move {
            assert!(last.is_none());
            Ok(WarmupOutcome::Open)
        });
        assert_eq!(next.await, Ok(WarmupOutcome::Open));
    }

    #[tokio::test]
    async fn unanswered_warmup_is_not_sent_again_until_the_quota_rules_it_out() {
        let _home = crate::auth::test_support::TestHome::new();
        let sent = std::cell::Cell::new(0);
        let send = |may_have_arrived: bool| {
            let sent = &sent;
            move || async move {
                sent.set(sent.get() + 1);
                match may_have_arrived {
                    true => (Err(anyhow!("timed out")), true),
                    false => (Ok(WarmupOutcome::Started), false),
                }
            }
        };
        let reading = |quota: Quota| move |_: bool| async move { Ok(quota) };
        let closed = || quota(0.0, Value::Null);

        // Nothing is kept in memory, so each call is like one after a restart.
        assert!(warmup_once("a", reading(closed()), send(true))
            .await
            .is_err());
        assert_eq!(sent.get(), 1);
        let mut offline = closed();
        offline.info.error = Some("offline".into());
        for unclear in [quota(12.0, Value::Null), quota(0.0, json!("soon")), offline] {
            assert!(warmup_once("a", reading(unclear), send(false))
                .await
                .is_err());
        }
        assert_eq!(sent.get(), 1);
        let open = quota(1.0, json!("2100-01-01T00:00:00Z"));
        let outcome = warmup_once("a", reading(open), send(false)).await.unwrap();
        assert_eq!(outcome, WarmupOutcome::AlreadyOpen);
        assert_eq!(sent.get(), 1);
        assert_eq!(pending_warmup("a").unwrap(), None);

        // Cut off while sending, as by a crash.
        let cut_off = warmup_once("a", reading(closed()), || {
            std::future::pending::<(Result<WarmupOutcome>, bool)>()
        });
        assert!(tokio::time::timeout(Duration::from_millis(20), cut_off)
            .await
            .is_err());
        assert!(pending_warmup("a").unwrap().is_some());
        assert_eq!(pending_warmup("b").unwrap(), None);
        // The quota says that it never arrived.
        let outcome = warmup_once("a", reading(closed()), send(false)).await;
        assert_eq!(outcome.unwrap(), WarmupOutcome::Started);
        assert_eq!(sent.get(), 2);
        assert_eq!(pending_warmup("a").unwrap(), None);

        // Answered, but the quota could not be read afterwards.
        let unconfirmed = || async { (Ok(WarmupOutcome::Unconfirmed), true) };
        let outcome = warmup_once("a", reading(closed()), unconfirmed).await;
        assert_eq!(outcome.unwrap(), WarmupOutcome::Unconfirmed);
        let sent_at = pending_warmup("a").unwrap().unwrap();

        // Found open later: the pause counts from when it was sent.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let open = quota(1.0, json!("2100-01-01T00:00:00Z"));
        warmup_once("a", reading(open), send(false)).await.unwrap();
        assert_eq!(sent.get(), 2);
        assert_eq!(auto::last_warmup("a"), Some(sent_at));
    }

    #[tokio::test]
    async fn nothing_is_sent_to_an_open_window_or_in_a_used_up_week() {
        let _home = crate::auth::test_support::TestHome::new();
        let sent = std::cell::Cell::new(0);
        let warm = |quota: Result<Quota>| {
            let send = || async {
                sent.set(sent.get() + 1);
                (Ok(WarmupOutcome::Started), false)
            };
            warmup_once("a", |_| async { quota }, send)
        };
        let future = json!("2100-01-01T00:00:00Z");
        let open = warm(Ok(quota(1.0, future.clone()))).await;
        assert_eq!(open.unwrap(), WarmupOutcome::AlreadyOpen);
        let mut used_up = quota(0.0, Value::Null);
        used_up.info.secondary_used_percent = Some(100.0);
        used_up.info.secondary_resets_at = Some(4_102_444_800);
        let outcome = warm(Ok(used_up.clone())).await;
        assert_eq!(outcome.unwrap(), WarmupOutcome::WeeklyLimit);
        assert_eq!(sent.get(), 0);
        assert_eq!(pending_warmup("a").unwrap(), None);

        used_up.info.secondary_resets_at = Some(1);
        assert_eq!(warm(Ok(used_up)).await.unwrap(), WarmupOutcome::Started);
        assert_eq!(sent.get(), 1);

        // Not readable or not clear: known from before, or nothing is sent.
        let mut limited = quota(0.0, Value::Null);
        limited.info.error = Some("Rate limited (429)".into());
        let unclear = quota(12.0, Value::Null);
        for (until, is_known) in [(4_102_444_800, true), (1, false)] {
            auto::record_warmup("a", 1, Some(until)).unwrap();
            for look in [
                Err(anyhow!("offline")),
                Ok(limited.clone()),
                Ok(unclear.clone()),
            ] {
                let outcome = warm(look).await.ok();
                assert_eq!(outcome, is_known.then_some(WarmupOutcome::AlreadyOpen));
            }
        }
        assert_eq!(sent.get(), 1);
        assert_eq!(pending_warmup("a").unwrap(), None);
    }

    #[test]
    fn new_tokens_are_not_the_named_accounts_until_claude_says_so() {
        // `/login` stopped halfway: a's name, but already b's tokens.
        let id = |who: &str| format!("mixed-{who}");
        let sign_in = |who: &str, token: &str| terminal_sign_in(&id(who), "org", &id(token));
        let owner = |who: &str| Profile {
            identity: identity(&id(who), "org"),
            email: None,
            plan: None,
        };
        let mut store = ProviderAccountsStore::default();
        remember_owner(&id("a"), &owner("a").identity);
        record_live(&mut store, &live(None, Some(sign_in("a", "a"))));
        let good = confirmed_oauth(&store.accounts[0]).cloned();
        assert!(good.is_some() && unconfirmed(&store.accounts[0]).is_empty());

        record_live(&mut store, &live(None, Some(sign_in("a", "b"))));
        let a = store.accounts[0].clone();
        assert_eq!(confirmed_oauth(&a).cloned(), good);
        assert!(swap_terminal(&a).is_err());
        assert_eq!(terminal_token(&a).unwrap().0, id("a"));

        // Claude names b: a is as before, and b's sign-in is not lost.
        remember_owner(&id("b"), &owner("b").identity);
        assert!(settle_unconfirmed(&mut store, &a.id, &id("b"), &owner("b")).unwrap());
        assert_eq!(store.accounts.len(), 2);
        assert!(unconfirmed(&store.accounts[0]).is_empty());
        assert_eq!(confirmed_oauth(&store.accounts[0]).cloned(), good);
        let ProviderCredentials::Claude { oauth_account, .. } = &store.accounts[1].credentials;
        let account = Identity::from_oauth_account(oauth_account.as_ref().unwrap());
        assert_eq!(account, Some(owner("b").identity));
        let b_tokens = confirmed_oauth(&store.accounts[1]).unwrap();
        assert_eq!(b_tokens["refreshToken"], id("b"));

        // Renewed tokens wait for Claude's word too, also over a restart.
        let renewed = sign_in("a", "a2");
        save_refreshed(&mut store.accounts[0], &id("a"), renewed.oauth().unwrap()).unwrap();
        let mut store: ProviderAccountsStore =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        assert_eq!(confirmed_oauth(&store.accounts[0]).cloned(), good);
        assert!(!settle_unconfirmed(&mut store, &a.id, "other", &owner("a")).unwrap());
        assert!(settle_unconfirmed(&mut store, &a.id, &id("a2"), &owner("a")).unwrap());
        assert_eq!(
            confirmed_oauth(&store.accounts[0]).unwrap()["refreshToken"],
            id("a2")
        );
        assert!(unconfirmed(&store.accounts[0]).is_empty());
    }

    #[test]
    fn corrected_refresh_token_is_not_hidden_by_the_damaged_one() {
        let mut store = ProviderAccountsStore::default();
        for refresh_token in ["damaged", "fixed"] {
            let mut sign_in = terminal_sign_in("a", "org", "same-access");
            sign_in.credentials["claudeAiOauth"]["refreshToken"] = json!(refresh_token);
            let now = live(None, Some(sign_in));
            record_live(&mut store, &now);
            record_live(&mut store, &now);
        }
        assert_eq!(unconfirmed(&store.accounts[0]).len(), 2);
        let owner = Profile {
            identity: identity("a", "org"),
            email: None,
            plan: None,
        };
        let id = store.accounts[0].id.clone();
        assert!(settle_unconfirmed(&mut store, &id, "same-access", &owner).unwrap());
        // The next request with the same token does not bring the damaged one back.
        assert!(!settle_unconfirmed(&mut store, &id, "same-access", &owner).unwrap());
        let saved = confirmed_oauth(&store.accounts[0]).unwrap();
        assert_eq!(saved["refreshToken"], "fixed");
        assert!(is_proven(&store.accounts[0]));
    }

    #[test]
    fn older_sign_in_does_not_hide_a_newer_one() {
        let sign_in = |access_token: &str, refresh_token: &str| {
            let mut sign_in = terminal_sign_in("a", "org", access_token);
            sign_in.credentials["claudeAiOauth"]["refreshToken"] = json!(refresh_token);
            sign_in
        };
        let owner = Profile {
            identity: identity("a", "org"),
            email: None,
            plan: None,
        };
        // Two access tokens of one refresh token, the second one confirmed.
        let mut store = ProviderAccountsStore::default();
        for token in ["copy-1", "copy-2"] {
            record_live(&mut store, &live(None, Some(sign_in(token, "copy"))));
        }
        let id = store.accounts[0].id.clone();
        settle_unconfirmed(&mut store, &id, "copy-2", &owner).unwrap();
        assert!(is_proven(&store.accounts[0]));

        let account = &mut store.accounts[0];
        let ProviderCredentials::Claude { unconfirmed, .. } = &mut account.credentials;
        unconfirmed.insert(0, sign_in("newer", "newer"));
        assert_eq!(latest_oauth(account).unwrap()["refreshToken"], "newer");
    }

    #[test]
    fn refused_current_sign_in_with_an_older_copy_is_not_used() {
        let mut store = ProviderAccountsStore::default();
        for token in ["twin-1", "twin-2"] {
            let mut sign_in = terminal_sign_in("a", "org", token);
            sign_in.credentials["claudeAiOauth"]["refreshToken"] = json!("twin");
            record_live(&mut store, &live(None, Some(sign_in)));
        }
        let owner = Profile {
            identity: identity("a", "org"),
            email: None,
            plan: None,
        };
        let id = store.accounts[0].id.clone();
        settle_unconfirmed(&mut store, &id, "twin-2", &owner).unwrap();
        assert!(is_proven(&store.accounts[0]));
        set_aside(&mut store.accounts[0], "twin");
        assert!(!is_proven(&store.accounts[0]));
    }

    #[test]
    fn account_found_in_desktop_first_is_named_after_its_email() {
        let mut store = ProviderAccountsStore::default();
        let who = identity("a", "org");
        upsert(&mut store, &who, None);
        assert_eq!(store.accounts[0].name, UNNAMED_ACCOUNT);

        let mut sign_in = terminal_sign_in("a", "org", "named");
        let mut owner = sign_in.account.clone().unwrap();
        owner["emailAddress"] = json!("a@example.com");
        sign_in.account = Some(owner);
        upsert(&mut store, &who, Some(&sign_in));
        assert_eq!(store.accounts[0].name, "a@example.com");

        // A name the user chose stays, a placeholder goes also when the email
        // was there before.
        for (name, email, expected) in [
            ("Work", None, "Work"),
            ("Claude account for work", None, "Claude account for work"),
            ("Claude account (home)", None, "Claude account (home)"),
            ("Claude account (2)", None, "a@example.com"),
            ("Claude account", Some("a@example.com"), "a@example.com"),
        ] {
            store.accounts[0].name = name.into();
            store.accounts[0].email = email.map(str::to_string);
            upsert(&mut store, &who, Some(&sign_in));
            assert_eq!(store.accounts[0].name, expected);
            assert_eq!(store.accounts[0].email.as_deref(), Some("a@example.com"));
        }
    }

    #[test]
    fn chosen_name_stays_even_when_it_looks_made_up() {
        let who = identity("a", "org");
        let mut store = ProviderAccountsStore::default();
        upsert(&mut store, &who, None);
        let is_missing = |store: &ProviderAccountsStore| {
            account_info(&store.accounts[0], &live(Some(who.clone()), None)).is_name_missing
        };
        assert!(is_missing(&store));

        rename_if_given(&mut store, 0, " ");
        assert!(is_missing(&store));
        rename_if_given(&mut store, 0, "Claude account (3)");
        assert!(!is_missing(&store));
        // Looked up again and again, also after a restart.
        for _ in 0..2 {
            add_email(&mut store, 0, "a@example.com".into());
            store = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
            assert_eq!(store.accounts[0].name, "Claude account (3)");
            assert_eq!(store.accounts[0].email.as_deref(), Some("a@example.com"));
        }

        // An account saved by an earlier version has no such note.
        let mut old = serde_json::to_value(&store).unwrap();
        let account = old["accounts"][0].as_object_mut().unwrap();
        assert!(account.remove("is_name_chosen").is_some());
        let mut old: ProviderAccountsStore = serde_json::from_value(old).unwrap();
        add_email(&mut old, 0, "a@example.com".into());
        assert_eq!(old.accounts[0].name, "a@example.com");
    }

    #[test]
    fn newer_sign_in_that_ends_earlier_is_not_lost() {
        let sign_in = |token: &str, expires_at: i64| {
            let mut sign_in = terminal_sign_in("a", "org", token);
            sign_in.credentials["claudeAiOauth"]["expiresAt"] = json!(expires_at);
            sign_in
        };
        let owner = |who: &str| Profile {
            identity: identity(who, "org"),
            email: None,
            plan: None,
        };
        // Claude Code renewed it by itself, so the old one is not known as spent.
        let mut store = ProviderAccountsStore::default();
        for token in ["short-1", "short-2"] {
            remember_owner(token, &identity("a", "org"));
        }
        record_live(&mut store, &live(None, Some(sign_in("short-1", 9_000))));
        lock(&VERIFIED).remove(&sha256_hex(b"short-2"));
        record_live(&mut store, &live(None, Some(sign_in("short-2", 5_000))));
        let id = store.accounts[0].id.clone();
        settle_unconfirmed(&mut store, &id, "short-2", &owner("a")).unwrap();
        assert_eq!(terminal_token(&store.accounts[0]).unwrap().0, "short-2");

        // Found under a's name, b's is kept next to the one b already has.
        remember_owner("short-b1", &identity("b", "org"));
        let b = terminal_sign_in("b", "org", "short-b1");
        upsert(&mut store, &identity("b", "org"), Some(&b));
        record_live(&mut store, &live(None, Some(sign_in("short-b2", 6_000))));
        settle_unconfirmed(&mut store, &id, "short-b2", &owner("b")).unwrap();
        let b = &store.accounts[1];
        assert_eq!(terminal_token(b).unwrap().0, "short-b1");
        assert_eq!(latest_oauth(b).unwrap()["refreshToken"], "short-b2");
        assert!(!is_proven(b));
    }

    #[test]
    fn sign_in_seen_under_two_names_is_kept_once() {
        let mut store = ProviderAccountsStore::default();
        for who in ["two-a", "two-b"] {
            let now = live(None, Some(terminal_sign_in(who, "org", "two-token")));
            record_live(&mut store, &now);
        }
        assert!(unconfirmed(&store.accounts[0]).is_empty());
        assert_eq!(unconfirmed(&store.accounts[1]).len(), 1);
    }

    #[test]
    fn used_up_sign_in_makes_way_for_the_one_before_it() {
        let mut store = ProviderAccountsStore::default();
        for token in ["aside-1", "aside-2"] {
            record_live(
                &mut store,
                &live(None, Some(terminal_sign_in("a", "org", token))),
            );
        }
        let account = &mut store.accounts[0];
        set_aside(account, "aside-2");
        assert_eq!(latest_oauth(account).unwrap()["refreshToken"], "aside-1");
        // The last one stays, so a switch to the account says what is wrong.
        set_aside(account, "aside-1");
        assert_eq!(unconfirmed(account).len(), 1);

        let owner = Profile {
            identity: identity("a", "org"),
            email: None,
            plan: None,
        };
        let id = account.id.clone();
        assert!(!is_proven(&store.accounts[0]));
        settle_unconfirmed(&mut store, &id, "aside-1", &owner).unwrap();
        assert!(is_proven(&store.accounts[0]));

        // Refused itself, it is never installed as it is.
        let mut refused = store.accounts[0].clone();
        set_aside(&mut refused, "aside-1");
        assert!(swap_terminal(&refused).is_err());

        // An older confirmed one has to be renewed first.
        record_live(
            &mut store,
            &live(None, Some(terminal_sign_in("a", "org", "aside-3"))),
        );
        set_aside(&mut store.accounts[0], "aside-3");
        assert!(unconfirmed(&store.accounts[0]).is_empty());
        assert!(!is_proven(&store.accounts[0]));
        assert!(swap_terminal(&store.accounts[0]).is_err());
        let renewed = terminal_sign_in("a", "org", "aside-4");
        save_refreshed(&mut store.accounts[0], "aside-1", renewed.oauth().unwrap()).unwrap();
        settle_unconfirmed(&mut store, &id, "aside-4", &owner).unwrap();
        assert!(is_proven(&store.accounts[0]));
    }

    #[test]
    fn refused_sign_in_stays_refused_until_there_is_a_new_one() {
        let mut store = ProviderAccountsStore::default();
        for token in ["refused-1", "refused-2"] {
            remember_owner(token, &identity("a", "org"));
        }
        let look = |store: &mut ProviderAccountsStore, token: &str| {
            record_live(
                store,
                &live(None, Some(terminal_sign_in("a", "org", token))),
            );
        };
        look(&mut store, "refused-1");
        set_aside(&mut store.accounts[0], "refused-1");
        look(&mut store, "refused-1");
        assert!(!is_proven(&store.accounts[0]));
        look(&mut store, "refused-2");
        assert!(is_proven(&store.accounts[0]));
    }

    #[test]
    fn only_a_refused_grant_is_final() {
        for body in [
            r#"{"error":"invalid_grant","error_description":"gone"}"#,
            r#"{"error":{"type":"invalid_grant","message":"gone"}}"#,
        ] {
            assert!(is_grant_invalid(body));
        }
        for body in [
            r#"{"error":"invalid_client"}"#,
            r#"{"error":{"type":"x"}}"#,
            "[]",
            "<html>",
        ] {
            assert!(!is_grant_invalid(body));
        }
    }

    #[test]
    fn working_unconfirmed_token_is_not_renewed() {
        let mut sign_in = terminal_sign_in("a", "org", "working");
        assert!(needs_renewal(&sign_in));
        sign_in.credentials["claudeAiOauth"]["expiresAt"] = json!(now_ms() + 3_600_000);
        assert!(!needs_renewal(&sign_in));
        let hash = sha256_hex(b"working");
        lock(&UNNAMED).insert(hash.clone(), Some(Instant::now()));
        assert!(!needs_renewal(&sign_in));
        lock(&UNNAMED).insert(hash, None);
        assert!(needs_renewal(&sign_in));
    }

    #[test]
    fn unconfirmed_sign_ins_wait_side_by_side_and_the_newest_wins() {
        let id = |who: &str| format!("queue-{who}");
        let sign_in = |who: &str, token: &str, expires_at: i64| {
            let mut sign_in = terminal_sign_in(&id(who), "org", &id(token));
            sign_in.credentials["claudeAiOauth"]["expiresAt"] = json!(expires_at);
            sign_in
        };
        let owner = |who: &str| Profile {
            identity: identity(&id(who), "org"),
            email: None,
            plan: None,
        };
        // While Claude cannot be asked: a's tokens change twice, then `/login`
        // stops halfway with b's.
        let mut store = ProviderAccountsStore::default();
        for (token, expires_at) in [("a2", 2), ("a3", 3), ("b", 4)] {
            let now = live(None, Some(sign_in("a", token, expires_at)));
            record_live(&mut store, &now);
            record_live(&mut store, &now);
        }
        let account = store.accounts[0].id.clone();
        assert_eq!(unconfirmed(&store.accounts[0]).len(), 3);
        for (token, who) in [("a3", "a"), ("b", "b")] {
            remember_owner(&id(token), &owner(who).identity);
            assert!(settle_unconfirmed(&mut store, &account, &id(token), &owner(who)).unwrap());
        }
        // a2 came before a3, so it is not taken for the newer one, but asked for
        // only by a renewal.
        assert_eq!(unconfirmed(&store.accounts[0]).len(), 1);
        assert!(is_outdated(&unconfirmed(&store.accounts[0])[0]));
        assert!(needs_renewal(&unconfirmed(&store.accounts[0])[0]));
        // Neither does it stand in the way of a3 nor put that in doubt.
        assert!(is_proven(&store.accounts[0]));
        let latest = latest_oauth(&store.accounts[0]).unwrap();
        assert_eq!(latest["refreshToken"], id("a3"));
        let mut refused = store.accounts[0].clone();
        set_aside(&mut refused, &id("a3"));
        assert_eq!(latest_oauth(&refused).unwrap()["refreshToken"], id("a2"));
        set_aside(&mut store.accounts[0], &id("a2"));
        assert!(unconfirmed(&store.accounts[0]).is_empty());
        assert!(is_proven(&store.accounts[0]));
        assert_eq!(terminal_token(&store.accounts[0]), Some((id("a3"), 3)));
        assert_eq!(terminal_token(&store.accounts[1]), Some((id("b"), 4)));

        for expires_at in 10..20 {
            let next = sign_in("a", &expires_at.to_string(), expires_at);
            record_live(&mut store, &live(None, Some(next)));
        }
        assert_eq!(unconfirmed(&store.accounts[0]).len(), MAX_UNCONFIRMED);
    }

    #[tokio::test]
    async fn removing_an_account_can_be_repeated_until_all_of_it_is_gone() {
        let _home = crate::auth::test_support::TestHome::new();
        let id = update_provider_store(ProviderKind::Claude, |store| {
            upsert(store, &identity("a", "org"), None);
            Ok(store.accounts[0].id.clone())
        })
        .unwrap();
        let profile = desktop_profile_dir(&id).unwrap();
        fs::create_dir_all(profile.parent().unwrap()).unwrap();
        fs::write(&profile, b"not a folder").unwrap();
        assert!(delete_account(&id).await.is_err());
        assert!(get_provider_account(ProviderKind::Claude, &id)
            .unwrap()
            .is_some());
        fs::remove_file(&profile).unwrap();
        fs::create_dir_all(&profile).unwrap();
        delete_account(&id).await.unwrap();
        assert!(!profile.exists());
        assert!(get_provider_account(ProviderKind::Claude, &id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn provider_errors_never_repeat_a_token() {
        let error = |message: &str| {
            parse_anthropic_error(&json!({ "error": { "message": message } }).to_string())
        };
        assert_eq!(error("overloaded").as_deref(), Some("overloaded"));
        assert_eq!(error("bad token sk-ant-oat01-secret"), None);
        let escaped = r#"{"error":{"message":"bad token sk\u002dant-oat01-secret"}}"#;
        assert_eq!(parse_anthropic_error(escaped), None);
        assert_eq!(error(&"x".repeat(5000)).unwrap().len(), 300);
        let code =
            json!({ "error": { "message": "no", "details": { "error_code": "y".repeat(5000) } } });
        assert_eq!(parse_anthropic_error(&code.to_string()).unwrap().len(), 300);
    }

    #[test]
    fn only_the_installed_desktop_app_is_closed_on_windows() {
        for path in [
            r"C:\Users\u\AppData\Local\AnthropicClaude\app-1.2.3\claude.exe",
            r"C:\Users\u\AppData\Local\AnthropicClaude\claude.exe",
            r"C:\Program Files\WindowsApps\Claude_1.2.3_x64__abc\app\Claude.exe",
            r"C:\Program Files\WindowsApps\AnthropicPBC.Claude_19.56994.1.0_x64__fnn82j28hfe8t\app\claude.exe",
            r"C:\Users\u\AppData\Local\Programs\claude-desktop\Claude.exe",
        ] {
            assert!(is_windows_desktop_path(path), "{path}");
        }
        for path in [
            r"C:\Users\u\.local\bin\claude.exe",
            r"C:\Users\u\AppData\Roaming\Claude\claude-code\2.1.0\claude.exe",
            r"C:\Users\u\AppData\Local\AnthropicClaude\app-1.2.3\resources\bin\claude.exe",
            r"C:\Program Files\WindowsApps\Claude_1_x64__abc\app\resources\claude.exe",
            "claude.exe",
        ] {
            assert!(!is_windows_desktop_path(path), "{path}");
        }
    }

    #[test]
    fn claude_desktop_on_windows_counts_once_and_closes_with_its_helpers() {
        let app = r"C:\Program Files\WindowsApps\AnthropicPBC.Claude_19.56994.1.0_x64__fnn82j28hfe8t\app\claude.exe";
        let kind = |command: &str| windows_process_kind(app, command, is_windows_desktop_path(app));
        assert_eq!(kind(&format!("\"{app}\"")), Some(ClaudeProcess::Desktop));
        for helper in ["renderer", "gpu-process", "utility", "crashpad-handler"] {
            assert_eq!(
                kind(&format!("\"{app}\" --type={helper} --user-data-dir=x")),
                Some(ClaudeProcess::DesktopHelper),
                "{helper}"
            );
        }

        let mut found = ClaudeProcesses {
            app: vec![1],
            helpers: vec![2, 3],
            terminals: 0,
        };
        assert_eq!(found.desktop(), [1]);
        found.app.clear();
        assert_eq!(found.desktop(), [2, 3]);
    }

    #[test]
    fn claude_stays_closed_on_its_own_while_a_switch_is_not_undone() {
        let is_launched = |recovery: Result<()>, is_intact_required: bool| {
            let mut launched = false;
            let result = launch_after(recovery, is_intact_required, || {
                launched = true;
                Ok(())
            });
            assert_eq!(result.is_ok(), launched);
            launched
        };
        assert!(!is_launched(Err(anyhow!("not undone")), true));
        // An ordinary switch error leaves nothing to undo
        assert!(is_launched(Ok(()), true));
        assert!(is_launched(Err(anyhow!("not undone")), false));
    }

    #[test]
    fn knows_the_old_and_the_new_windows_package() {
        for name in [
            "AnthropicPBC.Claude_fnn82j28hfe8t",
            "anthropicpbc.claude_fnn82j28hfe8t",
            "Claude_pzs8sxrjxfjjc",
        ] {
            assert!(is_claude_package(name), "{name}");
        }
        for name in ["Claude", "Other.Claude_abc", "ClaudeNotes_abc"] {
            assert!(!is_claude_package(name), "{name}");
        }
    }

    #[test]
    fn late_answer_does_not_replace_a_newer_look() {
        let first = Instant::now();
        let second = first + Duration::from_millis(1);
        let used = || {
            let last = lock(&LAST_QUOTA);
            last.get("late").unwrap().1.info.primary_used_percent
        };
        remember_quota("late", second, &quota(1.0, json!("2100-01-01T00:00:00Z")));
        remember_quota("late", first, &quota(0.0, Value::Null));
        assert_eq!(used(), Some(1.0));
        remember_quota(
            "late",
            second + Duration::from_millis(1),
            &quota(2.0, Value::Null),
        );
        assert_eq!(used(), Some(2.0));
        lock(&LAST_QUOTA).remove("late");
    }

    #[tokio::test]
    async fn pending_warmup_needs_no_second_look_right_after_one() {
        let _home = crate::auth::test_support::TestHome::new();
        let sent = std::cell::Cell::new(0);
        let send = || async {
            sent.set(sent.get() + 1);
            (Ok(WarmupOutcome::Started), false)
        };
        let refused = || async {
            let mut quota = quota(0.0, Value::Null);
            quota.info.error = Some("Rate limited (429)".into());
            Ok(quota)
        };
        let look = |asked_at| {
            lock(&LAST_QUOTA).insert("look".into(), (asked_at, quota(0.0, Value::Null)));
        };
        update_pending_warmups(|pending| pending.insert("look".into(), now_ms())).unwrap();
        let before = Instant::now();
        tokio::time::sleep(Duration::from_millis(2)).await;
        let ended_at = Instant::now();

        // From before the last attempt ended, or after a restart: says nothing.
        look(before);
        for last_attempt in [Some(ended_at), None] {
            let quota = |is_pending| look_since("look", last_attempt, is_pending, refused);
            assert!(warmup_once("look", quota, send).await.is_err());
        }
        assert_eq!(sent.get(), 0);

        tokio::time::sleep(Duration::from_millis(2)).await;
        look(Instant::now());
        let quota = |is_pending| look_since("look", Some(ended_at), is_pending, refused);
        assert!(warmup_once("look", quota, send).await.is_ok());
        assert_eq!(sent.get(), 1);
        lock(&LAST_QUOTA).remove("look");
    }

    #[tokio::test]
    async fn the_tab_shares_a_recent_look_at_an_open_window() {
        let open = || quota(3.0, json!("2100-01-01T00:00:00Z"));
        lock(&LAST_QUOTA).insert("shared".into(), (Instant::now(), open()));
        // Without an account of that name, asking Claude would fail.
        let _home = crate::auth::test_support::TestHome::new();
        let usage = get_usage("shared").await.unwrap();
        assert_eq!(usage.primary_used_percent, Some(3.0));

        let old = Instant::now() - Duration::from_secs(31);
        for look in [
            (old, open()),
            (Instant::now(), quota(0.0, Value::Null)),
            (Instant::now(), quota(12.0, Value::Null)),
        ] {
            lock(&LAST_QUOTA).insert("shared".into(), look);
            assert!(get_usage("shared").await.unwrap().error.is_some());
        }
        lock(&LAST_QUOTA).remove("shared");
    }

    #[tokio::test]
    async fn only_the_quota_confirms_that_a_warmup_opened_the_window() {
        let open = || quota(0.0, json!("2100-01-01T00:00:00Z"));
        let closed = || quota(0.0, Value::Null);
        let unclear = || quota(12.0, Value::Null);
        let confirm = |readings: Vec<Quota>| async move {
            let checks = vec![Duration::ZERO; readings.len()];
            let left = std::cell::RefCell::new(readings.into_iter());
            let read = || {
                let next = left.borrow_mut().next().context("offline");
                async move { next }
            };
            let result = confirm_window(read, &checks).await;
            let unread = left.borrow().len();
            (result, unread)
        };
        let until = open().info.primary_resets_at;
        assert!(until.is_some());

        // It may take a moment to show up, and is not asked for again then.
        let late = confirm(vec![closed(), open(), closed()]).await;
        assert_eq!(late, ((Some(true), until), 1));
        assert_eq!(
            confirm(vec![unclear(), closed()]).await,
            ((Some(false), None), 0)
        );
        assert_eq!(confirm(vec![unclear()]).await, ((None, None), 0));
        let offline = confirm_window(|| async { Err(anyhow!("offline")) }, &[Duration::ZERO]);
        assert_eq!(offline.await, (None, None));
    }

    #[cfg(unix)]
    #[test]
    fn only_the_desktop_app_counts_as_running() {
        let kind = claude_process_kind;
        assert_eq!(
            kind("/Applications/Claude.app/Contents/MacOS/Claude"),
            Some(ClaudeProcess::Desktop)
        );
        for name in ["Claude Helper", "Claude Helper (Renderer)"] {
            let path = format!(
                "/Applications/Claude.app/Contents/Frameworks/{name}.app/Contents/MacOS/{name}"
            );
            assert_eq!(kind(&path), Some(ClaudeProcess::DesktopHelper));
        }
        assert_eq!(
            kind("/Users/u/Library/Application Support/Claude/claude.app/Contents/MacOS/claude"),
            Some(ClaudeProcess::Terminal)
        );
        assert_eq!(kind("claude"), Some(ClaudeProcess::Terminal));
        assert_eq!(kind("/usr/bin/vim"), None);
    }
}
