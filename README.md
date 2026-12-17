<div align="center">

# cronlens

**cron for humans — with a safety net.**

Paste a cron expression and get plain English, the next runs in a timezone, and
warnings for DST transitions and the day-of-month/day-of-week OR trap. Supply a
runtime estimate to detect overlaps in the upcoming run window. `cronlens lint`
scans a crontab file for parse errors and several schedule hazards; broader lint
rules remain on the roadmap. A limited cross-dialect conversion preview is
available for five cron targets.

[![CI](https://github.com/SNO7E-G/CronLens/actions/workflows/ci.yml/badge.svg)](https://github.com/SNO7E-G/CronLens/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
![Status](https://img.shields.io/badge/status-alpha-orange.svg)

</div>

---

## Why cronlens

Cron syntax is famously unreadable, and the tooling splits into two camps that
never meet. **Translators** (`cronstrue`, crontab.guru) turn `0 9 * * 1-5` into
"At 9:00 AM, Monday through Friday" and stop there — no timing, no timezone, no
warnings. **Scheduler libraries** (`croniter`, `cronsim`) compute *when* a job
fires but hand you raw datetimes, not explanations, and live inside your code,
not your terminal.

So developers still ship cron jobs that:

- **fire at the wrong time twice a year** because nobody modeled the DST
  transition — the 2:30 AM job that silently *skips* every spring and runs
  *twice* every fall;
- **hammer the box at midnight** because every job landed on `0 0 * * *` — a
  self-inflicted thundering herd;
- **stack overlapping runs** because a 40-minute job is scheduled every 30
  minutes and nothing warned that it would.

**cronlens is the missing middle:** one CLI that explains a schedule, shows its
upcoming runs, and warns about supported hazards such as DST gaps, repeated
hours, day-field OR behavior, and overlaps for a supplied runtime estimate.
Broader production linting is on the roadmap.

```console
$ cronlens "0 9 * * 1-5"
At 9:00 AM, Monday through Friday.
```

## What makes it different

|                              | cronstrue | crontab.guru | croniter | **cronlens** |
| ---------------------------- | :-------: | :----------: | :------: | :----------: |
| Plain-English translation    |     ✅    |      ✅      |    ❌    |      ✅      |
| Next runs                    |     ❌    |      ✅      |    ✅    |      ✅      |
| Timezone aware               |     ❌    |      ❌      |    ✅    |      ✅      |
| **DST skip / double warnings** |   ❌    |      ❌      | math only |    ✅      |
| **Overlap detection**        |     ❌    |      ❌      |    ❌    | ⚠ fixed-duration window |
| **Whole-crontab lint**       |     ❌    |    partial   |    ❌    | ⚠ initial rules |
| Cross-dialect convert        |     ❌    |      ❌      |    ❌    | ⚠ limited preview |
| Runs in your terminal / CI   |     ❌    |      ❌      | library  |      ✅      |

Current differentiators:

1. **DST-aware next runs and warnings.** The CLI identifies nonexistent spring-
   forward wall times and repeated fall-back times, and lists both actual
   occurrences in a fall-back hour.
2. **Day-field OR-trap note.** When both POSIX day fields are restricted, cron
   matches either field; cronlens calls out that surprising behavior.
3. **Schedule review.** `--diff` compares human-readable descriptions and
   annual run counts.
4. **Fixed-duration overlap checks.** `--duration` compares actual upcoming
   starts, including both fall-back occurrences, with an estimated runtime.
5. **Initial crontab linting.** `lint` parses five-field job entries and reports
   semantic duplicates, the day-field OR-trap, every-minute schedules, and
   same-time starts whose date constraints coincide.
6. **Loss-aware conversion preview.** `--to` converts supported ordinary cron
   expressions among POSIX, Quartz, AWS EventBridge, Kubernetes, and GitHub
   Actions. It warns about dropped precision/year restrictions, notes that
   GitHub Actions timezone settings live in workflow metadata, and refuses
   day-field combinations it cannot preserve.

Linting does not yet handle shell continuations, validate `CRON_TZ` values, or
emit SARIF; synchronized-start checks require identical hour/minute masks and
matching raw `CRON_TZ` assignments. The converter is intentionally limited:
`systemd OnCalendar` and Quartz `L`/`W`/`#` parsing are not supported. Quartz
conversion also rejects years beyond 2099; AWS supports years through 2199.
Overlap analysis covers only the requested upcoming-run window and a fixed
runtime estimate; it does not infer durations from logs.

## Install

> **Status: alpha.** The engine and command surface are being built out in
> public across tagged releases (see [Roadmap](#roadmap)). Prebuilt binaries are
> attached to each GitHub release.

From source (requires a [Rust toolchain](https://rustup.rs)):

```console
cargo install --git https://github.com/SNO7E-G/CronLens cronlens-cli
```

Homebrew, Scoop, `cargo install cronlens`, and a `curl | sh` installer land with
v1.0.

## Usage

```console
# Translate + the next runs (the default)
$ cronlens "0 9 * * 1-5" --tz America/New_York --next 4
At 9:00 AM, Monday through Friday.

Next 4 runs (America/New_York):
   1. Thu 2026-07-23 09:00 AM EDT
   2. Fri 2026-07-24 09:00 AM EDT
   3. Mon 2026-07-27 09:00 AM EDT
   4. Tue 2026-07-28 09:00 AM EDT
```

```console
cronlens --verbose "0 0 1 * *"                # field-by-field breakdown
cronlens "*/15 * * * *" --utc                 # runs in UTC
cronlens "0 3 * * *" --from 2026-03-01        # anchor the run list at a date
cronlens "* * * * *" --from 2026-11-01T01:30:00-05:00 # select a fold occurrence
cronlens "30 2 * * *" --tz America/New_York   # ⚠ warns about the DST-skipped run
cronlens "0 9 * * 1-5" --format json          # machine-readable output for CI
cronlens "0 9 * * 1-5" --diff "0 9 * * *"     # compare a schedule change
cronlens "0 9 * * 1-5" --diff "0 9 * * *" --format json
cronlens --dialect quartz "0 0 12 * * ?"      # pin a dialect
cronlens --dialect github-actions "0 9 * * 1-5" # defaults to UTC
cronlens --dialect github-actions --tz America/New_York "0 9 * * 1-5" # model schedule.timezone
cronlens "*/30 * * * *" --duration 42m --next 4 # compare runtime with actual starts
cronlens lint ./crontab --format json          # user-crontab audit
cronlens lint /etc/crontab --system            # system crontab's user column
cronlens "0 9 * * 1-5" --to aws                # convert to EventBridge syntax
cronlens "0 9 * * 1-5" --to github-actions --format json
cronlens "0 9 * * 1-5" --next 0               # translation only, no run list
```

When a run in the window falls in a spring-forward gap or a fall-back overlap,
`cronlens` says so and exits `1`:

```console
$ cronlens "30 2 * * *" --tz America/New_York --from 2027-03-12 --next 5
...
⚠ 2027-03-14 02:30 does not exist (spring-forward) — this run will be SKIPPED.
```

The scheduler models DST gaps and repeated hours, and invalid input is reported
with field-level errors and a non-zero exit code. `--diff`, fixed-duration
`--duration` overlap analysis, an initial `lint` command, and the limited
`--to` conversion preview are available; deterministic `gen` remains planned.

## Roadmap

cronlens ships in small, well-tested increments. Each phase is a release.

| Release | Theme          | Highlights                                                        |
| ------- | -------------- | ----------------------------------------------------------------- |
| ✅ v0.1 | Translate      | POSIX parser, nicknames, plain-English `describe`, golden tests   |
| ✅ v0.2 | Timing         | Next-run engine (DST-correct, croniter-verified), `--tz` / `--next` / `--from`, multi-error validation |
| ✅ v0.3 | Safety net     | DST skip/double warnings, `--format json`, CI exit codes         |
| ✅ v0.4 | Review         | `--diff` (before/after + runs/year), day-field OR-trap detector  |
| ✅ v0.5 | Interop preview | Loss-aware `--to` for POSIX, Quartz, AWS, Kubernetes, and GitHub Actions |
| v0.6    | Guardrails      | Quartz `L` / `W` / `#`, `--dst-policy`, broader lint, SARIF, richer overlap analysis |
| v0.8    | Synthesis       | Deterministic `gen` (English → cron) |
| v1.0    | Polish & reach | `--calendar` heatmap, `.ics` export, WASM playground, distribution |

## Architecture

A pure, I/O-free core drives everything, so the same engine can power the CLI, a
future WASM playground, a pre-commit hook, and a language server.

```
crates/
├── core/   # parse → describe → schedule → DST/overlap analysis → conversion
├── cli/    # args, file-level lint parsing, rendering, and exit codes
```

Timezone and DST math is delegated to the battle-tested IANA database via
`chrono` / `chrono-tz` — never hand-rolled.

## Contributing

Issues and PRs are welcome. See [CONTRIBUTING](CONTRIBUTING.md) and the
[Code of Conduct](CODE_OF_CONDUCT.md). The current test suite includes golden
translation cases and differential schedule fixtures; expanding dialect and
CLI-contract coverage is an ongoing priority.

## License

Dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
