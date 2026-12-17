//! `cronlens` — the command-line front end. A thin shell over
//! [`cronlens_core`]: it parses arguments, renders output (respecting
//! `NO_COLOR` and pipe/TTY detection), and maps results to CI-friendly exit
//! codes.

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use cronlens_core::ast::Dialect;
use cronlens_core::describe::DescribeOptions;
use cronlens_core::parser::ParseOptions;
use cronlens_core::{
    overlap_warnings, ConversionTarget, CronExpr, DstWarning, DstWarningKind, OverlapWarning, Run,
    RunIterator, RunKind, Tz,
};

mod clock;
mod lint;
mod render;

/// Exit codes, chosen so `cronlens` composes in CI.
///
/// `WARN` indicates a completed command with a safety warning; `ERROR` is an
/// operational failure.
#[allow(dead_code)]
mod exit {
    /// Success, no warnings.
    pub const OK: u8 = 0;
    /// Completed, but with warnings.
    pub const WARN: u8 = 1;
    /// An operational error.
    pub const ERROR: u8 = 2;
    /// The input expression was invalid.
    pub const INVALID: u8 = 3;
}

/// cron for humans — with a safety net.
///
/// Paste a cron expression to get a plain-English translation, upcoming runs,
/// and supported DST/day-field warnings. Fixed-duration overlap detection is
/// available with `--duration`; use `lint <file>` to review crontab entries.
#[derive(Debug, Parser)]
#[command(
    name = "cronlens",
    version,
    about,
    long_about = None,
    after_help = "Commands:\n  lint <FILE>    Lint a user crontab or a system crontab with --system"
)]
#[command(disable_help_subcommand = true)]
struct Cli {
    /// The cron expression, e.g. "0 9 * * 1-5".
    expr: Option<String>,

    /// Show a field-by-field breakdown.
    #[arg(short, long)]
    verbose: bool,

    /// Pin the input dialect instead of auto-detecting it.
    #[arg(short, long, value_enum)]
    dialect: Option<DialectArg>,

    /// Convert the expression to another supported cron dialect.
    #[arg(
        long,
        value_enum,
        conflicts_with_all = ["diff", "duration"]
    )]
    to: Option<DialectArg>,

    /// Use a 24-hour clock in descriptions and the run list.
    #[arg(long)]
    use_24h: bool,

    /// Number of upcoming runs to list (0 shows only the translation).
    #[arg(short = 'n', long, default_value_t = 5)]
    next: usize,

    /// Estimate job runtime for overlap analysis (e.g. 42m, 1h, or 90s).
    #[arg(
        long,
        value_name = "DURATION",
        value_parser = parse_duration_arg,
        conflicts_with = "diff"
    )]
    duration: Option<Duration>,

    /// Target IANA timezone for the run list (default: the system zone).
    #[arg(long, value_name = "IANA")]
    tz: Option<String>,

    /// Shortcut for --tz UTC.
    #[arg(long)]
    utc: bool,

    /// Compute runs from this local datetime instead of now
    /// (e.g. 2026-07-22, "2026-07-22 14:30", or an RFC3339 datetime with offset).
    #[arg(long, value_name = "DATETIME")]
    from: Option<String>,

    /// Compare the expression against another one (before → after), for
    /// reviewing a schedule change.
    #[arg(long, value_name = "EXPR")]
    diff: Option<String>,

    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Text)]
    format: Format,

    /// Force-disable colored output (also honors NO_COLOR).
    #[arg(long, global = true)]
    no_color: bool,
}

/// Output format for the default command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Json,
}

/// CLI-facing mirror of [`Dialect`] so `core` stays free of a clap dependency.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum DialectArg {
    Posix,
    Quartz,
    Aws,
    #[value(name = "k8s", alias = "kubernetes")]
    Kubernetes,
    #[value(name = "github-actions", alias = "gha")]
    GithubActions,
}

impl From<DialectArg> for ConversionTarget {
    fn from(value: DialectArg) -> Self {
        match value {
            DialectArg::Posix => Self::Posix,
            DialectArg::Quartz => Self::Quartz,
            DialectArg::Aws => Self::Aws,
            DialectArg::Kubernetes => Self::Kubernetes,
            DialectArg::GithubActions => Self::GithubActions,
        }
    }
}

impl From<DialectArg> for Dialect {
    fn from(value: DialectArg) -> Self {
        match value {
            DialectArg::Posix => Dialect::Posix,
            DialectArg::Quartz => Dialect::Quartz,
            DialectArg::Aws => Dialect::Aws,
            DialectArg::Kubernetes => Dialect::Kubernetes,
            DialectArg::GithubActions => Dialect::GithubActions,
        }
    }
}

fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("lint")) {
        return ExitCode::from(lint::run_from_env());
    }

    let cli = Cli::parse();
    if cli.no_color {
        anstream::ColorChoice::Never.write_global();
    }

    let Some(expr) = cli.expr.as_deref() else {
        // No expression: print help and signal misuse.
        let _ = <Cli as clap::CommandFactory>::command().print_help();
        println!();
        return ExitCode::from(exit::INVALID);
    };

    ExitCode::from(run(expr, &cli))
}

fn run(expr: &str, cli: &Cli) -> u8 {
    if cli.duration.is_some() && cli.next == 0 {
        return report_cli_operational_error(
            cli.format,
            "--duration requires --next to be greater than zero",
        );
    }

    let mut parse_opts = ParseOptions::new();
    parse_opts.dialect = cli.dialect.map(Into::into);

    if let Some(other) = cli.diff.as_deref() {
        return run_diff(expr, other, cli, &parse_opts);
    }

    let parsed = match cronlens_core::parse_with(expr, &parse_opts) {
        Ok(parsed) => parsed,
        // `@reboot` and friends are valid input with no schedule to translate.
        Err(err @ cronlens_core::CronError::Unschedulable { .. }) => {
            if cli.to.is_some() {
                return report_conversion_error(
                    expr,
                    cli.format,
                    "event-triggered schedules cannot be converted to a clock-based cron expression",
                );
            }
            if cli.duration.is_some() {
                return report_cli_operational_error(
                    cli.format,
                    "--duration cannot analyze an event-triggered schedule without clock-based runs",
                );
            }
            if cli.format == Format::Json {
                print_json(&serde_json::json!({
                    "expression": expr, "valid": true, "unschedulable": true,
                    "message": err.to_string(),
                }));
            } else {
                println!("{err}");
            }
            return exit::OK;
        }
        Err(err) => {
            print_cli_parse_error(expr, &err, cli.format, None);
            return exit::INVALID;
        }
    };

    if let Some(target) = cli.to {
        return run_convert(expr, &parsed, target.into(), cli.format);
    }

    let describe_opts = DescribeOptions {
        verbose: cli.verbose,
        use_24h: cli.use_24h,
        ..DescribeOptions::default()
    };
    let description = cronlens_core::describe_with(&parsed, &describe_opts);

    // Runs and DST warnings share the same anchor/zone; compute both when a run
    // list was requested.
    let (tz, runs, warnings) = if cli.next > 0 {
        let tz = match resolve_schedule_timezone(cli, parsed.dialect) {
            Ok(tz) => tz,
            Err(msg) => return report_cli_operational_error(cli.format, &msg),
        };
        let anchor = match clock::resolve_anchor(cli.from.as_deref(), tz) {
            Ok(anchor) => anchor,
            Err(msg) => return report_cli_operational_error(cli.format, &msg),
        };
        let runs = cronlens_core::next_runs(&parsed, anchor, cli.next);
        let warnings = cronlens_core::dst_warnings(&parsed, anchor, cli.next);
        (Some(tz), runs, warnings)
    } else {
        (None, Vec::new(), Vec::new())
    };
    let overlaps = cli
        .duration
        .map(|duration| overlap_warnings(&runs, duration))
        .unwrap_or_default();
    let needs_github_actions_timezone_note = github_actions_timezone_note(cli, parsed.dialect);

    match cli.format {
        Format::Json => print_json(&build_json(
            expr,
            &parsed,
            &description,
            tz,
            &runs,
            JsonAnalysis {
                warnings: &warnings,
                overlaps: &overlaps,
                job_duration: cli.duration,
                github_actions_timezone_note: needs_github_actions_timezone_note,
            },
        )),
        Format::Text => {
            println!("{description}");
            if let Some(tz) = tz {
                render::print_runs(&runs, tz, cli.use_24h, parsed.second.is_some());
                render::print_warnings(&warnings);
                render::print_overlap_warnings(&overlaps);
            }
            if needs_github_actions_timezone_note {
                render::print_github_actions_timezone_note();
            }
            if parsed.day_fields_are_or() {
                render::print_or_trap_note();
            }
        }
    }

    if warnings.is_empty() && overlaps.is_empty() && !needs_github_actions_timezone_note {
        exit::OK
    } else {
        exit::WARN
    }
}

fn run_convert(expr: &str, parsed: &CronExpr, target: ConversionTarget, format: Format) -> u8 {
    match cronlens_core::convert(parsed, target) {
        Ok(result) => {
            let has_warnings = !result.warnings.is_empty();
            if format == Format::Json {
                print_json(&serde_json::json!({
                    "command": "convert",
                    "valid": true,
                    "converted": result.expression,
                    "source_dialect": parsed.dialect.label(),
                    "target_dialect": target.label(),
                    "warnings": result.warnings.iter().map(|warning| serde_json::json!({
                        "code": warning.code,
                        "message": warning.message,
                    })).collect::<Vec<_>>(),
                }));
            } else {
                println!("{}", result.expression);
                for warning in &result.warnings {
                    eprintln!("⚠ {}: {}", warning.code, warning.message);
                }
            }
            if has_warnings {
                exit::WARN
            } else {
                exit::OK
            }
        }
        Err(error) => report_conversion_error(expr, format, &error.to_string()),
    }
}

fn report_conversion_error(expr: &str, format: Format, message: &str) -> u8 {
    if format == Format::Json {
        print_json(&serde_json::json!({
            "command": "convert",
            "expression": expr,
            "valid": true,
            "converted": false,
            "error": {
                "type": "conversion",
                "message": message,
            },
        }));
    } else {
        eprintln!("cannot convert '{expr}': {message}");
    }
    exit::ERROR
}

fn github_actions_timezone_note(cli: &Cli, dialect: Dialect) -> bool {
    dialect == Dialect::GithubActions && cli.tz.is_none() && !cli.utc
}

fn resolve_schedule_timezone(cli: &Cli, dialect: Dialect) -> Result<Tz, String> {
    if dialect == Dialect::GithubActions && cli.tz.is_none() && !cli.utc {
        return Ok(Tz::UTC);
    }
    clock::resolve_tz(cli.tz.as_deref(), cli.utc)
}

/// Compare two expressions: their English, and how often each fires per year.
fn run_diff(before_expr: &str, after_expr: &str, cli: &Cli, opts: &ParseOptions) -> u8 {
    let before = match cronlens_core::parse_with(before_expr, opts) {
        Ok(p) => p,
        Err(err) => {
            print_cli_parse_error(before_expr, &err, cli.format, Some("before"));
            return exit::INVALID;
        }
    };
    let after = match cronlens_core::parse_with(after_expr, opts) {
        Ok(p) => p,
        Err(err) => {
            print_cli_parse_error(after_expr, &err, cli.format, Some("after"));
            return exit::INVALID;
        }
    };

    let tz = match resolve_schedule_timezone(cli, before.dialect) {
        Ok(tz) => tz,
        Err(msg) => return report_cli_operational_error(cli.format, &msg),
    };
    let needs_github_actions_timezone_note = github_actions_timezone_note(cli, before.dialect);
    let dopts = DescribeOptions {
        use_24h: cli.use_24h,
        ..DescribeOptions::default()
    };

    let before_description = cronlens_core::describe_with(&before, &dopts);
    let after_description = cronlens_core::describe_with(&after, &dopts);
    let n = runs_per_year(&before, tz);
    let m = runs_per_year(&after, tz);
    let delta = m as i64 - n as i64;

    if cli.format == Format::Json {
        print_json(&serde_json::json!({
            "command": "diff",
            "valid": true,
            "timezone": tz.name(),
            "timezone_warning": needs_github_actions_timezone_note,
            "before": {
                "expression": before_expr,
                "dialect": before.dialect.label(),
                "description": before_description,
                "runs_per_year": n,
            },
            "after": {
                "expression": after_expr,
                "dialect": after.dialect.label(),
                "description": after_description,
                "runs_per_year": m,
            },
            "delta_runs_per_year": delta,
        }));
    } else {
        println!("Before: {before_description}");
        println!("After:  {after_description}");
        let delta_text = match delta {
            0 => "no change".to_string(),
            d if d > 0 => format!("+{d}"),
            d => d.to_string(),
        };
        println!("Δ Before fires {n} times/year; after fires {m} ({delta_text}).");
        if needs_github_actions_timezone_note {
            render::print_github_actions_timezone_note();
        }
    }
    if needs_github_actions_timezone_note {
        exit::WARN
    } else {
        exit::OK
    }
}

/// Count firing runs within the next 365 days from now, in `tz`.
fn runs_per_year(expr: &CronExpr, tz: Tz) -> usize {
    use cronlens_core::chrono::{Duration, Utc};
    let now = Utc::now().with_timezone(&tz);
    let bound = now.naive_local() + Duration::days(365);
    RunIterator::new(expr, now)
        .take_while(|r| r.wall < bound)
        .filter(Run::fires)
        .count()
}

fn report_cli_operational_error(format: Format, message: &str) -> u8 {
    if format == Format::Json {
        print_json(&serde_json::json!({
            "valid": false,
            "error": message,
            "details": {
                "type": "operational",
                "message": message,
            },
        }));
    } else {
        eprintln!("{message}");
    }
    exit::ERROR
}

fn print_cli_parse_error(
    expr: &str,
    err: &cronlens_core::CronError,
    format: Format,
    side: Option<&str>,
) {
    if format == Format::Json {
        let mut value = serde_json::json!({
            "command": if side.is_some() { "diff" } else { "cronlens" },
            "expression": expr,
            "valid": false,
            "error": err.to_string(),
            "details": error_to_json(err),
        });
        if let Some(side) = side {
            value["side"] = serde_json::Value::String(side.to_string());
        }
        print_json(&value);
    } else {
        render::print_parse_error(expr, err);
    }
}

fn error_to_json(err: &cronlens_core::CronError) -> serde_json::Value {
    use cronlens_core::error::CronError;

    match err {
        CronError::Field {
            field,
            token,
            span,
            kind,
        } => serde_json::json!({
            "type": "field",
            "field": field.label(),
            "token": token,
            "reason": field_error_to_json(kind),
            "span": span.map(|span| serde_json::json!({
                "start": span.start,
                "end": span.end,
            })),
        }),
        CronError::FieldCount {
            dialect,
            expected,
            found,
        } => serde_json::json!({
            "type": "field_count",
            "dialect": dialect.map(Dialect::label),
            "expected": expected.to_string(),
            "found": found,
        }),
        CronError::DialectRule { dialect, message } => serde_json::json!({
            "type": "dialect_rule",
            "dialect": dialect.label(),
            "message": message,
        }),
        CronError::Multiple(errors) => serde_json::json!({
            "type": "multiple",
            "errors": errors.iter().map(error_to_json).collect::<Vec<_>>(),
        }),
        CronError::Empty => serde_json::json!({ "type": "empty" }),
        CronError::UnknownDialect(name) => serde_json::json!({
            "type": "unknown_dialect",
            "name": name,
        }),
        CronError::UnknownNickname(name) => serde_json::json!({
            "type": "unknown_nickname",
            "name": name,
        }),
        CronError::Unschedulable { nickname } => serde_json::json!({
            "type": "unschedulable",
            "nickname": nickname,
        }),
        _ => serde_json::json!({ "type": "other", "message": err.to_string() }),
    }
}

fn field_error_to_json(kind: &cronlens_core::error::FieldError) -> serde_json::Value {
    use cronlens_core::error::FieldError;

    match kind {
        FieldError::OutOfRange { value, min, max } => serde_json::json!({
            "type": "out_of_range",
            "value": value,
            "min": min,
            "max": max,
        }),
        FieldError::Malformed(token) => serde_json::json!({
            "type": "malformed",
            "token": token,
        }),
        FieldError::ReversedRange { start, end } => serde_json::json!({
            "type": "reversed_range",
            "start": start,
            "end": end,
        }),
        FieldError::InvalidStep(step) => serde_json::json!({
            "type": "invalid_step",
            "step": step,
        }),
        FieldError::UnknownName(name) => serde_json::json!({
            "type": "unknown_name",
            "name": name,
        }),
        FieldError::NotAllowedHere { token, field } => serde_json::json!({
            "type": "not_allowed_here",
            "token": token,
            "field": field.label(),
        }),
        FieldError::QuestionMarkMustBeAlone(field) => serde_json::json!({
            "type": "question_mark_must_be_alone",
            "field": field.label(),
        }),
        FieldError::RequiresDialect { token, dialect } => serde_json::json!({
            "type": "requires_dialect",
            "token": token,
            "dialect": dialect.label(),
        }),
        _ => serde_json::json!({ "type": "other", "message": kind.to_string() }),
    }
}

fn parse_duration_arg(input: &str) -> Result<Duration, String> {
    let (number, multiplier) = if let Some(number) = input.strip_suffix('s') {
        (number, 1)
    } else if let Some(number) = input.strip_suffix('m') {
        (number, 60)
    } else if let Some(number) = input.strip_suffix('h') {
        (number, 60 * 60)
    } else if let Some(number) = input.strip_suffix('d') {
        (number, 24 * 60 * 60)
    } else {
        return Err("duration must end in s, m, h, or d".to_string());
    };
    let amount = number
        .parse::<u64>()
        .map_err(|_| "duration must start with a positive integer".to_string())?;
    if amount == 0 {
        return Err("duration must be greater than zero".to_string());
    }
    let seconds = amount
        .checked_mul(multiplier)
        .ok_or_else(|| "duration is too large".to_string())?;
    Ok(Duration::from_secs(seconds))
}

fn print_json(value: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).expect("json serialization is infallible here")
    );
}

struct JsonAnalysis<'a> {
    warnings: &'a [DstWarning],
    overlaps: &'a [OverlapWarning],
    job_duration: Option<Duration>,
    github_actions_timezone_note: bool,
}

fn build_json(
    expr: &str,
    parsed: &CronExpr,
    description: &str,
    tz: Option<Tz>,
    runs: &[Run],
    analysis: JsonAnalysis<'_>,
) -> serde_json::Value {
    serde_json::json!({
        "expression": expr,
        "valid": true,
        "dialect": parsed.dialect.label(),
        "description": description,
        "or_trap": parsed.day_fields_are_or(),
        "timezone": tz.map(|t| t.name()),
        "timezone_warning": analysis.github_actions_timezone_note,
        "runs": runs.iter().map(|r| serde_json::json!({
            "local": r.local().map(|l| l.to_rfc3339()),
            "utc": r.utc().map(|u| u.to_rfc3339()),
            "ambiguous": matches!(r.kind, RunKind::Ambiguous { .. }),
        })).collect::<Vec<_>>(),
        "warnings": analysis.warnings.iter().map(|w| serde_json::json!({
            "wall": w.wall.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "kind": match w.kind {
                DstWarningKind::Skipped => "skipped",
                DstWarningKind::Doubled => "doubled",
            },
        })).collect::<Vec<_>>(),
        "job_duration_seconds": analysis.job_duration.map(|duration| duration.as_secs()),
        "overlaps": analysis.overlaps.iter().map(|warning| serde_json::json!({
            "previous_start": warning.previous_start.to_rfc3339(),
            "next_start": warning.next_start.to_rfc3339(),
            "overlap_by_ms": warning.overlap_by.as_millis(),
            "concurrent_runs": warning.concurrent_runs,
        })).collect::<Vec<_>>(),
    })
}
