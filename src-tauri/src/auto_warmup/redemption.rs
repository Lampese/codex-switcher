//! Opt-in manual reset credits. Expiration is the only trigger. Usage levels,
//! warm-up settings and browser timers never authorize a redemption.
use super::{load_state, now_ms, update_state, AutoWarmupState};
use crate::{
    auth::{ensure_chatgpt_tokens_fresh, get_account, load_accounts},
    commands::account_stats::{consume_reset_credit, fetch_reset_credits, ResetOutcome},
    types::{
        parse_chatgpt_id_token_claims, AccountResetCredit, AccountResetCredits, AuthData,
        StoredAccount,
    },
};
use anyhow::Result;
use chrono::DateTime;
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 1440 * MINUTE_MS;
const POLL_MS: i64 = 5 * MINUTE_MS;
const CHECK: Duration = Duration::from_secs(5);

// An imported or restored account can reuse an old local ID. Bind consent to
// both the user and workspace without saving the email or tokens in this file.
pub(super) fn identity(account: &StoredAccount) -> Option<String> {
    let AuthData::ChatGPT {
        id_token,
        account_id: Some(workspace),
        ..
    } = &account.auth_data
    else {
        return None;
    };
    let claims = parse_chatgpt_id_token_claims(id_token);
    if workspace.trim().is_empty() || claims.account_id.is_some_and(|id| &id != workspace) {
        return None;
    }
    let (kind, user) = match claims.subject {
        Some(subject) => ("subject", subject),
        None => ("email", claims.email?.to_ascii_lowercase()),
    };
    if user.trim().is_empty() {
        return None;
    }
    let scope = serde_json::to_vec(&(kind, user, workspace)).ok()?;
    Some(format!("{:x}", Sha256::digest(scope)))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Attempt {
    account_id: String,
    // Retain the reservation for legacy entries, but never attribute them to
    // a user whose identity was not recorded at the time of the request.
    #[serde(default)]
    scope: String,
    request_id: Uuid,
    report: Report,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(super) struct Report {
    at: i64,
    // None also covers a timeout or the owner exiting during the request.
    outcome: Option<ResetOutcome>,
}

// A restore may reuse a local ID. Only display consent and outcomes matching
// the same user and workspace as the account the scheduler would act on.
pub(super) fn policy_view(
    state: &AutoWarmupState,
    now: i64,
) -> Result<(Vec<String>, HashMap<String, Report>)> {
    let mut reports = HashMap::<String, Report>::new();
    let mut enabled = Vec::new();
    if state.redeem_accounts.is_empty()
        && state
            .redemption_attempts
            .values()
            .all(|a| a.report.at <= now - DAY_MS)
    {
        return Ok((enabled, reports));
    }
    let mut scopes = HashMap::new();
    for account in load_accounts()?.accounts {
        let Some(scope) = identity(&account) else {
            continue;
        };
        if state.redeem_accounts.get(&account.id) == Some(&scope) {
            enabled.push(account.id.clone());
        }
        scopes.insert(account.id, scope);
    }
    for attempt in state.redemption_attempts.values() {
        let id = &attempt.account_id;
        let report = attempt.report;
        if report.at > now - DAY_MS
            && scopes.get(id) == Some(&attempt.scope)
            && reports.get(id).is_none_or(|last| last.at < report.at)
        {
            reports.insert(id.clone(), report);
        }
    }
    Ok((enabled, reports))
}

fn expiry(credit: &AccountResetCredit) -> Option<i64> {
    if credit.id.trim().is_empty()
        || credit.reset_type != "codex_rate_limits"
        || credit.status != "available"
        || credit.redeem_started_at.is_some()
        || credit.redeemed_at.is_some()
    {
        return None;
    }
    Some(
        DateTime::parse_from_rfc3339(credit.expires_at.as_deref()?)
            .ok()?
            .timestamp_millis(),
    )
}

// Arm the next check for the first eligible minute. When no expiration is
// known, poll occasionally so closing the account card does not stop discovery.
fn upcoming<'a>(
    state: &AutoWarmupState,
    list: &'a AccountResetCredits,
    now: i64,
) -> Option<(&'a str, i64)> {
    if list.available_count <= 0 {
        return None;
    }
    list.credits
        .iter()
        .filter(|c| !state.redemption_attempts.contains_key(&c.id))
        .filter_map(|c| Some((c.id.as_str(), expiry(c)?)))
        .filter(|(_, at)| *at > now)
        .min_by_key(|(_, at)| *at)
}

fn due(expires: i64, now: i64) -> bool {
    now < expires && expires <= now + MINUTE_MS
}

async fn check_credits(
    account: &StoredAccount,
    list: &AccountResetCredits,
    verify: impl AsyncFn(&StoredAccount) -> Result<AccountResetCredits>,
    consume: impl AsyncFn(&StoredAccount, &str, Uuid) -> Result<ResetOutcome>,
) -> Result<i64> {
    let now = now_ms();
    let state = load_state()?;
    let Some((credit_id, expires)) = upcoming(&state, list, now) else {
        return Ok(now + POLL_MS);
    };
    if !due(expires, now) {
        return Ok((expires - MINUTE_MS).min(now + POLL_MS));
    }

    let id = &account.id;
    let Some(scope) = identity(account) else {
        return Ok(now + POLL_MS);
    };
    if state.redeem_accounts.get(id) != Some(&scope) {
        return Ok(now + POLL_MS);
    }
    let fresh = verify(account).await?;
    if fresh.available_count <= 0
        || !fresh
            .credits
            .iter()
            .any(|c| c.id == credit_id && expiry(c) == Some(expires))
        || !get_account(id)?.is_some_and(|latest| latest.auth_data == account.auth_data)
    {
        return Ok(now);
    }

    // Reserve before POST under the cross-process state lock. Aliases of the
    // same account see the same credit ID. Even if the reply is lost we never
    // make an ambiguous second attempt or fall back to "any available credit".
    let request_id = Uuid::new_v4();
    let claimed = update_state(|current| {
        let at = now_ms();
        if !due(expires, at)
            || current.redeem_accounts.get(id) != Some(&scope)
            || current.redemption_attempts.contains_key(credit_id)
        {
            return false;
        }
        current
            .redemption_attempts
            .retain(|_, a| a.report.at > at - DAY_MS);
        current.redemption_attempts.insert(
            credit_id.into(),
            Attempt {
                account_id: id.clone(),
                scope,
                request_id,
                report: Report { at, outcome: None },
            },
        );
        true
    })?;
    if claimed && due(expires, now_ms()) {
        let outcome = consume(account, credit_id, request_id).await?;
        update_state(|current| {
            if let Some(attempt) = current.redemption_attempts.get_mut(credit_id) {
                if attempt.request_id == request_id {
                    attempt.report.outcome = Some(outcome);
                }
            }
        })?;
    }
    // A second expiring credit needs an independent, current list.
    Ok(now)
}

async fn check_account(account: &StoredAccount, scope: &str) -> Result<i64> {
    if identity(account).as_deref() != Some(scope) {
        return Ok(now_ms() + POLL_MS);
    }
    let fresh = ensure_chatgpt_tokens_fresh(account).await?;
    if identity(&fresh).as_deref() != Some(scope) {
        return Ok(now_ms() + POLL_MS);
    }
    let list = fetch_reset_credits(&fresh).await?;
    check_credits(&fresh, &list, fetch_reset_credits, consume_reset_credit).await
}

async fn run_cycle(next: &mut HashMap<String, i64>) -> Result<()> {
    let grants = load_state()?.redeem_accounts;
    next.retain(|id, _| grants.contains_key(id));
    let now = now_ms();
    if grants
        .keys()
        .all(|id| next.get(id).is_some_and(|at| *at > now))
    {
        return Ok(());
    }
    let store = load_accounts()?;
    let mut checks =
        stream::iter(
            store
                .accounts
                .into_iter()
                .filter_map(|account| {
                    let scope = grants.get(&account.id)?.clone();
                    Some((account, scope))
                })
                .filter(|(account, _)| next.get(&account.id).is_none_or(|at| *at <= now))
                .collect::<Vec<_>>(),
        )
        .map(|(account, scope)| async move {
            (account.id.clone(), check_account(&account, &scope).await)
        })
        .buffer_unordered(6);
    while let Some((id, outcome)) = checks.next().await {
        // Failure before reserving a credit is safe to retry within the minute.
        let at = outcome.unwrap_or_else(|_| {
            eprintln!("[ResetCredits] Check or redemption not confirmed for {id}");
            now_ms() + 15_000
        });
        next.insert(id, at);
    }
    Ok(())
}

pub(super) async fn run() {
    let mut next = HashMap::new();
    loop {
        if let Err(error) = run_cycle(&mut next).await {
            eprintln!("[ResetCredits] {error}");
        }
        tokio::time::sleep(CHECK).await;
    }
}

#[cfg(test)]
mod tests;
