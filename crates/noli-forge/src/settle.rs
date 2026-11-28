//! When a thread settles by itself.

use noli_ui_api::{ChangeRequest, ChangeRequestState, SettleReason, Settlement, ThreadActivity};

/// The user's automatic-settling settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettlePolicy {
    pub on_merge: bool,
    pub on_close: bool,
    /// Settle after this many days without activity; `None` never does.
    pub after_days: Option<u32>,
}

impl Default for SettlePolicy {
    fn default() -> Self {
        Self {
            on_merge: true,
            on_close: true,
            after_days: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SettleInput<'a> {
    pub now_ms: i64,
    /// The thread's latest activity: its creation or latest submitted
    /// prompt, whichever is later. Agent output doesn't count.
    pub latest_activity_ms: i64,
    pub activity: ThreadActivity,
    pub archived: bool,
    pub settlement: &'a Settlement,
    pub changes: &'a [ChangeRequest],
    pub policy: SettlePolicy,
}

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Whether to settle now, and why. `None` keeps the thread as it is.
///
/// - Never while the agent is starting, working, waiting or settling,
///   for an archived or already settled thread, when the user turned
///   automatic settling off, or after a manual unsettle (until new activity
///   clears `kept_active`).
/// - Any open (or never read) linked change blocks every rule, inactivity
///   included: the work isn't finished.
/// - A merged change settles when on-merge is on, a closed one when
///   on-close is on, only if it ended at or after the latest activity: a
///   change that ended before the user kept working says nothing about the
///   new work. Among qualifying changes the latest ending wins.
/// - Otherwise, with an inactivity limit, settles when the latest activity
///   is strictly older than the limit.
///
/// Timestamps that are missing or not positive never qualify.
pub fn settle_decision(input: &SettleInput<'_>) -> Option<SettleReason> {
    let s = input.settlement;
    if input.archived || s.settled || s.kept_active || s.auto_settle_disabled {
        return None;
    }
    if matches!(
        input.activity,
        ThreadActivity::Starting
            | ThreadActivity::Running
            | ThreadActivity::Waiting
            | ThreadActivity::Settling
            | ThreadActivity::NeedsInput
    ) {
        return None;
    }
    if input
        .changes
        .iter()
        .any(|c| c.state == ChangeRequestState::Open)
    {
        return None;
    }
    let activity = input.latest_activity_ms;
    let valid_activity = activity > 0 && activity <= input.now_ms;
    let ended = input
        .changes
        .iter()
        .filter_map(|c| match c.state {
            ChangeRequestState::Merged if input.policy.on_merge => {
                c.merged_ms.map(|t| (t, SettleReason::ChangeMerged))
            }
            ChangeRequestState::Closed if input.policy.on_close => {
                c.closed_ms.map(|t| (t, SettleReason::ChangeClosed))
            }
            _ => None,
        })
        .filter(|(t, _)| *t > 0 && valid_activity && *t >= activity)
        .max_by_key(|(t, _)| *t);
    if let Some((_, reason)) = ended {
        return Some(reason);
    }
    let days = input.policy.after_days.filter(|d| *d > 0)?;
    let limit = i64::from(days).saturating_mul(DAY_MS);
    (valid_activity && input.now_ms - activity > limit).then_some(SettleReason::Inactive)
}

#[cfg(test)]
mod tests {
    use noli_ui_api::{ChangeLinkSource, ForgeKind};

    use super::*;

    const ACT: i64 = 1_000_000;
    const NOW: i64 = 50 * DAY_MS;

    fn change(state: ChangeRequestState, ended: Option<i64>) -> ChangeRequest {
        ChangeRequest {
            forge: ForgeKind::Github,
            host: "github.com".into(),
            repository: "o/r".into(),
            number: 1,
            url: String::new(),
            title: String::new(),
            state,
            draft: false,
            head_branch: "f".into(),
            base_branch: "main".into(),
            checks: None,
            link: ChangeLinkSource::Branch,
            merged_ms: (state == ChangeRequestState::Merged)
                .then_some(ended)
                .flatten(),
            closed_ms: (state == ChangeRequestState::Closed)
                .then_some(ended)
                .flatten(),
            synced_ms: 0,
        }
    }

    fn active() -> Settlement {
        Settlement {
            settled: false,
            settled_ms: None,
            reason: None,
            kept_active: false,
            auto_settle_disabled: false,
        }
    }

    fn decide(
        changes: &[ChangeRequest],
        f: impl FnOnce(&mut SettleInput<'_>),
    ) -> Option<SettleReason> {
        decide_with(&active(), changes, f)
    }

    fn decide_with(
        settlement: &Settlement,
        changes: &[ChangeRequest],
        f: impl FnOnce(&mut SettleInput<'_>),
    ) -> Option<SettleReason> {
        let mut input = SettleInput {
            now_ms: NOW,
            latest_activity_ms: ACT,
            activity: ThreadActivity::Idle,
            archived: false,
            settlement,
            changes,
            policy: SettlePolicy::default(),
        };
        f(&mut input);
        settle_decision(&input)
    }

    #[test]
    fn merge_at_or_after_activity_settles_before_does_not() {
        let merged = |t| [change(ChangeRequestState::Merged, Some(t))];
        assert_eq!(
            decide(&merged(ACT + 1), |_| {}),
            Some(SettleReason::ChangeMerged)
        );
        assert_eq!(
            decide(&merged(ACT), |_| {}),
            Some(SettleReason::ChangeMerged)
        );
        assert_eq!(decide(&merged(ACT - 1), |_| {}), None);
    }

    #[test]
    fn close_follows_its_own_setting() {
        let closed = [change(ChangeRequestState::Closed, Some(ACT + 5))];
        assert_eq!(decide(&closed, |_| {}), Some(SettleReason::ChangeClosed));
        assert_eq!(decide(&closed, |i| i.policy.on_close = false), None);
        // The merge setting doesn't affect closed changes.
        assert_eq!(
            decide(&closed, |i| i.policy.on_merge = false),
            Some(SettleReason::ChangeClosed)
        );
        let merged = [change(ChangeRequestState::Merged, Some(ACT + 5))];
        assert_eq!(decide(&merged, |i| i.policy.on_merge = false), None);
    }

    #[test]
    fn busy_or_opted_out_threads_never_settle() {
        let merged = [change(ChangeRequestState::Merged, Some(ACT + 5))];
        for busy in [
            ThreadActivity::Running,
            ThreadActivity::Waiting,
            ThreadActivity::Starting,
            ThreadActivity::Settling,
            ThreadActivity::NeedsInput,
        ] {
            assert_eq!(decide(&merged, |i| i.activity = busy), None, "{busy:?}");
        }
        assert_eq!(
            decide(&merged, |i| i.activity = ThreadActivity::Failed),
            Some(SettleReason::ChangeMerged)
        );
        assert_eq!(decide(&merged, |i| i.archived = true), None);
        let kept = Settlement {
            kept_active: true,
            ..active()
        };
        assert_eq!(decide_with(&kept, &merged, |_| {}), None);
        let disabled = Settlement {
            auto_settle_disabled: true,
            ..active()
        };
        assert_eq!(decide_with(&disabled, &merged, |_| {}), None);
        let settled = Settlement {
            settled: true,
            ..active()
        };
        assert_eq!(decide_with(&settled, &merged, |_| {}), None);
    }

    #[test]
    fn any_open_change_blocks_every_rule() {
        let mixed = [
            change(ChangeRequestState::Merged, Some(ACT + 5)),
            change(ChangeRequestState::Open, None),
        ];
        assert_eq!(decide(&mixed, |_| {}), None);
        assert_eq!(decide(&mixed, |i| i.policy.after_days = Some(1)), None);
    }

    #[test]
    fn latest_qualifying_change_picks_the_reason() {
        let both = [
            change(ChangeRequestState::Merged, Some(ACT + 5)),
            change(ChangeRequestState::Closed, Some(ACT + 9)),
        ];
        assert_eq!(decide(&both, |_| {}), Some(SettleReason::ChangeClosed));
        assert_eq!(
            decide(&both, |i| i.policy.on_close = false),
            Some(SettleReason::ChangeMerged)
        );
        // One ended before the latest activity, one after: the later counts.
        let split = [
            change(ChangeRequestState::Closed, Some(ACT - 5)),
            change(ChangeRequestState::Merged, Some(ACT + 5)),
        ];
        assert_eq!(decide(&split, |_| {}), Some(SettleReason::ChangeMerged));
    }

    #[test]
    fn invalid_timestamps_never_qualify() {
        assert_eq!(
            decide(&[change(ChangeRequestState::Merged, None)], |_| {}),
            None
        );
        assert_eq!(
            decide(&[change(ChangeRequestState::Merged, Some(0))], |_| {}),
            None
        );
        assert_eq!(
            decide(&[change(ChangeRequestState::Merged, Some(-5))], |i| i
                .latest_activity_ms =
                -10),
            None
        );
        // Activity in the future (clock skew): nothing qualifies, not even inactivity.
        assert_eq!(
            decide(&[change(ChangeRequestState::Merged, Some(NOW + 10))], |i| {
                i.latest_activity_ms = NOW + 5
            }),
            None
        );
        assert_eq!(
            decide(&[], |i| {
                i.latest_activity_ms = 0;
                i.policy.after_days = Some(1)
            }),
            None
        );
    }

    #[test]
    fn inactivity_is_strictly_older_than_the_limit() {
        let days = |d: i64| NOW - d * DAY_MS;
        assert_eq!(decide(&[], |_| {}), None);
        assert_eq!(
            decide(&[], |i| {
                i.policy.after_days = Some(3);
                i.latest_activity_ms = days(3)
            }),
            None
        );
        assert_eq!(
            decide(&[], |i| {
                i.policy.after_days = Some(3);
                i.latest_activity_ms = days(3) - 1
            }),
            Some(SettleReason::Inactive)
        );
        assert_eq!(
            decide(&[], |i| {
                i.policy.after_days = Some(0);
                i.latest_activity_ms = 1
            }),
            None
        );
        // A finished change that ended before the activity falls through to inactivity.
        let old = [change(ChangeRequestState::Merged, Some(1))];
        assert_eq!(
            decide(&old, |i| {
                i.policy.after_days = Some(3);
                i.latest_activity_ms = days(10)
            }),
            Some(SettleReason::Inactive)
        );
    }
}
