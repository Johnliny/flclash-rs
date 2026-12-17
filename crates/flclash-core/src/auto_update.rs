//! Subscription auto-update scheduling.
//!
//! Owner: core-data (B).
//!
//! A deterministic, side-effect-free state machine used by the GUI scheduler
//! loop to decide when URL profiles are due for a refresh, to deduplicate
//! in-flight refreshes and to back off after failures.  The scheduler never
//! performs network I/O and never touches the store: the caller passes the
//! current profiles and a "now" timestamp (Unix seconds) and runs
//! [`refresh_url_profile`](crate::profile::refresh_url_profile) for every id
//! returned by [`AutoUpdateScheduler::poll`], reporting each outcome through
//! [`AutoUpdateScheduler::complete`].
//!
//! Scheduling rules:
//!
//! * A profile is eligible when it is a [`ProfileType::Url`] profile with
//!   `auto_update` enabled and a non-zero `auto_update_interval_ms`.
//! * `interval_secs = max(interval_ms / 1000, 1)` (floored to whole seconds,
//!   at least one second).  `profile.last_update` and `now_secs` are both Unix
//!   seconds.
//! * `due_at = max(last_update + interval_secs, retry_at)`, where `retry_at` is
//!   set after a failed update and absent otherwise.
//! * A profile is due when `now_secs >= due_at` and it is not already in
//!   flight.
//! * After a failed update, the next attempt is delayed by
//!   `backoff = (interval_secs / 2).clamp(60, 1800)` seconds.
//! * A successful update clears the retry state, so the next attempt follows
//!   the regular `last_update + interval` schedule again.

use std::collections::{HashMap, HashSet};

use crate::model::{Profile, ProfileType};

/// Minimum backoff after a failed subscription update (seconds).
const MIN_BACKOFF_SECS: i64 = 60;
/// Maximum backoff after a failed subscription update (seconds).
const MAX_BACKOFF_SECS: i64 = 1_800;
/// Fallback interval (seconds) used only when a completion is reported for an
/// id the scheduler has never seen.  With the 24 h default interval the
/// backoff clamps to [`MAX_BACKOFF_SECS`].
const DEFAULT_INTERVAL_SECS: i64 = 86_400;

/// Subscription auto-update scheduler.
///
/// The type is a plain value (no locks and no background task); the caller
/// owns it and drives it from its timer loop.  See the module documentation
/// for the scheduling rules.
#[derive(Debug, Clone)]
pub struct AutoUpdateScheduler {
    /// Ids currently being refreshed, mapped to the interval (seconds) captured
    /// when they were scheduled, so [`Self::complete`] can compute the backoff.
    in_flight: HashMap<i64, i64>,
    /// Last known interval (seconds) for every eligible profile seen by
    /// [`Self::poll`]; used as a fallback when a completion arrives for an id
    /// that is no longer in flight (for example a duplicate completion report).
    intervals: HashMap<i64, i64>,
    /// Earliest retry timestamp (Unix seconds) after a failed update.
    retry_at: HashMap<i64, i64>,
}

impl Default for AutoUpdateScheduler {
    fn default() -> Self {
        Self {
            in_flight: HashMap::new(),
            intervals: HashMap::new(),
            retry_at: HashMap::new(),
        }
    }
}

impl AutoUpdateScheduler {
    /// Create an empty scheduler (identical to [`Default::default`]).
    pub fn new() -> Self {
        Self::default()
    }

    /// Eligible URL profiles whose scheduled update is due at `now_secs`.
    ///
    /// The returned ids are marked in flight, so a second poll with the same
    /// profiles and timestamp returns nothing until each id is reported through
    /// [`Self::complete`].  Ids are returned in the order of `profiles`.
    pub fn poll(&mut self, profiles: &[Profile], now_secs: i64) -> Vec<i64> {
        let mut due = Vec::new();
        for profile in profiles {
            let Some(interval_secs) = eligible_interval_secs(profile) else {
                continue;
            };
            self.intervals.insert(profile.id, interval_secs);
            if self.in_flight.contains_key(&profile.id) {
                continue;
            }
            let due_at = due_at(
                profile,
                interval_secs,
                self.retry_at.get(&profile.id).copied(),
            );
            if now_secs >= due_at {
                self.in_flight.insert(profile.id, interval_secs);
                due.push(profile.id);
            }
        }
        due
    }

    /// Completion report for an in-flight id.
    ///
    /// `ok == true` clears the retry state and the in-flight mark, so the next
    /// attempt follows the regular `last_update + interval` schedule (assuming
    /// the caller persisted the new `last_update`).  `ok == false` clears the
    /// in-flight mark and sets `retry_at = now_secs + backoff`, where
    /// `backoff = (interval_secs / 2).clamp(60, 1800)`.
    ///
    /// Completing an id that is not in flight is tolerated: a success still
    /// clears any retry state, and a failure still schedules a backoff retry
    /// using the last known interval for that id.
    pub fn complete(&mut self, id: i64, ok: bool, now_secs: i64) {
        let scheduled_interval = self.in_flight.remove(&id);
        if ok {
            self.retry_at.remove(&id);
            return;
        }
        let interval_secs = scheduled_interval
            .or_else(|| self.intervals.get(&id).copied())
            .unwrap_or(DEFAULT_INTERVAL_SECS);
        let backoff = (interval_secs / 2).clamp(MIN_BACKOFF_SECS, MAX_BACKOFF_SECS);
        self.retry_at.insert(id, now_secs.saturating_add(backoff));
    }

    /// Whether `id` currently has a scheduled update in flight.
    pub fn in_flight(&self, id: i64) -> bool {
        self.in_flight.contains_key(&id)
    }

    /// Next scheduled attempt timestamp: the minimum over eligible profiles of
    /// `max(last_update + interval_secs, retry_at)`, or `None` when no profile
    /// is eligible.
    ///
    /// In-flight profiles still contribute their scheduled timestamp (which may
    /// be in the past); callers that sleep until this timestamp should clamp the
    /// sleep to their own polling tick and skip ids already in flight.
    pub fn next_due_at(&self, profiles: &[Profile]) -> Option<i64> {
        profiles
            .iter()
            .filter_map(|profile| {
                let interval_secs = eligible_interval_secs(profile)?;
                Some(due_at(
                    profile,
                    interval_secs,
                    self.retry_at.get(&profile.id).copied(),
                ))
            })
            .min()
    }

    /// Drop internal state for ids no longer present in `profiles`.
    ///
    /// In-flight marks and retry state for ids that are still present are kept,
    /// even if the profile has since become ineligible (for example
    /// `auto_update` was switched off): an in-flight refresh still has to be
    /// reported through [`Self::complete`].
    pub fn retain_profiles(&mut self, profiles: &[Profile]) {
        let present: HashSet<i64> = profiles.iter().map(|profile| profile.id).collect();
        self.in_flight.retain(|id, _| present.contains(id));
        self.intervals.retain(|id, _| present.contains(id));
        self.retry_at.retain(|id, _| present.contains(id));
    }
}

/// Interval in whole seconds for an eligible profile, or `None` when the
/// profile must not be auto-updated: URL profiles only, `auto_update` enabled,
/// and a non-zero interval.
fn eligible_interval_secs(profile: &Profile) -> Option<i64> {
    if profile.kind != ProfileType::Url
        || !profile.auto_update
        || profile.auto_update_interval_ms == 0
    {
        return None;
    }
    let interval_secs = profile.auto_update_interval_ms / 1_000;
    let interval_secs = interval_secs.min(i64::MAX as u64) as i64;
    Some(interval_secs.max(1))
}

/// `max(last_update + interval_secs, retry_at)` with saturating arithmetic.
fn due_at(profile: &Profile, interval_secs: i64, retry_at: Option<i64>) -> i64 {
    let scheduled = profile.last_update.saturating_add(interval_secs);
    match retry_at {
        Some(retry) => scheduled.max(retry),
        None => scheduled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE_MS: u64 = 60_000;
    const HOUR_MS: u64 = 3_600_000;
    const DAY_MS: u64 = 86_400_000;

    fn profile(
        id: i64,
        kind: ProfileType,
        last_update: i64,
        auto_update: bool,
        interval_ms: u64,
    ) -> Profile {
        Profile {
            id,
            kind,
            last_update,
            auto_update,
            auto_update_interval_ms: interval_ms,
            ..Profile::default()
        }
    }

    fn url(id: i64, last_update: i64, interval_ms: u64) -> Profile {
        profile(id, ProfileType::Url, last_update, true, interval_ms)
    }

    #[test]
    fn new_and_default_start_without_state() {
        let mut scheduler = AutoUpdateScheduler::new();
        assert!(!scheduler.in_flight(1));
        assert_eq!(scheduler.next_due_at(&[]), None);
        assert_eq!(scheduler.poll(&[], 1_000), Vec::<i64>::new());

        let mut default = AutoUpdateScheduler::default();
        assert!(!default.in_flight(1));
        default.retain_profiles(&[]);
        assert_eq!(default.next_due_at(&[]), None);
    }

    #[test]
    fn polls_when_interval_has_elapsed_and_not_before() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 1_000, MINUTE_MS); // due at 1060
        assert!(scheduler.poll(std::slice::from_ref(&p), 1_059).is_empty());
        assert!(!scheduler.in_flight(1));
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 1_060), vec![1]);
        assert!(scheduler.in_flight(1));
    }

    #[test]
    fn interval_is_floored_to_whole_seconds_with_a_one_second_minimum() {
        // 2500 ms -> 2 s: last_update 100 is due at 102, not at 101.
        let mut scheduler = AutoUpdateScheduler::new();
        let two_secs = url(1, 100, 2_500);
        assert!(scheduler
            .poll(std::slice::from_ref(&two_secs), 101)
            .is_empty());
        assert_eq!(scheduler.poll(&[two_secs], 102), vec![1]);

        // 999 ms and 500 ms both floor to 0 and are lifted to the 1 s minimum.
        let mut scheduler = AutoUpdateScheduler::new();
        let sub_second_999 = url(2, 100, 999);
        assert!(scheduler
            .poll(std::slice::from_ref(&sub_second_999), 100)
            .is_empty());
        assert_eq!(scheduler.poll(&[sub_second_999], 101), vec![2]);

        let mut scheduler = AutoUpdateScheduler::new();
        let sub_second_500 = url(3, 100, 500);
        assert!(scheduler
            .poll(std::slice::from_ref(&sub_second_500), 100)
            .is_empty());
        assert_eq!(scheduler.poll(&[sub_second_500], 101), vec![3]);
    }

    #[test]
    fn auto_update_disabled_profiles_are_never_due() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p = profile(1, ProfileType::Url, 0, false, HOUR_MS);
        assert!(scheduler
            .poll(std::slice::from_ref(&p), i64::MAX)
            .is_empty());
        assert!(!scheduler.in_flight(1));
        assert_eq!(scheduler.next_due_at(&[p]), None);
    }

    #[test]
    fn non_url_profiles_are_never_due() {
        let mut scheduler = AutoUpdateScheduler::new();
        let file = profile(1, ProfileType::File, 0, true, 1_000);
        let custom = profile(2, ProfileType::Custom, 0, true, 1_000);
        let profiles = [file, custom];
        assert!(scheduler.poll(&profiles, i64::MAX).is_empty());
        assert!(!scheduler.in_flight(1));
        assert!(!scheduler.in_flight(2));
        assert_eq!(scheduler.next_due_at(&profiles), None);
    }

    #[test]
    fn zero_interval_profiles_are_never_due() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, 0);
        assert!(scheduler
            .poll(std::slice::from_ref(&p), i64::MAX)
            .is_empty());
        assert!(!scheduler.in_flight(1));
        assert_eq!(scheduler.next_due_at(&[p]), None);
    }

    #[test]
    fn eligibility_does_not_require_a_url_string() {
        // Eligibility only inspects kind, auto_update and the interval; a URL
        // profile with an empty URL string is still scheduled (the refresh
        // itself reports the failure and backoff applies).
        let mut scheduler = AutoUpdateScheduler::new();
        let mut p = url(1, 0, MINUTE_MS);
        p.url.clear();
        assert_eq!(scheduler.poll(&[p], 60), vec![1]);
    }

    #[test]
    fn in_flight_ids_are_not_returned_twice() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, MINUTE_MS); // due at 60
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 60), vec![1]);
        assert!(scheduler.in_flight(1));
        assert!(scheduler.poll(std::slice::from_ref(&p), 60).is_empty());
        assert!(scheduler
            .poll(std::slice::from_ref(&p), 10_000_000)
            .is_empty());
        assert!(scheduler.in_flight(1));
    }

    #[test]
    fn multiple_profiles_return_only_due_ids_in_order() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p1 = url(1, 1_000, DAY_MS); // scheduled 87400, not due at 2000
        let p2 = url(2, 1_000, MINUTE_MS); // due at 1060
        let p3 = profile(3, ProfileType::File, 0, true, 1_000); // ineligible
        let p4 = url(4, 0, 10_000); // due at 10
        let p5 = profile(5, ProfileType::Url, 0, false, 1_000); // auto_update off
        let profiles = [p1, p2, p3, p4, p5];
        assert_eq!(scheduler.poll(&profiles, 2_000), vec![2, 4]);
        assert!(!scheduler.in_flight(1));
        assert!(scheduler.in_flight(2));
        assert!(!scheduler.in_flight(3));
        assert!(scheduler.in_flight(4));
        assert!(!scheduler.in_flight(5));
    }

    #[test]
    fn failure_sets_backoff_retry_then_retries() {
        // Interval 10 min = 600 s -> backoff = 300 s (inside the 60..=1800 clamp).
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, 10 * MINUTE_MS); // due at 600
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 600), vec![1]);
        scheduler.complete(1, false, 600);
        assert!(!scheduler.in_flight(1));
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(900));
        assert!(scheduler.poll(std::slice::from_ref(&p), 899).is_empty());
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 900), vec![1]);

        // A second failure at the retry attempt computes a fresh backoff.
        scheduler.complete(1, false, 900);
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(1_200));
        assert!(scheduler.poll(std::slice::from_ref(&p), 1_199).is_empty());
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 1_200), vec![1]);

        // Success on the third attempt clears the retry state; the caller
        // persists the new last_update and the regular interval applies.
        scheduler.complete(1, true, 1_200);
        let mut updated = p;
        updated.last_update = 1_200;
        assert_eq!(scheduler.next_due_at(&[updated.clone()]), Some(1_800));
        assert!(scheduler
            .poll(std::slice::from_ref(&updated), 1_799)
            .is_empty());
        assert_eq!(scheduler.poll(&[updated], 1_800), vec![1]);
    }

    #[test]
    fn backoff_clamps_to_sixty_seconds_minimum() {
        // 30 s interval -> half is 15 s -> clamped up to 60 s.
        let mut scheduler = AutoUpdateScheduler::new();
        let short = url(1, 970, 30_000); // scheduled 1000
        assert_eq!(scheduler.poll(std::slice::from_ref(&short), 1_000), vec![1]);
        scheduler.complete(1, false, 1_000);
        assert_eq!(scheduler.next_due_at(&[short.clone()]), Some(1_060));
        assert!(scheduler
            .poll(std::slice::from_ref(&short), 1_059)
            .is_empty());
        assert_eq!(scheduler.poll(&[short], 1_060), vec![1]);

        // 60 s interval -> half is 30 s -> also clamped to 60 s.
        let mut scheduler = AutoUpdateScheduler::new();
        let minute = url(2, 940, 60_000); // scheduled 1000
        assert_eq!(
            scheduler.poll(std::slice::from_ref(&minute), 1_000),
            vec![2]
        );
        scheduler.complete(2, false, 1_000);
        assert_eq!(scheduler.next_due_at(&[minute.clone()]), Some(1_060));
        assert!(scheduler
            .poll(std::slice::from_ref(&minute), 1_059)
            .is_empty());
        assert_eq!(scheduler.poll(&[minute], 1_060), vec![2]);
    }

    #[test]
    fn backoff_clamps_to_thirty_minutes_maximum() {
        // 24 h interval -> half is 12 h -> clamped down to 1800 s.
        let mut scheduler = AutoUpdateScheduler::new();
        let daily = url(1, 0, DAY_MS); // scheduled 86400
        assert_eq!(
            scheduler.poll(std::slice::from_ref(&daily), 86_400),
            vec![1]
        );
        scheduler.complete(1, false, 86_400);
        assert_eq!(scheduler.next_due_at(&[daily.clone()]), Some(88_200));
        assert!(scheduler
            .poll(std::slice::from_ref(&daily), 88_199)
            .is_empty());
        assert_eq!(scheduler.poll(&[daily], 88_200), vec![1]);
    }

    #[test]
    fn success_clears_retry_state() {
        // 1 h interval -> backoff 1800 s; failure at due (3600) retries at 5400.
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, HOUR_MS);
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 3_600), vec![1]);
        scheduler.complete(1, false, 3_600);
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(5_400));
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 5_400), vec![1]);
        scheduler.complete(1, true, 5_400);
        assert!(!scheduler.in_flight(1));

        // With the refreshed last_update the regular schedule applies again.
        let mut updated = p;
        updated.last_update = 5_400;
        assert_eq!(scheduler.next_due_at(&[updated.clone()]), Some(9_000));
        assert!(scheduler
            .poll(std::slice::from_ref(&updated), 8_999)
            .is_empty());
        assert_eq!(scheduler.poll(&[updated], 9_000), vec![1]);
    }

    #[test]
    fn success_without_new_poll_clears_retry_state() {
        // 30 s interval with last_update 970: scheduled 1000; backoff = 60 s.
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 970, 30_000);
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 1_000), vec![1]);
        scheduler.complete(1, false, 1_000); // retry at 1060
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(1_060));
        // A success report that arrives without a new poll (for example a
        // duplicate/late completion) still clears the retry state.
        scheduler.complete(1, true, 1_000);
        assert!(!scheduler.in_flight(1));
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(1_000));
        assert_eq!(scheduler.poll(&[p], 1_000), vec![1]);
    }

    #[test]
    fn retry_never_pulls_an_attempt_before_the_regular_interval() {
        // 1 h interval: failure at due (3600) -> retry at 5400.  If the profile
        // was refreshed in the meantime (last_update = 5000), the regular
        // schedule (8600) wins over the earlier retry timestamp.
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, HOUR_MS);
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 3_600), vec![1]);
        scheduler.complete(1, false, 3_600);
        let mut updated = p;
        updated.last_update = 5_000;
        assert_eq!(scheduler.next_due_at(&[updated.clone()]), Some(8_600));
        assert!(scheduler
            .poll(std::slice::from_ref(&updated), 5_400)
            .is_empty());
        assert!(scheduler
            .poll(std::slice::from_ref(&updated), 8_599)
            .is_empty());
        assert_eq!(scheduler.poll(&[updated], 8_600), vec![1]);
    }

    #[test]
    fn next_due_at_picks_the_minimum_over_eligible_profiles() {
        let scheduler = AutoUpdateScheduler::new();
        let p1 = url(1, 1_000, MINUTE_MS); // scheduled 1060
        let p2 = url(2, 1_000, 30_000); // scheduled 1030
        let p3 = url(3, 0, 0); // ineligible: zero interval
        let p4 = profile(4, ProfileType::File, 0, true, 1_000); // ineligible kind
        let mut p5 = url(5, 0, HOUR_MS);
        p5.auto_update = false; // ineligible flag
        assert_eq!(scheduler.next_due_at(&[p1, p2, p3, p4, p5]), Some(1_030));

        // Ineligible-only slices have no next due time.
        let only_ineligible = [
            url(3, 0, 0),
            profile(4, ProfileType::File, 0, true, 1_000),
            profile(5, ProfileType::Url, 0, false, 1_000),
        ];
        assert_eq!(scheduler.next_due_at(&only_ineligible), None);
        assert_eq!(scheduler.next_due_at(&[]), None);
    }

    #[test]
    fn next_due_at_includes_in_flight_profiles_scheduled_time() {
        // The formula is min(max(last_update + interval, retry_at)) over
        // eligible profiles; an in-flight profile still contributes its
        // scheduled timestamp (possibly in the past).
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 1_000, MINUTE_MS); // scheduled 1060
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 1_060), vec![1]);
        assert!(scheduler.in_flight(1));
        assert_eq!(scheduler.next_due_at(&[p]), Some(1_060));
    }

    #[test]
    fn next_due_at_saturates_on_overflow() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, i64::MAX - 10, 1_000); // scheduled i64::MAX - 9
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(i64::MAX - 9));
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), i64::MAX), vec![1]);
        // Failure at the end of time saturates retry_at to i64::MAX.
        scheduler.complete(1, false, i64::MAX);
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(i64::MAX));
        assert_eq!(scheduler.poll(&[p], i64::MAX), vec![1]);
    }

    #[test]
    fn retain_profiles_drops_state_for_removed_ids() {
        let mut scheduler = AutoUpdateScheduler::new();
        let p1 = url(1, 0, HOUR_MS); // scheduled 3600
        let p2 = url(2, 0, 10 * MINUTE_MS); // scheduled 600 -> backoff 300
        let p3 = url(3, 0, 10 * MINUTE_MS); // scheduled 600 -> backoff 300

        // All three are due in one poll at 3600.
        let all = [p1.clone(), p2.clone(), p3.clone()];
        assert_eq!(scheduler.poll(&all, 3_600), vec![1, 2, 3]);
        assert!(scheduler.in_flight(1));
        assert!(scheduler.in_flight(2));
        assert!(scheduler.in_flight(3));

        // p2 and p3 fail -> retry at 3600 + 300 = 3900; p1 stays in flight.
        scheduler.complete(2, false, 3_600);
        scheduler.complete(3, false, 3_600);
        assert!(!scheduler.in_flight(2));
        assert!(!scheduler.in_flight(3));
        assert_eq!(scheduler.next_due_at(&[p2.clone()]), Some(3_900));
        assert_eq!(scheduler.next_due_at(&[p3.clone()]), Some(3_900));

        // p3 disappeared from the profile list: its in-flight/retry state goes
        // away, while p1's in-flight mark and p2's retry state are kept.
        scheduler.retain_profiles(&[p1.clone(), p2.clone()]);
        assert!(
            scheduler.in_flight(1),
            "in-flight state for present ids must be kept"
        );
        assert!(!scheduler.in_flight(2));
        assert!(!scheduler.in_flight(3));
        assert_eq!(scheduler.next_due_at(&[p2.clone()]), Some(3_900));
        assert_eq!(
            scheduler.next_due_at(&[p3.clone()]),
            Some(600),
            "retry state for the removed profile must be dropped"
        );

        // Because the stale retry is gone, p3 is due at its regular interval.
        assert_eq!(scheduler.poll(&[p3], 600), vec![3]);

        // Retaining an empty profile list clears everything that is left.
        scheduler.retain_profiles(&[]);
        assert!(!scheduler.in_flight(1));
        assert!(!scheduler.in_flight(3));
        assert_eq!(scheduler.next_due_at(&[p1, p2]), Some(600));
    }

    #[test]
    fn retain_profiles_keeps_in_flight_for_present_ineligible_profiles() {
        // In-flight state is keyed on presence, not eligibility: an in-flight
        // refresh still has to be reported even if auto_update is switched off
        // meanwhile.
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, MINUTE_MS);
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 60), vec![1]);
        let mut disabled = p;
        disabled.auto_update = false;
        scheduler.retain_profiles(&[disabled.clone()]);
        assert!(scheduler.in_flight(1));
        assert!(scheduler.poll(&[disabled], 10_000_000).is_empty());
        scheduler.complete(1, true, 10_000_000);
        assert!(!scheduler.in_flight(1));
    }

    #[test]
    fn complete_for_unknown_id_is_tolerated() {
        let mut scheduler = AutoUpdateScheduler::new();

        // Success for an id that was never polled is a harmless no-op.
        scheduler.complete(99, true, 1_000);
        assert!(!scheduler.in_flight(99));

        // Failure for an unknown id falls back to the default 24 h interval,
        // whose half clamps to the 1800 s maximum backoff.
        scheduler.complete(99, false, 1_000);
        assert!(!scheduler.in_flight(99));
        let p = url(99, 0, MINUTE_MS); // scheduled 60, retry 1000 + 1800 = 2800
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(2_800));
        assert!(scheduler.poll(std::slice::from_ref(&p), 1_000).is_empty());
        assert_eq!(scheduler.poll(&[p], 2_800), vec![99]);
    }

    #[test]
    fn duplicate_failure_completion_reuses_remembered_interval() {
        // 120 s interval -> backoff = 60 s.  A duplicate failure report must
        // reuse the interval remembered from the poll (retry stays 180) instead
        // of falling back to the 1800 s default backoff.
        let mut scheduler = AutoUpdateScheduler::new();
        let p = url(1, 0, 120_000); // scheduled 120
        assert_eq!(scheduler.poll(std::slice::from_ref(&p), 120), vec![1]);
        scheduler.complete(1, false, 120); // retry at 180
        scheduler.complete(1, false, 120); // duplicate report
        assert_eq!(scheduler.next_due_at(&[p.clone()]), Some(180));
        assert!(scheduler.poll(std::slice::from_ref(&p), 179).is_empty());
        assert_eq!(scheduler.poll(&[p], 180), vec![1]);
    }
}
