//! Production-safety analysis: the differentiators.
//!
//! The analysis layer reports **DST warnings** and fixed-duration **execution
//! overlaps**. DST hazards fall straight out of the scheduler:
//! [`crate::schedule::RunIterator`] already classifies every run. Overlap checks
//! compare actual UTC starts in a caller-supplied run window. Whole-crontab
//! linting remains a later feature.

use std::collections::VecDeque;
use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, Utc};
use chrono_tz::Tz;

use crate::ast::CronExpr;
use crate::schedule::{Run, RunIterator, RunKind};

/// A DST hazard among upcoming runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DstWarningKind {
    /// The wall-clock time does not exist (spring-forward gap): the run is
    /// skipped.
    Skipped,
    /// The wall-clock time occurs twice (fall-back overlap): the run may fire
    /// twice.
    Doubled,
}

/// A single DST warning: the offending local wall-clock time and what happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DstWarning {
    pub wall: NaiveDateTime,
    pub kind: DstWarningKind,
}

/// Scan upcoming runs for DST hazards over the window that the next
/// `firing_runs` fires span, in the anchor's timezone.
///
/// Zones without DST (or `--utc`) never produce warnings. `firing_runs` bounds
/// the scan so a schedule that never fires can't loop.
pub fn dst_warnings(expr: &CronExpr, after: DateTime<Tz>, firing_runs: usize) -> Vec<DstWarning> {
    if firing_runs == 0 {
        return Vec::new();
    }

    let mut warnings = Vec::new();
    let mut fired = 0usize;

    for run in RunIterator::new(expr, after) {
        match run.kind {
            RunKind::Nonexistent => push_unique(
                &mut warnings,
                DstWarning {
                    wall: run.wall,
                    kind: DstWarningKind::Skipped,
                },
            ),
            RunKind::Ambiguous { .. } => {
                push_unique(
                    &mut warnings,
                    DstWarning {
                        wall: run.wall,
                        kind: DstWarningKind::Doubled,
                    },
                );
                if run.fires() {
                    fired += 1;
                }
            }
            RunKind::Normal { .. } => fired += 1,
        }
        if fired >= firing_runs {
            break;
        }
    }

    warnings
}

fn push_unique(warnings: &mut Vec<DstWarning>, warning: DstWarning) {
    if !warnings.contains(&warning) {
        warnings.push(warning);
    }
}

/// A pair of upcoming job starts that overlap for a fixed estimated duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlapWarning {
    /// The earliest still-running occurrence when `next_start` begins.
    pub previous_start: DateTime<Utc>,
    /// The occurrence that begins before all earlier jobs have finished.
    pub next_start: DateTime<Utc>,
    /// How long `previous_start` still has left when `next_start` begins.
    pub overlap_by: Duration,
    /// Number of executions active immediately after `next_start` begins.
    pub concurrent_runs: usize,
}

/// Find overlaps in a chronologically ordered window of actual scheduled runs.
///
/// Nonexistent wall times are ignored; repeated fall-back occurrences are
/// considered separately. The input need not be sorted. A zero duration cannot
/// overlap and returns no warnings. `runs` should be the full run window for
/// which the caller wants analysis (typically `next_runs` with the same `--next`
/// count shown to the user).
pub fn overlap_warnings(runs: &[Run], job_duration: Duration) -> Vec<OverlapWarning> {
    if job_duration.is_zero() {
        return Vec::new();
    }

    let mut starts: Vec<_> = runs.iter().filter_map(Run::utc).collect();
    starts.sort_unstable();

    let mut active = VecDeque::new();
    let mut warnings = Vec::new();
    for next_start in starts {
        while active.front().is_some_and(|start: &DateTime<Utc>| {
            next_start
                .signed_duration_since(*start)
                .to_std()
                .is_ok_and(|elapsed| elapsed >= job_duration)
        }) {
            active.pop_front();
        }

        if let Some(previous_start) = active.front().copied() {
            let elapsed = next_start
                .signed_duration_since(previous_start)
                .to_std()
                .expect("starts are sorted chronologically");
            warnings.push(OverlapWarning {
                previous_start,
                next_start,
                overlap_by: job_duration - elapsed,
                concurrent_runs: active.len() + 1,
            });
        }
        active.push_back(next_start);
    }

    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{next_runs, parse};
    use chrono::TimeZone;
    use chrono_tz::America::New_York;
    use chrono_tz::UTC;

    fn ny(y: i32, m: u32, d: u32) -> DateTime<Tz> {
        New_York.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap()
    }

    #[test]
    fn spring_forward_is_skipped() {
        // 2027-03-14 02:30 America/New_York does not exist.
        let expr = parse("30 2 * * *").unwrap();
        let w = dst_warnings(&expr, ny(2027, 3, 13), 5);
        assert!(w.iter().any(|w| w.kind == DstWarningKind::Skipped
            && w.wall.to_string().contains("2027-03-14 02:30")));
    }

    #[test]
    fn fall_back_is_doubled() {
        // 2026-11-01 01:30 America/New_York occurs twice.
        let expr = parse("30 1 * * *").unwrap();
        let w = dst_warnings(&expr, ny(2026, 10, 31), 5);
        assert!(w.iter().any(|w| w.kind == DstWarningKind::Doubled
            && w.wall.to_string().contains("2026-11-01 01:30")));
    }

    #[test]
    fn zero_firing_runs_means_no_scan() {
        let expr = parse("30 2 * * *").unwrap();
        assert!(dst_warnings(&expr, ny(2027, 3, 13), 0).is_empty());
    }

    #[test]
    fn fall_back_warning_is_not_duplicated_per_occurrence() {
        let expr = parse("* * * * *").unwrap();
        let warnings = dst_warnings(&expr, ny(2026, 10, 31), 900);
        let duplicates: Vec<_> = warnings
            .iter()
            .filter(|warning| {
                warning.kind == DstWarningKind::Doubled
                    && warning.wall.to_string().contains("2026-11-01 01:")
            })
            .collect();
        assert_eq!(duplicates.len(), 60);
    }

    #[test]
    fn utc_never_warns() {
        let expr = parse("30 2 * * *").unwrap();
        let after = UTC.with_ymd_and_hms(2027, 3, 13, 12, 0, 0).unwrap();
        assert!(dst_warnings(&expr, after, 10).is_empty());
    }

    #[test]
    fn overlap_detects_fixed_duration_exceeding_recurrence_interval() {
        let expr = parse("*/30 * * * *").unwrap();
        let after = UTC.with_ymd_and_hms(2026, 7, 21, 10, 1, 0).unwrap();
        let runs = next_runs(&expr, after, 4);

        let warnings = overlap_warnings(&runs, Duration::from_secs(42 * 60));
        assert_eq!(warnings.len(), 3);
        assert!(warnings
            .iter()
            .all(|warning| warning.overlap_by == Duration::from_secs(12 * 60)));
        assert!(warnings.iter().all(|warning| warning.concurrent_runs == 2));
    }

    #[test]
    fn exact_finish_at_next_start_is_not_an_overlap() {
        let expr = parse("*/30 * * * *").unwrap();
        let after = UTC.with_ymd_and_hms(2026, 7, 21, 10, 1, 0).unwrap();
        let runs = next_runs(&expr, after, 4);

        assert!(overlap_warnings(&runs, Duration::from_secs(30 * 60)).is_empty());
    }

    #[test]
    fn overlap_uses_real_utc_order_for_fall_back_occurrences() {
        let expr = parse("30 1 * * *").unwrap();
        let after = ny(2026, 10, 31);
        let runs = next_runs(&expr, after, 2);
        let warnings = overlap_warnings(&runs, Duration::from_secs(90 * 60));

        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].overlap_by, Duration::from_secs(30 * 60));
        assert_eq!(warnings[0].concurrent_runs, 2);
    }
}
