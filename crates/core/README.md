# cronlens-core

The pure, I/O-free engine behind [cronlens](https://github.com/SNO7E-G/CronLens).

It parses supported forms of POSIX, Quartz, AWS EventBridge, Kubernetes, and
GitHub Actions cron expressions into one normalized AST, turns that AST into
plain English, computes timezone- and DST-aware next runs, reports DST and
day-of-month/day-of-week OR-trap warnings, checks fixed-duration overlaps, and
converts supported expressions between those dialects with loss warnings. The
CLI provides an initial whole-file lint for five-field crontabs. Conversion is
limited to parser-supported syntax: Quartz `L`/`W`/`#` and systemd
`OnCalendar` are not supported.

The crate does no I/O and reads no clock of its own except where you hand it a
reference time, which keeps it usable from a CLI and suitable for future WASM,
pre-commit, and language-server integrations.

```rust
use cronlens_core::{convert, parse, describe, ConversionTarget};

let expr = parse("0 9 * * 1-5").unwrap();
assert_eq!(describe(&expr), "At 9:00 AM, Monday through Friday.");
let converted = convert(&expr, ConversionTarget::Aws).unwrap();
assert_eq!(converted.expression, "0 9 ? * 2,3,4,5,6 *");
```

Dual-licensed under MIT or Apache-2.0.
