//! Whole-file linting for standard crontab files.
//!
//! The first implementation analyzes the five-field schedules supported by
//! cronlens. It ignores comments and environment assignments, accepts ordinary
//! command text after the schedule. `CRON_TZ` assignments are kept as grouping
//! boundaries but their values are not validated; shell continuations and
//! systemd timer files are outside this parser.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::Parser;
use cronlens_core::ast::{CronExpr, Field, FieldKind, StepBase, Term};
use cronlens_core::chrono::{NaiveDate, NaiveDateTime};
use cronlens_core::parse;
use cronlens_core::schedule::matches;

#[derive(Debug, Parser)]
#[command(name = "cronlens lint", about = "Lint a crontab file")]
struct LintArgs {
    /// Path to a crontab file.
    file: PathBuf,

    /// Parse /etc/crontab-style entries with a username after the five fields.
    #[arg(long)]
    system: bool,

    /// Output format.
    #[arg(long, value_enum, default_value = "text")]
    format: super::Format,

    /// Number of jobs required to report a possible synchronized start.
    #[arg(long, default_value_t = 3)]
    herd_threshold: usize,
}

#[derive(Debug)]
struct Job {
    line: usize,
    cron_tz: Option<String>,
    expression: Option<CronExpr>,
}

#[derive(Debug)]
struct ParseIssue {
    line: usize,
    source: String,
    message: String,
}

#[derive(Debug)]
struct Finding {
    rule: &'static str,
    lines: Vec<usize>,
    message: String,
    sample: Option<NaiveDateTime>,
}

type TimeProfile = (Option<String>, Vec<u32>, Vec<u32>);

/// Dispatch `cronlens lint ...` after the parent CLI recognizes the subcommand.
pub(super) fn run_from_env() -> u8 {
    let mut argv = vec![OsString::from("cronlens lint")];
    argv.extend(std::env::args_os().skip(2));
    let args = match LintArgs::try_parse_from(argv) {
        Ok(args) => args,
        Err(error) => {
            let code = error.exit_code() as u8;
            let _ = error.print();
            return code;
        }
    };

    if args.herd_threshold < 2 {
        return operational_error(args.format, "--herd-threshold must be at least 2");
    }

    let input = match std::fs::read_to_string(&args.file) {
        Ok(input) => input,
        Err(error) => {
            return operational_error(
                args.format,
                &format!("could not read '{}': {error}", args.file.display()),
            );
        }
    };

    let report = analyze_crontab(&input, args.herd_threshold, args.system);
    let valid = report.issues.is_empty();
    let status = if !valid {
        3
    } else if !report.findings.is_empty() {
        1
    } else {
        0
    };

    match args.format {
        super::Format::Json => {
            let value = serde_json::json!({
                "command": "lint",
                "file": args.file,
                "valid": valid,
                "jobs": report.jobs.len(),
                "system_format": args.system,
                "issues": report.issues.iter().map(|issue| serde_json::json!({
                    "line": issue.line,
                    "expression": issue.source,
                    "message": issue.message,
                })).collect::<Vec<_>>(),
                "findings": report.findings.iter().map(|finding| serde_json::json!({
                    "rule": finding.rule,
                    "severity": "warning",
                    "lines": finding.lines,
                    "message": finding.message,
                    "sample": finding.sample.map(|sample| sample.format("%Y-%m-%dT%H:%M").to_string()),
                })).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string_pretty(&value).unwrap());
        }
        super::Format::Text => print_text_report(&args.file, &report),
    }

    status
}

struct Report {
    jobs: Vec<Job>,
    issues: Vec<ParseIssue>,
    findings: Vec<Finding>,
}

fn analyze_crontab(input: &str, herd_threshold: usize, system_format: bool) -> Report {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut jobs = Vec::new();
    let mut issues = Vec::new();

    let mut current_cron_tz = None;
    for (index, raw_line) in input.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = environment_assignment(trimmed) {
            if name == "CRON_TZ" {
                current_cron_tz = Some(value.to_string());
            }
            continue;
        }

        let tokens: Vec<_> = trimmed.split_whitespace().collect();
        let is_nickname = tokens[0].starts_with('@');
        let command_index = if system_format { 6 } else { 5 };
        let minimum_nickname_tokens = if system_format { 3 } else { 2 };
        let (source, has_command) = if is_nickname {
            (
                tokens[0].to_string(),
                tokens.len() >= minimum_nickname_tokens,
            )
        } else if tokens.len() > command_index {
            (tokens[..5].join(" "), true)
        } else {
            let source = tokens.join(" ");
            let expected = if system_format {
                "expected five cron fields, a username, and a command"
            } else {
                "expected five cron fields followed by a command"
            };
            issues.push(ParseIssue {
                line,
                source,
                message: expected.into(),
            });
            continue;
        };

        if !has_command {
            issues.push(ParseIssue {
                line,
                source,
                message: "schedule is missing its command".into(),
            });
            continue;
        }

        let expression = match parse(&source) {
            Ok(expression) => Some(expression),
            Err(cronlens_core::CronError::Unschedulable { .. }) => None,
            Err(error) => {
                issues.push(ParseIssue {
                    line,
                    source,
                    message: error.to_string(),
                });
                continue;
            }
        };
        jobs.push(Job {
            line,
            cron_tz: current_cron_tz.clone(),
            expression,
        });
    }

    let findings = analyze_jobs(&jobs, herd_threshold);
    Report {
        jobs,
        issues,
        findings,
    }
}

fn environment_assignment(line: &str) -> Option<(&str, &str)> {
    let (name, value) = line.split_once('=')?;
    let mut chars = name.chars();
    (matches!(chars.next(), Some('_' | 'a'..='z' | 'A'..='Z'))
        && chars.all(|ch| matches!(ch, '_' | 'a'..='z' | 'A'..='Z' | '0'..='9')))
    .then_some((name, value))
}

fn analyze_jobs(jobs: &[Job], herd_threshold: usize) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut by_schedule: HashMap<ScheduleKey, Vec<usize>> = HashMap::new();
    let mut by_time: HashMap<TimeProfile, Vec<&Job>> = HashMap::new();

    for job in jobs {
        let Some(expression) = &job.expression else {
            continue;
        };

        by_schedule
            .entry(schedule_key(expression, job.cron_tz.clone()))
            .or_default()
            .push(job.line);

        let hours = field_mask(&expression.hour);
        let minutes = field_mask(&expression.minute);
        by_time
            .entry((job.cron_tz.clone(), hours, minutes))
            .or_default()
            .push(job);

        if expression.day_fields_are_or() {
            findings.push(Finding {
                rule: "day-field-or-trap",
                lines: vec![job.line],
                message: "both day fields are restricted; cron runs when either day-of-month or day-of-week matches".into(),
                sample: None,
            });
        }

        if field_mask(&expression.minute).len() == 60 {
            findings.push(Finding {
                rule: "every-minute",
                lines: vec![job.line],
                message: "this schedule can run every minute during its allowed hours; confirm that this frequency is intentional".into(),
                sample: None,
            });
        }
    }

    for lines in by_schedule.into_values().filter(|lines| lines.len() > 1) {
        findings.push(Finding {
            rule: "duplicate-schedule",
            lines: lines.clone(),
            message: format!(
                "{} jobs have the same effective five-field schedule",
                lines.len()
            ),
            sample: None,
        });
    }

    for ((_cron_tz, hours, minutes), group) in by_time {
        if group.len() < herd_threshold || hours.is_empty() || minutes.is_empty() {
            continue;
        }
        let hour = hours[0];
        let minute = minutes[0];
        if let Some((sample, matching_lines)) =
            find_common_date(&group, hour, minute, herd_threshold)
        {
            findings.push(Finding {
                rule: "synchronized-starts",
                message: format!(
                    "{} jobs can fire together at {hour:02}:{minute:02}",
                    matching_lines.len()
                ),
                lines: matching_lines,
                sample: Some(sample),
            });
        }
    }

    findings.sort_by(|a, b| {
        a.lines
            .first()
            .cmp(&b.lines.first())
            .then_with(|| a.rule.cmp(b.rule))
    });
    findings
}

fn find_common_date(
    jobs: &[&Job],
    hour: u32,
    minute: u32,
    threshold: usize,
) -> Option<(NaiveDateTime, Vec<usize>)> {
    let mut date = NaiveDate::from_ymd_opt(2000, 1, 1)?;
    let end = NaiveDate::from_ymd_opt(2400, 1, 1)?;
    while date < end {
        let candidate = date.and_hms_opt(hour, minute, 0)?;
        let matching_lines: Vec<_> = jobs
            .iter()
            .filter(|job| {
                job.expression
                    .as_ref()
                    .is_some_and(|expression| matches(expression, candidate))
            })
            .map(|job| job.line)
            .collect();
        if matching_lines.len() >= threshold {
            return Some((candidate, matching_lines));
        }
        date = date.succ_opt()?;
    }
    None
}

#[derive(Debug, Hash, PartialEq, Eq)]
struct ScheduleKey {
    fields: [Vec<u32>; 5],
    day_fields_are_or: bool,
    cron_tz: Option<String>,
}

fn schedule_key(expression: &CronExpr, cron_tz: Option<String>) -> ScheduleKey {
    ScheduleKey {
        fields: [
            field_mask(&expression.minute),
            field_mask(&expression.hour),
            field_mask(&expression.day_of_month),
            field_mask(&expression.month),
            field_mask(&expression.day_of_week),
        ],
        day_fields_are_or: expression.day_fields_are_or(),
        cron_tz,
    }
}

fn field_mask(field: &Field) -> Vec<u32> {
    let (min, max) = field.kind.bounds();
    let mut values: Vec<_> = (min..=max)
        .filter(|value| {
            field
                .terms
                .iter()
                .any(|term| term_matches(term, *value, field.kind))
        })
        .map(|value| normalize_value(value, field.kind))
        .collect();
    values.sort_unstable();
    values.dedup();
    values
}

fn term_matches(term: &Term, value: u32, kind: FieldKind) -> bool {
    let fold = |candidate| normalize_value(candidate, kind) == normalize_value(value, kind);
    match term {
        Term::All | Term::NoSpecific => true,
        Term::Single(candidate) => fold(*candidate),
        Term::Range(start, end) => (*start..=*end).any(fold),
        Term::Step { base, step } => {
            let (start, end) = match base {
                StepBase::Whole => kind.bounds(),
                StepBase::From(start) => (*start, kind.bounds().1),
                StepBase::Range(start, end) => (*start, *end),
            };
            (start..=end).step_by(*step as usize).any(fold)
        }
        _ => false,
    }
}

fn normalize_value(value: u32, kind: FieldKind) -> u32 {
    if kind == FieldKind::DayOfWeek {
        value % 7
    } else {
        value
    }
}

fn print_text_report(path: &Path, report: &Report) {
    println!(
        "{}: {} jobs, {} findings, {} invalid entries",
        path.display(),
        report.jobs.len(),
        report.findings.len(),
        report.issues.len()
    );
    for issue in &report.issues {
        eprintln!(
            "✗ line {} '{}': {}",
            issue.line, issue.source, issue.message
        );
    }
    for finding in &report.findings {
        let lines = finding
            .lines
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let sample = finding
            .sample
            .map(|date| format!(" (example: {})", date.format("%Y-%m-%d %H:%M")))
            .unwrap_or_default();
        println!(
            "⚠ {} on line{} {}: {}{}",
            finding.rule,
            if finding.lines.len() == 1 { "" } else { "s" },
            lines,
            finding.message,
            sample
        );
    }
    if report.issues.is_empty() && report.findings.is_empty() {
        println!("✓ no findings");
    }
}

fn operational_error(format: super::Format, message: &str) -> u8 {
    match format {
        super::Format::Json => println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "command": "lint",
                "valid": false,
                "issues": [],
                "findings": [],
                "error": {"type": "operational", "message": message},
            }))
            .unwrap()
        ),
        super::Format::Text => eprintln!("error: {message}"),
    }
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_keys_normalize_names_and_sunday_aliases() {
        let monday_name = parse("0 9 * * MON").unwrap();
        let monday_number = parse("0 9 * * 1").unwrap();
        assert_eq!(
            schedule_key(&monday_name, None),
            schedule_key(&monday_number, None)
        );

        let sunday_zero = parse("0 9 * * 0").unwrap();
        let sunday_seven = parse("0 9 * * 7").unwrap();
        assert_eq!(
            schedule_key(&sunday_zero, None),
            schedule_key(&sunday_seven, None)
        );
    }

    #[test]
    fn synchronized_start_detection_checks_overlapping_dates() {
        let report = analyze_crontab("0 0 1 * * first\n0 0 2 * * second\n", 2, false);
        assert!(!report
            .findings
            .iter()
            .any(|finding| finding.rule == "synchronized-starts"));
    }
}
