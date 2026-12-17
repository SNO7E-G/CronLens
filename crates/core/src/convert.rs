//! Safe conversion between cron dialects represented by [`crate::ast::CronExpr`].
//!
//! The converter emits only cron-expression targets that the parser supports.
//! When a target cannot represent the source day-field combination it returns
//! an error instead of silently changing the schedule. Losses that are
//! unavoidable in the target format (such as dropping seconds) are returned as
//! structured warnings alongside the output.

use std::collections::BTreeSet;
use std::fmt;

use thiserror::Error;

use crate::ast::{CronExpr, Dialect, Field, FieldKind, StepBase, Term};

/// Cron-expression dialects currently supported as conversion targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConversionTarget {
    Posix,
    Quartz,
    Aws,
    Kubernetes,
    GithubActions,
}

impl ConversionTarget {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Posix => "POSIX",
            Self::Quartz => "Quartz",
            Self::Aws => "AWS EventBridge",
            Self::Kubernetes => "Kubernetes CronJob",
            Self::GithubActions => "GitHub Actions",
        }
    }

    const fn requires_question_day(self) -> bool {
        matches!(self, Self::Quartz | Self::Aws)
    }
}

impl fmt::Display for ConversionTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A successful converted expression and any behavior changes to review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversion {
    pub expression: String,
    pub warnings: Vec<ConversionWarning>,
}

/// A specific, machine-readable warning about a lossy conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionWarning {
    pub code: &'static str,
    pub message: String,
}

/// Why a valid source expression cannot be represented in the requested target.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ConversionError {
    #[error("{target} cannot preserve this expression's day-of-month/day-of-week combination")]
    DayFieldsNotRepresentable { target: ConversionTarget },

    #[error("{target} does not support the Quartz/AWS token '{token}'")]
    UnsupportedSpecialToken {
        target: ConversionTarget,
        token: &'static str,
    },

    #[error("Quartz only accepts years through 2099; '{token}' includes year {year}")]
    QuartzYearOutOfRange { token: String, year: u32 },
}

/// Convert a parsed cron expression to another supported cron dialect.
///
/// POSIX, Kubernetes, and GitHub Actions targets use five fields; Quartz uses
/// seconds plus five calendar fields and an optional year; AWS uses five
/// calendar fields plus a required year. Seconds are omitted when the target has
/// minute precision, with a warning unless the source fires exactly at second
/// zero. Explicit source years omitted by a target also produce a warning.
pub fn convert(source: &CronExpr, target: ConversionTarget) -> Result<Conversion, ConversionError> {
    let (day_of_month, day_of_week) = render_day_fields(source, target)?;
    let mut warnings = Vec::new();

    let mut fields = Vec::new();
    match target {
        ConversionTarget::Quartz => {
            if let Some(year) = &source.year {
                validate_quartz_year(year)?;
                if source.dialect == Dialect::Aws && year_may_extend_past_quartz(year) {
                    warnings.push(ConversionWarning {
                        code: "year-range-truncated",
                        message: "Quartz years stop at 2099, while AWS EventBridge permits years through 2199".into(),
                    });
                }
            }
            let seconds = source
                .second
                .as_ref()
                .map(|field| render_field(field, target))
                .transpose()?
                .unwrap_or_else(|| "0".into());
            fields.push(seconds);
            fields.push(render_field(&source.minute, target)?);
            fields.push(render_field(&source.hour, target)?);
            fields.push(day_of_month);
            fields.push(render_field(&source.month, target)?);
            fields.push(day_of_week);
            if let Some(year) = &source.year {
                fields.push(render_field(year, target)?);
            }
        }
        ConversionTarget::Aws => {
            warn_if_seconds_are_dropped(source, &mut warnings);
            fields.push(render_field(&source.minute, target)?);
            fields.push(render_field(&source.hour, target)?);
            fields.push(day_of_month);
            fields.push(render_field(&source.month, target)?);
            fields.push(day_of_week);
            fields.push(
                source
                    .year
                    .as_ref()
                    .map(|field| render_field(field, target))
                    .transpose()?
                    .unwrap_or_else(|| "*".into()),
            );
        }
        ConversionTarget::Posix
        | ConversionTarget::Kubernetes
        | ConversionTarget::GithubActions => {
            warn_if_seconds_are_dropped(source, &mut warnings);
            if let Some(year) = &source.year {
                if !field_is_all(year) {
                    warnings.push(ConversionWarning {
                        code: "year-dropped",
                        message: format!(
                            "{} has no year field; the source year restriction will be lost",
                            target.label()
                        ),
                    });
                }
            }
            fields.push(render_field(&source.minute, target)?);
            fields.push(render_field(&source.hour, target)?);
            fields.push(day_of_month);
            fields.push(render_field(&source.month, target)?);
            fields.push(day_of_week);
            if target == ConversionTarget::GithubActions {
                warnings.push(ConversionWarning {
                    code: "timezone-not-preserved",
                    message: "GitHub Actions defaults to UTC and configures an optional IANA timezone separately; this conversion emits only the cron expression".into(),
                });
            }
        }
    }

    Ok(Conversion {
        expression: fields.join(" "),
        warnings,
    })
}

fn warn_if_seconds_are_dropped(source: &CronExpr, warnings: &mut Vec<ConversionWarning>) {
    if let Some(seconds) = &source.second {
        if field_values(seconds) != [0] {
            warnings.push(ConversionWarning {
                code: "seconds-dropped",
                message: "the target has minute precision; source seconds are dropped".into(),
            });
        }
    }
}

fn render_day_fields(
    source: &CronExpr,
    target: ConversionTarget,
) -> Result<(String, String), ConversionError> {
    if !target.requires_question_day() {
        return Ok((
            render_field(&source.day_of_month, target)?,
            render_field(&source.day_of_week, target)?,
        ));
    }

    let dom_is_all = field_is_all(&source.day_of_month);
    let dow_is_all = field_is_all(&source.day_of_week);

    if source.day_fields_are_or() {
        if !dom_is_all && !dow_is_all {
            return Err(ConversionError::DayFieldsNotRepresentable { target });
        }
        // POSIX OR semantics with either full day field matches every date.
        // Emit one unspecified field and one wildcard to preserve that set.
        return Ok(("?".into(), "*".into()));
    }

    match (dom_is_all, dow_is_all) {
        (true, _) => Ok(("?".into(), render_field(&source.day_of_week, target)?)),
        (false, true) => Ok((render_field(&source.day_of_month, target)?, "?".into())),
        (false, false) => Err(ConversionError::DayFieldsNotRepresentable { target }),
    }
}

fn render_field(field: &Field, target: ConversionTarget) -> Result<String, ConversionError> {
    field
        .terms
        .iter()
        .map(|term| render_term(term, field.kind, target))
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join(","))
}

fn render_term(
    term: &Term,
    kind: FieldKind,
    target: ConversionTarget,
) -> Result<String, ConversionError> {
    let normalize_weekday = kind == FieldKind::DayOfWeek && target != ConversionTarget::Posix;
    let number = |value: u32| render_number(value, kind, target);

    match term {
        Term::All => Ok("*".into()),
        Term::NoSpecific => Ok(if target.requires_question_day() {
            "?".into()
        } else {
            "*".into()
        }),
        Term::Single(value) => Ok(number(*value)),
        Term::Range(start, end)
            if normalize_weekday
                && (matches!(target, ConversionTarget::Quartz | ConversionTarget::Aws)
                    || *end == 7) =>
        {
            let values = (*start..=*end)
                .map(|value| render_number(value, kind, target))
                .collect::<BTreeSet<_>>();
            Ok(values.into_iter().collect::<Vec<_>>().join(","))
        }
        Term::Range(start, end) => Ok(format!("{}-{}", number(*start), number(*end))),
        Term::Step { base, step } if normalize_weekday => {
            let (start, end) = match base {
                StepBase::Whole => kind.bounds(),
                StepBase::From(start) => (*start, kind.bounds().1),
                StepBase::Range(start, end) => (*start, *end),
            };
            let values = (start..=end)
                .step_by(*step as usize)
                .map(|value| render_number(value, kind, target))
                .collect::<BTreeSet<_>>();
            Ok(values.into_iter().collect::<Vec<_>>().join(","))
        }
        Term::Step { base, step } => {
            let base = match base {
                StepBase::Whole => "*".into(),
                StepBase::From(start) => number(*start),
                StepBase::Range(start, end) => format!("{}-{}", number(*start), number(*end)),
            };
            Ok(format!("{base}/{step}"))
        }
        Term::LastDayOfMonth if target == ConversionTarget::Quartz => Ok("L".into()),
        Term::LastDayOfMonthOffset(offset) if target == ConversionTarget::Quartz => {
            Ok(format!("L-{offset}"))
        }
        Term::NearestWeekday(day) if target == ConversionTarget::Quartz => Ok(format!("{day}W")),
        Term::LastWeekday if target == ConversionTarget::Quartz => Ok("LW".into()),
        Term::NthWeekday { weekday, nth } if target == ConversionTarget::Quartz => {
            Ok(format!("{}#{nth}", number(*weekday)))
        }
        Term::LastWeekdayOfMonth(weekday) if target == ConversionTarget::Quartz => {
            Ok(format!("{}L", number(*weekday)))
        }
        Term::LastDayOfMonth => Err(unsupported_special(target, "L")),
        Term::LastDayOfMonthOffset(_) => Err(unsupported_special(target, "L-n")),
        Term::NearestWeekday(_) => Err(unsupported_special(target, "W")),
        Term::LastWeekday => Err(unsupported_special(target, "LW")),
        Term::NthWeekday { .. } => Err(unsupported_special(target, "#")),
        Term::LastWeekdayOfMonth(_) => Err(unsupported_special(target, "dL")),
    }
}

fn unsupported_special(target: ConversionTarget, token: &'static str) -> ConversionError {
    ConversionError::UnsupportedSpecialToken { target, token }
}

fn render_number(value: u32, kind: FieldKind, target: ConversionTarget) -> String {
    let value = if kind == FieldKind::DayOfWeek {
        match target {
            ConversionTarget::Quartz | ConversionTarget::Aws => value % 7 + 1,
            ConversionTarget::Kubernetes | ConversionTarget::GithubActions => value % 7,
            ConversionTarget::Posix => value,
        }
    } else {
        value
    };
    value.to_string()
}

fn field_values(field: &Field) -> Vec<u32> {
    let (min, max) = field.kind.bounds();
    (min..=max)
        .filter(|value| {
            field
                .terms
                .iter()
                .any(|term| term_matches_value(term, *value, field.kind))
        })
        .collect()
}

fn field_is_all(field: &Field) -> bool {
    let (min, max) = field.kind.bounds();
    (min..=max).all(|value| {
        field
            .terms
            .iter()
            .any(|term| term_matches_value(term, value, field.kind))
    })
}

fn term_matches_value(term: &Term, value: u32, kind: FieldKind) -> bool {
    let fold = |candidate: u32| {
        if kind == FieldKind::DayOfWeek {
            candidate % 7 == value % 7
        } else {
            candidate == value
        }
    };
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

fn validate_quartz_year(field: &Field) -> Result<(), ConversionError> {
    for term in &field.terms {
        let value = match term {
            Term::Single(year) if *year > 2099 => Some(*year),
            Term::Range(_, end) if *end > 2099 => Some(*end),
            Term::Step {
                base: StepBase::From(start),
                ..
            } if *start > 2099 => Some(*start),
            Term::Step {
                base: StepBase::Range(_, end),
                ..
            } if *end > 2099 => Some(*end),
            _ => None,
        };
        if let Some(year) = value {
            return Err(ConversionError::QuartzYearOutOfRange {
                token: field.raw.clone(),
                year,
            });
        }
    }
    Ok(())
}

fn year_may_extend_past_quartz(field: &Field) -> bool {
    field.terms.iter().any(|term| {
        matches!(
            term,
            Term::All
                | Term::Step {
                    base: StepBase::Whole | StepBase::From(_),
                    ..
                }
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse_with, ParseOptions};

    #[test]
    fn posix_to_aws_inserts_question_and_renumbers_weekdays() {
        let expression = crate::parse("0 9 * * 1-5").unwrap();
        let result = convert(&expression, ConversionTarget::Aws).unwrap();
        assert_eq!(result.expression, "0 9 ? * 2,3,4,5,6 *");
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn aws_to_posix_converts_question_to_wildcard_and_weekdays() {
        let expression = parse_with(
            "0 9 ? * 2-6 2030",
            &ParseOptions::new().with_dialect(Dialect::Aws),
        )
        .unwrap();
        let result = convert(&expression, ConversionTarget::Posix).unwrap();
        assert_eq!(result.expression, "0 9 * * 1-5");
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].code, "year-dropped");
    }

    #[test]
    fn or_trap_with_two_restricted_days_is_not_silently_converted() {
        let expression = crate::parse("0 9 1 * 1").unwrap();
        assert!(matches!(
            convert(&expression, ConversionTarget::Aws),
            Err(ConversionError::DayFieldsNotRepresentable {
                target: ConversionTarget::Aws
            })
        ));
    }

    #[test]
    fn nonzero_seconds_are_dropped_with_a_warning_for_posix() {
        let expression = crate::parse_with(
            "30 0 9 * * *",
            &ParseOptions::new().with_dialect(Dialect::UnixSeconds),
        )
        .unwrap();
        let result = convert(&expression, ConversionTarget::Posix).unwrap();
        assert_eq!(result.expression, "0 9 * * *");
        assert_eq!(result.warnings[0].code, "seconds-dropped");
    }

    #[test]
    fn github_actions_conversion_warns_that_timezone_is_external_metadata() {
        let expression = crate::parse("0 9 * * 1-5").unwrap();
        let result = convert(&expression, ConversionTarget::GithubActions).unwrap();
        assert_eq!(result.expression, "0 9 * * 1-5");
        assert_eq!(result.warnings[0].code, "timezone-not-preserved");
    }

    #[test]
    fn posix_sunday_to_saturday_range_is_renumbered_for_aws() {
        let expression = crate::parse("0 9 * * 0-6").unwrap();
        let result = convert(&expression, ConversionTarget::Aws).unwrap();
        assert_eq!(result.expression, "0 9 ? * 1,2,3,4,5,6,7 *");
    }

    #[test]
    fn stepped_posix_weekdays_keep_the_same_matching_days_in_aws() {
        let expression = crate::parse("0 9 * * */2").unwrap();
        let result = convert(&expression, ConversionTarget::Aws).unwrap();
        assert_eq!(result.expression, "0 9 ? * 1,3,5,7 *");
    }

    #[test]
    fn sunday_seven_is_normalized_for_kubernetes_and_github_actions() {
        for (target, dialect) in [
            (ConversionTarget::Kubernetes, Dialect::Kubernetes),
            (ConversionTarget::GithubActions, Dialect::GithubActions),
        ] {
            let sunday = crate::parse("0 9 * * 7").unwrap();
            let converted = convert(&sunday, target).unwrap();
            assert_eq!(converted.expression, "0 9 * * 0");
            parse_with(
                &converted.expression,
                &ParseOptions::new().with_dialect(dialect),
            )
            .unwrap();

            let weekend = crate::parse("0 9 * * 6-7").unwrap();
            let converted = convert(&weekend, target).unwrap();
            assert_eq!(converted.expression, "0 9 * * 0,6");
            parse_with(
                &converted.expression,
                &ParseOptions::new().with_dialect(dialect),
            )
            .unwrap();
        }
    }

    #[test]
    fn zero_seconds_are_preserved_without_a_loss_warning() {
        let expression = parse_with(
            "0 30 9 * * *",
            &ParseOptions::new().with_dialect(Dialect::UnixSeconds),
        )
        .unwrap();
        let result = convert(&expression, ConversionTarget::Posix).unwrap();
        assert_eq!(result.expression, "30 9 * * *");
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn aws_wildcard_year_warns_when_converted_to_quartz() {
        let expression = parse_with(
            "0 9 ? * 2 *",
            &ParseOptions::new().with_dialect(Dialect::Aws),
        )
        .unwrap();
        let result = convert(&expression, ConversionTarget::Quartz).unwrap();
        assert_eq!(result.expression, "0 0 9 ? * 2 *");
        assert_eq!(result.warnings[0].code, "year-range-truncated");
    }

    #[test]
    fn aws_year_beyond_quartz_limit_is_rejected() {
        let expression = parse_with(
            "0 9 ? * 2 2100",
            &ParseOptions::new().with_dialect(Dialect::Aws),
        )
        .unwrap();
        assert!(matches!(
            convert(&expression, ConversionTarget::Quartz),
            Err(ConversionError::QuartzYearOutOfRange { year: 2100, .. })
        ));
    }
}
