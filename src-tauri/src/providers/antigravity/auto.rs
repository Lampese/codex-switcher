//! Auto warm-up for Antigravity. An open window says when it ends, so nothing is
//! asked before that: `agy` runs once per window, not on a short timer.

use std::fs;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Runtime};

use super::{Agy, AntigravityWarmup, Group, GroupOutcome, FIVE_HOURS, FULL, STATE};
use crate::auth::get_config_dir;
use crate::providers::storage::{claim_accounts, write_private_file};

const FILE: &str = "antigravity-auto-warmup.json";
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Google may need a moment to close a window.
const AFTER_RESET_SECS: i64 = 30;
/// Right after a reset, Google can show an unused window as open for a while. As
/// measured, that was over within 48 minutes, so a new one is looked at again.
const NEW_WINDOW_SECS: i64 = 60 * 60;
const LOOK_AGAIN_SECS: i64 = 15 * 60;
/// Waits after the first, second and further failures.
const RETRY_MINUTES: [i64; 6] = [2, 15, 30, 60, 120, 300];

static FILE_LOCK: Mutex<()> = Mutex::new(());

/// What is kept on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    enabled: bool,
    email: Option<String>,
    /// The account whose Claude and GPT models inside Antigravity may be used too.
    partner_email: Option<String>,
    gemini: Schedule,
    partner: Schedule,
}

/// The groups have windows of their own, so one must not delay the other.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Schedule {
    /// Unix seconds. Nothing runs before; without it, it is time now.
    next_at: Option<i64>,
    failures: u32,
    problem: Option<String>,
}

/// What the tab shows.
#[derive(Debug, Clone, Serialize)]
pub struct AntigravityAuto {
    enabled: bool,
    /// The only account whose Claude and GPT models inside Antigravity it may use.
    partner_email: Option<String>,
    /// The only account it may warm up.
    email: Option<String>,
    /// The next run for any group, or nothing if that is now.
    next_at: Option<i64>,
    problem: Option<String>,
}

impl Settings {
    fn schedule(&mut self, group: Group) -> &mut Schedule {
        match group {
            Group::Gemini => &mut self.gemini,
            Group::Partner => &mut self.partner,
        }
    }

    fn wants(&self, group: Group) -> bool {
        self.enabled && (group == Group::Gemini || self.covers_partner())
    }

    fn covers_partner(&self) -> bool {
        self.partner_email.is_some() && self.partner_email == self.email
    }

    fn due(&mut self, now: i64) -> Vec<Group> {
        let mut groups = vec![Group::Gemini, Group::Partner];
        groups.retain(|group| {
            self.wants(*group) && self.schedule(*group).next_at.is_none_or(|at| at <= now)
        });
        groups
    }

    fn shown(&self) -> AntigravityAuto {
        let mut schedules = vec![&self.gemini];
        schedules.extend(self.covers_partner().then_some(&self.partner));
        let problems: Vec<_> = schedules
            .iter()
            .filter_map(|it| it.problem.clone())
            .collect();
        AntigravityAuto {
            enabled: self.enabled,
            partner_email: self.partner_email.clone(),
            email: self.email.clone(),
            // `None` is smaller than any time: one of them is due now.
            next_at: schedules.iter().map(|it| it.next_at).min().flatten(),
            problem: (!problems.is_empty()).then(|| problems.join(". ")),
        }
    }
}

#[derive(Clone, Serialize)]
struct Finished {
    /// Missing when the run failed.
    done: Option<AntigravityWarmup>,
}

fn update<T>(change: impl FnOnce(&mut Settings) -> Result<T>) -> Result<T> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let path = get_config_dir()?.join(FILE);
    let before: Settings = match fs::read(&path) {
        Ok(text) => serde_json::from_slice(&text).context("Auto warm-up settings are damaged")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(error) => return Err(error).context("Auto warm-up settings could not be read"),
    };
    let mut after = before.clone();
    let result = change(&mut after)?;
    if after != before {
        write_private_file(&path, &serde_json::to_vec_pretty(&after)?)?;
    }
    Ok(result)
}

/// Read or change auto warm-up. `None` leaves a value as it is; `email` is the
/// account on the screen when something is switched on.
pub fn configure(
    enabled: Option<bool>,
    with_partner: Option<bool>,
    email: Option<String>,
) -> Result<AntigravityAuto> {
    if enabled.is_some() || with_partner.is_some() {
        // Another running copy would act on it.
        claim_accounts()?;
    }
    update(|auto| {
        if let Some(enabled) = enabled {
            if enabled {
                auto.email = Some(email.clone().context("Read the quota first")?);
            }
            auto.enabled = enabled;
            auto.gemini = Schedule::default();
            auto.partner = Schedule::default();
        }
        if let Some(with_partner) = with_partner {
            auto.partner_email = match with_partner {
                true => Some(email.context("Read the quota first")?),
                false => None,
            };
            auto.partner = Schedule::default();
        }
        Ok(auto.shown())
    })
}

/// Whether the user chose to warm up this account's Claude and GPT models too.
pub(super) fn is_partner_wanted(email: &str) -> bool {
    update(|auto| Ok(auto.partner_email.as_deref() == Some(email))).unwrap_or(false)
}

/// When this group is to run again after `result`.
fn plan(group: Group, result: &Result<AntigravityWarmup>, failures: u32, now: i64) -> Schedule {
    let retry = |failures: u32, problem: String| {
        let step = (failures as usize).min(RETRY_MINUTES.len() - 1);
        Schedule {
            next_at: Some(now + RETRY_MINUTES[step] * 60),
            failures: failures + 1,
            problem: Some(problem),
        }
    };
    let done = match result {
        Ok(done) if done.groups.is_empty() => {
            let problem = "another account is signed in to Antigravity";
            return retry(failures, problem.to_string());
        }
        Ok(done) => done,
        Err(error) => return retry(failures, format!("{error:#}")),
    };
    let label = group.label();
    let Some(it) = done.groups.iter().find(|it| it.id == group) else {
        return retry(failures, format!("{label}: no result"));
    };
    let is_weekly = match it.outcome {
        GroupOutcome::Started | GroupOutcome::AlreadyOpen => false,
        GroupOutcome::Skipped if !done.quota.has_weekly_quota(group) => true,
        outcome => {
            // A message may have gone out: never follow it up quickly.
            let is_sent = outcome != GroupOutcome::Skipped;
            let detail = it.detail.as_deref().unwrap_or("window not confirmed");
            return retry(
                failures.max(u32::from(is_sent)),
                format!("{label}: {detail}"),
            );
        }
    };
    let bucket = done.quota.bucket(group, is_weekly);
    let Some(resets_at) = bucket.and_then(|bucket| bucket.resets_at) else {
        return retry(failures, format!("{label}: no reset time is known"));
    };
    let is_doubtful = it.outcome == GroupOutcome::AlreadyOpen
        && bucket.is_some_and(|bucket| bucket.remaining >= FULL)
        && now - (resets_at - FIVE_HOURS) < NEW_WINDOW_SECS;
    Schedule {
        next_at: Some(if is_doubtful {
            now + LOOK_AGAIN_SECS
        } else {
            resets_at.max(now) + AFTER_RESET_SECS
        }),
        ..Default::default()
    }
}

enum Turn {
    NotDue,
    Failed,
    Done(AntigravityWarmup),
}

async fn run_if_due(agy: impl FnOnce() -> Result<Agy>) -> Result<Turn> {
    let now = || Utc::now().timestamp();
    if update(|auto| Ok(auto.due(now())))?.is_empty() {
        return Ok(Turn::NotDue);
    }
    // Two running copies would both send.
    claim_accounts()?;
    // A click may be running. What it opened, and a change of the settings, count.
    let mut state = STATE.lock().await;
    let (mut started, due) = update(|auto| {
        let due = auto.due(now());
        for group in &due {
            // Noted first: if the app ends meanwhile, the message is not repeated soon.
            auto.schedule(*group).next_at = Some(now() + RETRY_MINUTES[1] * 60);
        }
        Ok((auto.clone(), due))
    })?;
    if due.is_empty() {
        return Ok(Turn::NotDue);
    }
    // Asked again before each step: switching it off stops what has not begun.
    let expected = started.clone();
    let is_wanted = |group: Group| {
        let is_same = update(|auto| {
            let is_same = auto.email == expected.email
                && *auto.schedule(group) == *expected.clone().schedule(group);
            Ok(auto.wants(group) && is_same)
        });
        is_same.unwrap_or(false)
    };
    let result = async {
        let email = expected.email.as_deref().context("Switch it on again")?;
        agy()?.warmup(&mut state, email, &due, &is_wanted).await
    }
    .await;
    state.take(&result);
    update(|auto| {
        for group in &due {
            let before = started.schedule(*group).clone();
            // Settings changed during the run start over.
            if auto.email == started.email && *auto.schedule(*group) == before {
                *auto.schedule(*group) = plan(*group, &result, before.failures, now());
            }
        }
        Ok(())
    })?;
    Ok(result.map_or(Turn::Failed, Turn::Done))
}

pub fn spawn_scheduler<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match run_if_due(Agy::installed).await {
                Ok(Turn::NotDue) => {}
                Ok(turn) => {
                    let done = match turn {
                        Turn::Done(done) => Some(done),
                        _ => None,
                    };
                    #[cfg(desktop)]
                    crate::tray::refresh(&app);
                    let _ = app.emit("antigravity-auto-finished", Finished { done });
                }
                Err(error) => eprintln!("Antigravity auto warm-up failed: {error:#}"),
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::tests::{at, closed, quota, Fake};
    use super::*;
    use serde_json::Value;

    fn settings() -> Settings {
        update(|auto| Ok(auto.clone())).unwrap()
    }

    /// A pretended `agy` that nobody has sent a message to yet.
    async fn fresh(quotas: &[Value]) -> Fake {
        let mut state = STATE.lock().await;
        state.sent.clear();
        state.last = None;
        *super::super::LAST.lock().unwrap() = None;
        Fake::new(quotas)
    }

    fn switch_on(email: &str, with_partner: bool) {
        configure(Some(true), Some(with_partner), Some(email.to_string())).unwrap();
    }

    fn opened() -> Value {
        quota(0.99.into(), at(18_000), 0.8)
    }

    async fn run(fake: &Fake) -> Turn {
        run_if_due(|| Ok(fake.agy.clone())).await.unwrap()
    }

    async fn wait_for_call(fake: &Fake, call: &str) {
        let called = async {
            while fake.calls(call) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let limit = Duration::from_secs(20);
        let result = tokio::time::timeout(limit, called).await;
        assert!(result.is_ok(), "agy was not called with {call}");
    }

    /// Runs and changes the settings once `agy` was called like this.
    async fn run_and_change(fake: &Fake, call: &str, change: impl FnOnce()) {
        let watch = async {
            wait_for_call(fake, call).await;
            change();
        };
        let _ = tokio::join!(run(fake), watch);
    }

    // One test, because the settings file and the shared state are the same for all.
    #[tokio::test]
    async fn auto_runs_once_per_window_and_stops_when_told() {
        let _home = crate::auth::test_support::TestHome::new();
        let fake = fresh(&[closed(), opened()]).await;
        assert!(matches!(run(&fake).await, Turn::NotDue));
        assert_eq!(fake.calls("usage"), 0);
        assert!(configure(Some(true), None, None).is_err());

        // Gemini only, then quiet until its window ends.
        switch_on("a@example.com", false);
        assert!(matches!(run(&fake).await, Turn::Done(done) if done.groups.len() == 1));
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (1, 2));
        let wait = settings().gemini.next_at.unwrap() - Utc::now().timestamp();
        assert!((17_990..=18_030).contains(&wait), "{wait}");
        assert!(matches!(run(&fake).await, Turn::NotDue));
        assert_eq!(fake.calls("usage"), 2);

        // At the end of a window that the user has opened again: no message.
        update(|auto| Ok(auto.gemini.next_at = Some(0))).unwrap();
        run(&fake).await;
        assert_eq!((fake.calls("-p"), fake.calls("usage")), (1, 3));

        // Only the group whose turn it is; the other keeps its time and failures.
        let fake = fresh(&[closed(), opened()]).await;
        switch_on("a@example.com", true);
        let later = Schedule {
            next_at: Some(Utc::now().timestamp() + 7_200),
            failures: 4,
            problem: Some("old".to_string()),
        };
        update(|auto| Ok(auto.partner = later.clone())).unwrap();
        run(&fake).await;
        assert_eq!((fake.calls("-p"), settings().partner), (1, later));

        // Switched off while the models are listed: nothing is sent.
        let fake = fresh(&[closed(), opened()]).await;
        fake.set("slow-models", "");
        switch_on("a@example.com", true);
        let off = || drop(configure(Some(false), None, None).unwrap());
        run_and_change(&fake, "models", off).await;
        assert_eq!(fake.calls("-p"), 0);
        assert!(!settings().enabled);

        // Switched off while it waits for a second look: no further reading.
        let mut fake = fresh(&[quota(1.into(), at(17_970), 0.8)]).await;
        fake.agy.pair_gap = 1;
        switch_on("a@example.com", true);
        run_and_change(&fake, "usage", off).await;
        assert_eq!((fake.calls("usage"), fake.calls("-p")), (1, 0));

        // Claude & GPT taken out while Gemini gets its message: only that one.
        let fake = fresh(&[closed(), opened()]).await;
        fake.set("slow-send", "");
        switch_on("a@example.com", true);
        let without = || drop(configure(None, Some(false), None).unwrap());
        run_and_change(&fake, "-p", without).await;
        assert_eq!(fake.calls("-p"), 1);
        assert_eq!(settings().gemini.failures, 0);

        // Signed out right after the message: the reading before it is not shown.
        let is_shown = || super::super::last_usage().is_some();
        let fake = fresh(&[closed()]).await;
        fake.set("sign-out", "1");
        switch_on("a@example.com", false);
        assert!(matches!(run(&fake).await, Turn::Done(_)));
        assert_eq!((fake.calls("-p"), is_shown()), (1, false));
        STATE.lock().await.remember(&Fake::parsed(&opened()));
        assert!(is_shown());
        fake.set("sign-out", "0");
        let agy = fake.agy.clone();
        let read = super::super::read_with(|| Ok(agy), true).await;
        assert!(read.is_err() && !is_shown());

        // The choice for one account does not count for another, whatever auto does.
        let partner_wanted =
            || ["a", "b"].map(|it| is_partner_wanted(&format!("{it}@example.com")));
        switch_on("a@example.com", true);
        off();
        assert_eq!(partner_wanted(), [true, false]);
        configure(Some(true), None, Some("b@example.com".to_string())).unwrap();
        assert!(!settings().wants(Group::Partner));
        off();
        let fake = fresh(&[closed(), opened()]).await;
        without();
        let choose = |email: &str| configure(None, Some(true), Some(email.to_string())).unwrap();
        choose("b@example.com");
        let timed = |fake: &Fake| {
            let agy = fake.agy.clone();
            async move { super::super::timed(|| Ok(agy), "a@example.com").await }
        };
        assert_eq!(timed(&fake).await.unwrap().groups.len(), 1);
        assert_eq!(fake.calls("-p"), 1);

        // The timer is switched off while its run waits for another one.
        let fake = fresh(&[closed(), opened()]).await;
        let other_run = STATE.lock().await;
        let switched_off = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            super::super::stop_timed();
            drop(other_run);
        };
        let (stopped, ()) = tokio::join!(timed(&fake), switched_off);
        assert!(stopped.is_err());
        assert_eq!((fake.calls("usage"), fake.calls("-p")), (0, 0));

        // And its Claude & GPT part while the models are listed.
        fake.set("slow-models", "");
        choose("a@example.com");
        let watch = async {
            wait_for_call(&fake, "models").await;
            without();
        };
        let _ = tokio::join!(timed(&fake), watch);
        assert_eq!(fake.calls("-p"), 1);

        // The tray waits for a run whose reading fails: it does not ask again.
        let fake = fresh(&[Value::Null]).await;
        let read = |is_asked| super::super::read_with(|| Ok(fake.agy.clone()), is_asked);
        // Both are in the queue before the first one starts.
        let held = STATE.lock().await;
        let (failed, read_after, ()) =
            tokio::join!(timed(&fake), read(false), async move { drop(held) });
        assert!(failed.is_err() && read_after.is_err());
        assert_eq!(fake.calls("usage"), 1);
        assert!(read(true).await.is_err());
        assert_eq!(fake.calls("usage"), 2);

        // Another account is signed in.
        let other = fresh(&[closed()]).await;
        switch_on("b@example.com", false);
        run(&other).await;
        assert_eq!((other.calls("-p"), other.calls("usage")), (0, 1));
        assert!(settings().shown().problem.is_some());
        assert!(matches!(run(&other).await, Turn::NotDue));

        // A failed run is told apart from none.
        switch_on("a@example.com", false);
        let missing = run_if_due(|| anyhow::bail!("agy is not installed")).await;
        assert!(matches!(missing.unwrap(), Turn::Failed));
        assert_eq!(settings().gemini.failures, 1);
    }

    #[test]
    fn groups_wait_for_themselves_and_a_message_is_never_repeated_quickly() {
        let minutes = |schedule: &Schedule| (schedule.next_at.unwrap() - 1_000) / 60;
        for (failures, wait) in [(0, 2), (1, 15), (5, 300), (50, 300)] {
            let failed = Err(anyhow::anyhow!("offline"));
            let next = plan(Group::Gemini, &failed, failures, 1_000);
            assert_eq!((minutes(&next), next.failures), (wait, failures + 1));
        }

        let done = |gemini, partner, weekly: f64| {
            let mut quota = Fake::parsed(&quota(0.9.into(), Value::Null, weekly));
            for bucket in &mut quota.buckets {
                bucket.resets_at = Some(if bucket.is_weekly { 500_000 } else { 1_120 });
            }
            let groups = vec![
                Group::Gemini.result(gemini, None),
                Group::Partner.result(partner, None),
            ];
            Ok(AntigravityWarmup {
                quota,
                groups,
                is_signed_out: false,
            })
        };
        use GroupOutcome::{AlreadyOpen, Skipped, Unconfirmed};
        // Gemini's window ends in two minutes, whatever happens to the other one.
        let result = done(AlreadyOpen, Unconfirmed, 0.8);
        assert_eq!(plan(Group::Gemini, &result, 0, 1_000).next_at, Some(1_150));
        assert_eq!(minutes(&plan(Group::Partner, &result, 0, 1_000)), 15);
        // Unclear for Gemini is no reason to follow up the other's message soon.
        let result = done(Skipped, Unconfirmed, 0.8);
        assert_eq!(minutes(&plan(Group::Gemini, &result, 0, 1_000)), 2);
        assert_eq!(minutes(&plan(Group::Partner, &result, 0, 1_000)), 15);
        // Shown as open right after a reset, but unused: look again for an hour.
        let shown_open = |left: f64, outcome, age: i64| {
            let mut result = done(outcome, Skipped, 0.8);
            let quota = &mut result.as_mut().unwrap().quota;
            for bucket in quota.buckets.iter_mut().filter(|bucket| !bucket.is_weekly) {
                bucket.remaining = left;
                bucket.resets_at = Some(1_000 - age + FIVE_HOURS);
            }
            minutes(&plan(Group::Gemini, &result, 0, 1_000))
        };
        assert_eq!(shown_open(1.0, AlreadyOpen, 60), 15);
        assert_eq!(shown_open(1.0, AlreadyOpen, 3_599), 15);
        assert_eq!(shown_open(1.0, AlreadyOpen, 3_600), 240);
        // One that was used, or that our own message opened, is trusted.
        assert_eq!(shown_open(0.99, AlreadyOpen, 60), 299);
        assert_eq!(shown_open(1.0, GroupOutcome::Started, 60), 299);
        // Used up for the week: wait for that.
        let result = done(Skipped, Skipped, 0.0);
        assert_eq!(
            plan(Group::Gemini, &result, 3, 1_000).next_at,
            Some(500_030)
        );
    }
}
