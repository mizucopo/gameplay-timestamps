//! Common scheduling for explicitly retired credential IDs. Dates are JST calendar dates.

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

impl Date {
    pub fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        if year == 0 || year > 9999 || !(1..=12).contains(&month) {
            return None;
        }
        let last = days_in_month(year, month);
        (day > 0 && day <= last).then_some(Self { year, month, day })
    }

    pub fn three_months_later(self) -> Option<Self> {
        let total = u32::from(self.year) * 12 + u32::from(self.month - 1) + 3;
        let year = u16::try_from(total / 12).ok()?;
        let month = u8::try_from(total % 12 + 1).ok()?;
        Self::new(year, month, self.day.min(days_in_month(year, month)))
    }
}

// Keep compatibility with toolchains predating integer is_multiple_of.
#[allow(clippy::manual_is_multiple_of)]
fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// An exact account belonging to this application and storage area.
pub struct RetiredCredential<'a> {
    pub account: &'a str,
    pub retired_in_stable_version: &'a str,
    pub stable_release_jst: Option<Date>,
    pub deletion_start_jst: Option<Date>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Removal {
    Removed,
    AlreadyAbsent,
    InUse,
}

/// An app-specific store bound to one service and storage area.
pub trait RetirementStore {
    type Error;

    /// Remove only the exact account and verify its absence. Hold exclusion against
    /// every supported old version throughout deletion and readback; return InUse
    /// when that cannot be guaranteed. Never treat a store error as absence.
    fn remove_if_unused(&mut self, account: &str) -> Result<Removal, Self::Error>;
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct CleanupSummary {
    pub removed: usize,
    pub deferred: usize,
}

/// Run on startup with the current JST date, or None if it cannot be determined.
/// The list contains only fully retired IDs, never active or replaced credentials.
pub fn cleanup_retired<S: RetirementStore>(
    store: &mut S,
    retired: &[RetiredCredential<'_>],
    today_jst: Option<Date>,
) -> Result<CleanupSummary, S::Error> {
    let mut summary = CleanupSummary::default();
    for entry in retired {
        let deadline = entry.stable_release_jst.and_then(Date::three_months_later);
        if entry.account.is_empty()
            || retired
                .iter()
                .filter(|other| other.account == entry.account)
                .count()
                != 1
            || entry.retired_in_stable_version.is_empty()
            || entry.deletion_start_jst != deadline
            || !matches!((today_jst, deadline), (Some(today), Some(due)) if today >= due)
        {
            summary.deferred += 1;
            continue;
        }
        match store.remove_if_unused(entry.account)? {
            Removal::Removed => summary.removed += 1,
            Removal::InUse => summary.deferred += 1,
            Removal::AlreadyAbsent => {}
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[derive(Default)]
    struct FakeStore {
        accounts: BTreeSet<&'static str>,
        attempts: Vec<String>,
        in_use: bool,
        fail: bool,
    }

    impl RetirementStore for FakeStore {
        type Error = ();
        fn remove_if_unused(&mut self, account: &str) -> Result<Removal, Self::Error> {
            self.attempts.push(account.into());
            if self.fail {
                return Err(());
            }
            if self.in_use {
                return Ok(Removal::InUse);
            }
            Ok(if self.accounts.remove(account) {
                Removal::Removed
            } else {
                Removal::AlreadyAbsent
            })
        }
    }

    fn entry(date: Option<Date>) -> RetiredCredential<'static> {
        RetiredCredential {
            account: "retired-account",
            retired_in_stable_version: "1.2.3",
            stable_release_jst: date,
            deletion_start_jst: date.and_then(Date::three_months_later),
        }
    }

    #[test]
    fn retirement_three_calendar_months_clamp_to_month_end() {
        assert_eq!(
            Date::new(2024, 11, 30).unwrap().three_months_later(),
            Date::new(2025, 2, 28)
        );
        assert_eq!(
            Date::new(2023, 11, 30).unwrap().three_months_later(),
            Date::new(2024, 2, 29)
        );
        assert_eq!(
            Date::new(2026, 1, 31).unwrap().three_months_later(),
            Date::new(2026, 4, 30)
        );
        assert_eq!(Date::new(9999, 11, 30).unwrap().three_months_later(), None);
        assert_eq!(Date::new(2025, 2, 29), None);
    }

    #[test]
    fn retirement_before_due_or_unknown_never_accesses_store() {
        let mut store = FakeStore::default();
        for (retired, today) in [
            (entry(Date::new(2026, 1, 31)), Date::new(2026, 4, 29)),
            (entry(None), Date::new(2026, 5, 1)),
            (entry(Date::new(2026, 1, 31)), None),
        ] {
            assert_eq!(
                cleanup_retired(&mut store, &[retired], today)
                    .unwrap()
                    .deferred,
                1
            );
            assert!(store.attempts.is_empty());
        }
        let mut wrong_deadline = entry(Date::new(2026, 1, 31));
        wrong_deadline.deletion_start_jst = Date::new(2026, 4, 29);
        assert_eq!(
            cleanup_retired(&mut store, &[wrong_deadline], Date::new(2026, 5, 1))
                .unwrap()
                .deferred,
            1
        );
        assert!(store.attempts.is_empty());
    }

    #[test]
    fn retirement_duplicate_ids_never_trigger_deletion() {
        let mut store = FakeStore::default();
        let retired = [entry(Date::new(2026, 1, 31)), entry(Date::new(2026, 2, 28))];
        assert_eq!(
            cleanup_retired(&mut store, &retired, Date::new(2026, 5, 30))
                .unwrap()
                .deferred,
            2
        );
        assert!(store.attempts.is_empty());
    }

    #[test]
    fn retirement_at_due_deletes_only_explicit_id_and_retries_safely() {
        let mut store = FakeStore {
            accounts: BTreeSet::from(["retired-account", "active-account"]),
            fail: true,
            ..Default::default()
        };
        let entries = [entry(Date::new(2026, 1, 31))];
        assert!(cleanup_retired(&mut store, &entries, Date::new(2026, 4, 30)).is_err());
        assert!(store.accounts.contains("retired-account"));
        store.fail = false;
        store.in_use = true;
        assert_eq!(
            cleanup_retired(&mut store, &entries, Date::new(2026, 4, 30))
                .unwrap()
                .deferred,
            1
        );
        assert!(store.accounts.contains("retired-account"));
        store.in_use = false;
        assert_eq!(
            cleanup_retired(&mut store, &entries, Date::new(2026, 5, 1))
                .unwrap()
                .removed,
            1
        );
        assert!(store.accounts.contains("active-account"));
        assert_eq!(
            cleanup_retired(&mut store, &entries, Date::new(2026, 5, 1))
                .unwrap()
                .removed,
            0
        );
    }
}
