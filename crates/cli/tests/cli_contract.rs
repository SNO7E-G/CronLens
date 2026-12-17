use std::fs;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn cronlens(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cronlens"))
        .args(args)
        .output()
        .expect("cronlens binary should launch")
}

fn lint_crontab(contents: &str, extra_args: &[&str]) -> Output {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after the epoch")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("cronlens-{}-{nonce}.tab", std::process::id()));
    fs::write(&path, contents).expect("temporary crontab should be written");
    let path = path.to_str().expect("temporary path should be UTF-8");
    let mut args = vec!["lint", path];
    args.extend_from_slice(extra_args);
    let output = cronlens(&args);
    fs::remove_file(path).expect("temporary crontab should be removed");
    output
}

#[test]
fn quartz_weekday_numbers_use_sunday_as_one() {
    let output = cronlens(&["--dialect", "quartz", "--next", "0", "0 0 0 ? * 1"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(stdout.contains("Sunday"), "{stdout}");
    assert!(!stdout.contains("Monday"), "{stdout}");
}

#[test]
fn convert_posix_to_aws_is_semantics_aware() {
    let output = cronlens(&["--to", "aws", "0 9 * * 1-5"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "0 9 ? * 2,3,4,5,6 *"
    );
}

#[test]
fn convert_to_quartz_adds_seconds_and_uses_quartz_weekday_numbers() {
    let output = cronlens(&["--to", "quartz", "0 9 * * 1-5"]);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "0 0 9 ? * 2,3,4,5,6"
    );
}

#[test]
fn conversion_reports_lost_year_and_external_timezone_metadata() {
    let aws = cronlens(&[
        "--dialect",
        "aws",
        "--to",
        "posix",
        "--format",
        "json",
        "0 9 ? * 2-6 2030",
    ]);
    assert_eq!(aws.status.code(), Some(1));
    let aws_value: serde_json::Value =
        serde_json::from_slice(&aws.stdout).expect("conversion output should be JSON");
    assert_eq!(aws_value["converted"], "0 9 * * 1-5");
    assert_eq!(aws_value["warnings"][0]["code"], "year-dropped");

    let gha = cronlens(&["--to", "github-actions", "--format", "json", "0 9 * * 1-5"]);
    assert_eq!(gha.status.code(), Some(1));
    let gha_value: serde_json::Value =
        serde_json::from_slice(&gha.stdout).expect("conversion output should be JSON");
    assert_eq!(gha_value["warnings"][0]["code"], "timezone-not-preserved");
}

#[test]
fn conversion_refuses_unrepresentable_day_or_semantics() {
    let output = cronlens(&["--to", "aws", "--format", "json", "0 9 1 * 1"]);
    assert_eq!(output.status.code(), Some(2));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("conversion error should be JSON");
    assert_eq!(value["valid"], true);
    assert_eq!(value["converted"], false);
    assert_eq!(value["error"]["type"], "conversion");
}

#[test]
fn nonzero_seconds_are_dropped_only_with_a_json_warning() {
    let output = cronlens(&["--to", "posix", "--format", "json", "30 0 9 * * *"]);
    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("conversion output should be JSON");
    assert_eq!(value["converted"], "0 9 * * *");
    assert_eq!(value["warnings"][0]["code"], "seconds-dropped");
}

#[test]
fn posix_question_mark_is_invalid_input() {
    let output = cronlens(&["--next", "0", "0 0 ? * *"]);
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not allowed"));
}

#[test]
fn diff_json_is_machine_readable() {
    let output = cronlens(&[
        "--utc",
        "--format",
        "json",
        "--diff",
        "0 0 1 1 *",
        "0 0 2 1 *",
    ]);
    assert!(output.status.success());
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("diff output should be JSON");
    assert_eq!(value["command"], "diff");
    assert_eq!(value["valid"], true);
    assert!(value["before"]["runs_per_year"].is_number());
    assert!(value["after"]["runs_per_year"].is_number());
}

#[test]
fn diff_json_parse_errors_keep_structured_details() {
    let output = cronlens(&["--format", "json", "60 0 * * *", "--diff", "0 0 * * *"]);
    assert_eq!(output.status.code(), Some(3));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("error output should be JSON");
    assert_eq!(value["command"], "diff");
    assert_eq!(value["side"], "before");
    assert_eq!(value["details"]["type"], "field");
    assert_eq!(value["details"]["field"], "minute");
}

#[test]
fn from_offset_can_select_the_second_fall_back_occurrence() {
    let output = cronlens(&[
        "--tz",
        "America/New_York",
        "--from",
        "2026-11-01T01:30:00-05:00",
        "--next",
        "1",
        "* * * * *",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("01:31 AM EST"), "{stdout}");
    assert!(!stdout.contains("01:31 AM EDT"), "{stdout}");
}

#[test]
fn operational_errors_are_json_when_json_was_requested() {
    let output = cronlens(&[
        "--format",
        "json",
        "--tz",
        "Invalid/Timezone",
        "--next",
        "1",
        "0 9 * * *",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("operational error should be JSON");
    assert_eq!(value["valid"], false);
    assert_eq!(value["details"]["type"], "operational");
}

#[test]
fn duration_overlap_analysis_is_included_in_json_and_warns() {
    let output = cronlens(&[
        "--utc",
        "--from",
        "2026-07-21T10:01:00+00:00",
        "--next",
        "4",
        "--duration",
        "42m",
        "--format",
        "json",
        "*/30 * * * *",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("overlap output should be JSON");
    assert_eq!(value["job_duration_seconds"], 2520);
    assert_eq!(value["overlaps"].as_array().unwrap().len(), 3);
    assert_eq!(value["overlaps"][0]["overlap_by_ms"], 720_000);
}

#[test]
fn duration_must_be_positive_and_have_a_unit() {
    for invalid in ["0m", "-2h", "15", "3w"] {
        let output = cronlens(&["--duration", invalid, "0 9 * * *"]);
        assert_eq!(output.status.code(), Some(2), "input {invalid}");
    }
}

#[test]
fn duration_requires_a_schedulable_run_window() {
    let empty_window = cronlens(&[
        "--duration",
        "1h",
        "--next",
        "0",
        "--format",
        "json",
        "0 9 * * *",
    ]);
    assert_eq!(empty_window.status.code(), Some(2));
    let value: serde_json::Value =
        serde_json::from_slice(&empty_window.stdout).expect("empty-window error should be JSON");
    assert_eq!(value["details"]["type"], "operational");

    let event_triggered = cronlens(&["--duration", "1h", "--format", "json", "@reboot"]);
    assert_eq!(event_triggered.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_slice(&event_triggered.stdout)
        .expect("event-triggered error should be JSON");
    assert_eq!(value["details"]["type"], "operational");
}

#[test]
fn lint_reports_semantic_duplicates_or_trap_and_synchronized_jobs() {
    let output = lint_crontab(
        "MAILTO=ops@example.com\n# daily jobs\n0 0 1 * * first\n0 0 1 * * second\n0 0 1 * 1 third\n* * * * * frequent\n@reboot start-on-boot\n",
        &["--format", "json"],
    );
    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("lint output should be JSON");
    assert_eq!(value["jobs"], 5);
    let findings = value["findings"].as_array().unwrap();
    assert!(findings
        .iter()
        .any(|finding| finding["rule"] == "duplicate-schedule"));
    assert!(findings
        .iter()
        .any(|finding| finding["rule"] == "day-field-or-trap"));
    assert!(findings
        .iter()
        .any(|finding| finding["rule"] == "synchronized-starts"));
    assert!(findings
        .iter()
        .any(|finding| finding["rule"] == "every-minute"));
}

#[test]
fn lint_returns_invalid_status_and_line_details_for_bad_entries() {
    let output = lint_crontab(
        "# valid comment\n0 9 * * * /usr/bin/job\n60 0 * * * invalid\n0 0 * *\n",
        &["--format", "json"],
    );
    assert_eq!(output.status.code(), Some(3));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("lint output should be JSON");
    assert_eq!(value["valid"], false);
    assert_eq!(value["issues"].as_array().unwrap().len(), 2);
    assert_eq!(value["issues"][0]["line"], 3);
    assert_eq!(value["issues"][1]["line"], 4);
}

#[test]
fn lint_clean_file_exits_successfully() {
    let output = lint_crontab(
        "PATH=/usr/bin:/bin\n# weekdays only\n0 9 * * 1-5 /usr/bin/report\n@hourly /usr/bin/cleanup\n",
        &["--format", "json"],
    );
    assert_eq!(output.status.code(), Some(0));
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("lint output should be JSON");
    assert_eq!(value["valid"], true);
    assert!(value["findings"].as_array().unwrap().is_empty());
}

#[test]
fn lint_system_mode_parses_the_username_column_and_requires_a_command() {
    let valid = lint_crontab(
        "0 9 * * 1-5 root /usr/bin/report\n",
        &["--system", "--format", "json"],
    );
    assert_eq!(valid.status.code(), Some(0));
    let value: serde_json::Value =
        serde_json::from_slice(&valid.stdout).expect("system lint output should be JSON");
    assert_eq!(value["system_format"], true);
    assert_eq!(value["jobs"], 1);

    let missing_command = lint_crontab("0 9 * * 1-5 root\n", &["--system", "--format", "json"]);
    assert_eq!(missing_command.status.code(), Some(3));
}

#[test]
fn github_actions_defaults_to_utc_but_honors_workflow_timezone() {
    let default = cronlens(&[
        "--dialect",
        "github-actions",
        "--from",
        "2026-07-22",
        "--next",
        "1",
        "0 9 * * *",
    ]);
    assert_eq!(default.status.code(), Some(1));
    let stdout = String::from_utf8(default.stdout).expect("UTF-8 output");
    assert!(stdout.contains("Next 1 run (UTC)"), "{stdout}");
    assert!(stdout.contains("schedules default to UTC"), "{stdout}");

    let configured = cronlens(&[
        "--dialect",
        "github-actions",
        "--tz",
        "America/New_York",
        "--from",
        "2026-07-22",
        "--next",
        "1",
        "0 9 * * *",
    ]);
    assert!(configured.status.success());
    let stdout = String::from_utf8(configured.stdout).expect("UTF-8 output");
    assert!(stdout.contains("Next 1 run (America/New_York)"), "{stdout}");
    assert!(!stdout.contains("default to UTC"), "{stdout}");
}
