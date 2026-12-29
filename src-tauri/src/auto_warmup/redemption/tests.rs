use super::*;
use crate::{
    auth::{add_account, test_support::TestHome},
    auto_warmup::{forget, set_policy, WarmupPolicy},
};
use base64::Engine;
use serde_json::json;

fn account(name: &str, subject: &str, workspace: &str) -> StoredAccount {
    let claims = json!({
        "sub": subject, "https://api.openai.com/auth": {"chatgpt_account_id": workspace}
    });
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    StoredAccount::new_chatgpt(
        name.into(),
        None,
        None,
        None,
        format!("a.{payload}.b"),
        "test-access".into(),
        "test-refresh".into(),
        Some(workspace.into()),
    )
}

fn choose(account: &StoredAccount, enabled: bool) -> Result<WarmupPolicy> {
    set_policy(serde_json::from_value(json!({
        "redeem": {"accountId": account.id, "enabled": enabled}
    }))?)
}

fn fixture() -> StoredAccount {
    let saved = add_account(account("first", "user", "work")).unwrap();
    choose(&saved, true).unwrap();
    saved
}

fn list(at: i64) -> AccountResetCredits {
    serde_json::from_value(json!({
        "available_count": 1,
        "credits": [{
            "id": "credit-A", "status": "available", "reset_type": "codex_rate_limits",
            "expires_at": DateTime::from_timestamp_millis(at).unwrap().to_rfc3339()
        }],
    }))
    .unwrap()
}

async fn no_get(_: &StoredAccount) -> Result<AccountResetCredits> {
    panic!("unexpected verification");
}
async fn no_post(_: &StoredAccount, _: &str, _: Uuid) -> Result<ResetOutcome> {
    panic!("unexpected redemption");
}

#[test]
fn only_unspent_codex_credits_in_the_final_minute_are_eligible() {
    let now = now_ms();
    assert!(!due(now + 60_001, now));
    assert!(due(now + 60_000, now));
    assert!(due(now + 1, now));
    assert!(!due(now, now));
    assert!(!due(now - 1, now));
    let state = AutoWarmupState::default();
    let mut credits = list(now + 20_000);
    let original = credits.credits[0].clone();
    assert_eq!(
        upcoming(&state, &credits, now),
        Some(("credit-A", now + 20_000))
    );
    for (field, value) in [
        ("status", "redeeming"),
        ("status", "redeemed"),
        ("status", "unknown"),
        ("id", "  "),
        ("reset_type", "other"),
        ("redeemed_at", "some time"),
        ("redeem_started_at", "started"),
        ("expires_at", "yesterday"),
    ] {
        let mut json = serde_json::to_value(&original).unwrap();
        json[field] = value.into();
        credits.credits[0] = serde_json::from_value(json).unwrap();
        assert!(upcoming(&state, &credits, now).is_none());
    }
    credits.credits[0].expires_at = None;
    assert!(upcoming(&state, &credits, now).is_none());
    credits.credits[0] = original;
    credits.available_count = 0;
    assert!(upcoming(&state, &credits, now).is_none());
    assert!(upcoming(&state, &list(now), now).is_none());
}

#[tokio::test]
async fn consent_is_per_identity_independent_of_warmup_and_never_exported_as_a_token() {
    let _home = TestHome::new();
    let user = add_account(account("first", "me", "team")).unwrap();
    let credits = list(now_ms() + 45_000);
    let policy = set_policy(serde_json::from_value(json!({"enabledAll":true})).unwrap()).unwrap();
    assert!(policy.redeem_account_ids.is_empty());
    check_credits(&user, &credits, no_get, no_post)
        .await
        .unwrap();

    let api = add_account(StoredAccount::new_api_key("key".into(), "private".into())).unwrap();
    assert!(choose(&api, true).is_err());
    let granted = choose(&user, true).unwrap();
    assert_eq!(granted.redeem_account_ids, vec![user.id.clone()]);
    for mut other in [
        account("alias", "other", "team"),
        account("alias", "me", "other"),
    ] {
        other.id.clone_from(&user.id);
        check_credits(&other, &credits, no_get, no_post)
            .await
            .unwrap();
    }
    let db = serde_json::to_string(&load_state().unwrap()).unwrap();
    assert!(!db.contains("team") && !db.contains("test-access"));
    forget(&user.id).unwrap();
    assert!(load_state().unwrap().redeem_accounts.is_empty());
}

#[tokio::test]
async fn arms_for_expiry_and_rechecks_the_same_credit_and_consent() {
    let _home = TestHome::new();
    let user = fixture();
    let now = now_ms();
    let future = list(now + 119_000);
    assert_eq!(
        check_credits(&user, &future, no_get, no_post)
            .await
            .unwrap(),
        now + 59_000
    );
    let credits = list(now + 50_000);
    let mut changed = credits.clone();
    changed.credits[0].id = "credit-B".into();
    let mut busy = credits.clone();
    busy.credits[0].status = "redeeming".into();
    for stale in [changed, busy, future, list(now - 10)] {
        check_credits(&user, &credits, async |_| Ok(stale.clone()), no_post)
            .await
            .unwrap();
    }
    check_credits(
        &user,
        &credits,
        async |_| {
            choose(&user, false)?;
            Ok(credits.clone())
        },
        no_post,
    )
    .await
    .unwrap();
    assert!(load_state().unwrap().redemption_attempts.is_empty());
}

#[tokio::test]
async fn reservation_precedes_post_and_survives_a_lost_response_and_account_alias() {
    let _home = TestHome::new();
    let user = fixture();
    let other = add_account(account("second", "user", "work")).unwrap();
    choose(&other, true).unwrap();
    let credits = list(now_ms() + 50_000);
    let result = check_credits(
        &user,
        &credits,
        async |_| Ok(credits.clone()),
        async |_, id, request| {
            assert_eq!(id, "credit-A");
            assert_eq!(load_state()?.redemption_attempts[id].request_id, request);
            anyhow::bail!("lost reply")
        },
    )
    .await;
    assert!(result.is_err());
    for acct in [&user, &other] {
        check_credits(acct, &credits, no_get, no_post)
            .await
            .unwrap();
    }
    let view = WarmupPolicy::try_from(&load_state().unwrap()).unwrap();
    assert!(view.last_redemptions[&user.id].outcome.is_none());
    assert!(!serde_json::to_string(&view).unwrap().contains("credit-A"));
}

#[tokio::test]
async fn policy_hides_consent_and_history_if_a_local_id_is_reused() {
    let _home = TestHome::new();
    let original = fixture();
    let credits = list(now_ms() + 40_000);
    check_credits(
        &original,
        &credits,
        async |_| Ok(credits.clone()),
        async |_, _, _| Ok(ResetOutcome::Reset),
    )
    .await
    .unwrap();

    let view = || WarmupPolicy::try_from(&load_state().unwrap()).unwrap();
    assert_eq!(
        view().last_redemptions[&original.id].outcome,
        Some(ResetOutcome::Reset)
    );
    for mut restored in [
        account("restored", "other", "work"),
        account("restored", "user", "other"),
    ] {
        restored.id.clone_from(&original.id);
        crate::auth::mutate_accounts(|store| {
            store.accounts = vec![restored];
            Ok(())
        })
        .unwrap();
        assert!(view().redeem_account_ids.is_empty());
        assert!(view().last_redemptions.is_empty());
        assert!(load_state()
            .unwrap()
            .redemption_attempts
            .contains_key("credit-A"));
    }
    let new_user = get_account(&original.id).unwrap().unwrap();
    let fresh = choose(&new_user, true).unwrap();
    assert_eq!(fresh.redeem_account_ids, vec![original.id]);
    assert!(fresh.last_redemptions.is_empty());
}

#[tokio::test]
async fn failed_verification_can_retry_and_server_outcome_is_preserved() {
    let _home = TestHome::new();
    let user = fixture();
    for (i, outcome) in [
        ResetOutcome::Reset,
        ResetOutcome::NothingToReset,
        ResetOutcome::NoCredit,
        ResetOutcome::AlreadyRedeemed,
    ]
    .into_iter()
    .enumerate()
    {
        let mut credits = list(now_ms() + 45_000);
        let id = format!("c-{i}");
        credits.credits[0].id.clone_from(&id);
        assert!(
            check_credits(&user, &credits, async |_| anyhow::bail!("offline"), no_post)
                .await
                .is_err()
        );
        check_credits(
            &user,
            &credits,
            async |_| Ok(credits.clone()),
            async |_, _, _| Ok(outcome),
        )
        .await
        .unwrap();
        assert_eq!(
            load_state().unwrap().redemption_attempts[&id]
                .report
                .outcome,
            Some(outcome)
        );
        check_credits(&user, &credits, no_get, no_post)
            .await
            .unwrap();
    }
}
