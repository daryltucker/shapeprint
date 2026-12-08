//! Property-based tests: the two headline promises as invariants over the
//! whole input space, not over hand-picked examples.
//!
//! The promises (README / SCHEMA.md / PROJECT_BRIEF):
//!
//! 1. **Nothing is dropped silently** — every cap is counted, every failure is
//!    diagnosed, and the record accounting balances.
//! 2. **It never crashes on bad input, and exit codes tell the truth.**
//!
//! Where `tests/cli.rs` pins individual behaviours, these properties sweep the
//! input space: random bytes (raw noise, valid UTF-8, mostly-valid text with
//! injected corruption), random JSON values, random JSONL streams, and random
//! limit configurations. Every property below is an equation or a biconditional
//! the library must satisfy for *every* generated case — a failure here is a
//! promise break, not a fixture mismatch.
//!
//! Test names follow the repo convention: named after the invariant they
//! protect, never after a defect.

use proptest::prelude::*;
use proptest::strategy::BoxedStrategy;
use proptest::test_runner::TestCaseError;
use serde_json::Value;
use shapeprint::{Limits, PROFILE_VERSION, Profile, profile_json};
use std::process::{Command, Stdio};

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// A random JSON scalar: null, bool, integer (signed/unsigned), finite float,
/// or a string of arbitrary Unicode (multibyte included).
///
/// Floats are filtered to finite values: JSON has no NaN/Inf, and a generated
/// value must survive `serde_json::to_string` on the way into the profiler.
fn json_leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>()
            .prop_filter("finite", |f| f.is_finite())
            .prop_map(Value::from),
        prop::collection::vec(any::<char>(), 0..12)
            .prop_map(|chars| Value::String(chars.into_iter().collect())),
    ]
}

/// A random `serde_json::Value`, nested to `depth` levels with up to 4
/// children per container.
///
/// Recursive strategies need a concrete return type at every level, hence
/// `BoxedStrategy`; termination is structural (the depth parameter strictly
/// decreases), not hopeful.
fn json_value(depth: u8) -> BoxedStrategy<Value> {
    if depth == 0 {
        return json_leaf().boxed();
    }
    let child = json_value(depth - 1);
    prop_oneof![
        3 => json_leaf(),
        2 => prop::collection::vec(child.clone(), 0..4).prop_map(Value::Array),
        2 => prop::collection::btree_map(
                (0..10u8).prop_map(|n| format!("key{n}")),
                child,
                0..4,
            )
            .prop_map(|map| Value::Object(map.into_iter().collect())),
    ]
    .boxed()
}

/// Valid UTF-8 text, multibyte-heavy: arbitrary Unicode characters encoded to
/// bytes. Sizes run past the reader's 8 KiB buffer so characters straddle
/// chunk boundaries.
fn utf8_text() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<char>(), 0..3_000)
        .prop_map(|chars| chars.into_iter().collect::<String>().into_bytes())
}

/// Mostly-valid UTF-8 text with 0-3 random bytes injected: the carry /
/// `valid_up_to` / `error_len` paths of the line reader see genuinely
/// corrupted sequences, not just noise.
fn utf8_text_with_corruption() -> impl Strategy<Value = Vec<u8>> {
    utf8_text().prop_flat_map(|bytes| {
        let len = bytes.len().max(1);
        prop::collection::vec(
            (any::<usize>().prop_map(move |n| n % len), any::<u8>()),
            0..3,
        )
        .prop_map(move |corruptions| {
            let mut output = bytes.clone();
            for (position, byte) in corruptions {
                if let Some(slot) = output.get_mut(position) {
                    *slot = byte;
                }
            }
            output
        })
    })
}

/// Random input bytes with a bias toward the shapes that stress the reader:
/// raw noise, valid UTF-8, and mostly-valid text with injected corruption.
fn arbitrary_input_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        5 => prop::collection::vec(any::<u8>(), 0..12_000),
        3 => utf8_text(),
        2 => utf8_text_with_corruption(),
    ]
}

/// One JSONL line: usually valid JSON, sometimes corrupted (truncated,
/// byte-flipped, or garbage-appended), occasionally blank.
///
/// A corruption may accidentally produce valid JSON, or inject a `'\n'` that
/// splits the line in two. That is fine by design: the accounting properties
/// measure the *mirrored split of the final bytes*, never the generator's
/// intent, so no assumption about corruption is load-bearing.
fn jsonl_line() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        5 => valid_json_line(),
        3 => corrupted_json_line(),
        1 => (0..4usize).prop_map(|kind| match kind {
            0 => Vec::new(),
            1 => vec![b' '],
            2 => vec![b'\t'],
            _ => vec![b' ', b' ', b'\t', b' '],
        }),
    ]
}

fn valid_json_line() -> impl Strategy<Value = Vec<u8>> {
    json_value(4).prop_map(|value| {
        serde_json::to_string(&value)
            .expect("a generated value always serializes")
            .into_bytes()
    })
}

fn corrupted_json_line() -> impl Strategy<Value = Vec<u8>> {
    valid_json_line().prop_flat_map(|line| {
        let len = line.len();
        let truncated = line.clone();
        let flipped = line.clone();
        let appended = line;
        prop_oneof![
            // truncate mid-value
            any::<usize>().prop_map(move |n| truncated[..n % (len + 1)].to_vec()),
            // flip bytes
            prop::collection::vec(
                (
                    any::<usize>().prop_map(move |n| n % len.max(1)),
                    any::<u8>()
                ),
                1..4,
            )
            .prop_map(move |flips| {
                let mut output = flipped.clone();
                for (position, byte) in flips {
                    if let Some(slot) = output.get_mut(position) {
                        *slot = byte;
                    }
                }
                output
            }),
            // append garbage (may introduce newlines — fine, see doc above)
            prop::collection::vec(any::<u8>(), 1..8).prop_map(move |garbage| {
                let mut output = appended.clone();
                output.extend(garbage);
                output
            }),
        ]
    })
}

/// A JSONL-shaped stream: 1-12 lines, newline-joined, no trailing newline.
fn jsonl_stream() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(jsonl_line(), 1..12).prop_map(|lines| {
        let mut output = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                output.push(b'\n');
            }
            output.extend_from_slice(line);
        }
        output
    })
}

/// Input for the document (`--format json`) path: raw bytes (mostly parse
/// errors → exit 2), streams misread as documents (trailing-data diagnostics
/// → exit 3), or well-formed documents (→ exit 0/4).
fn document_input() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => arbitrary_input_bytes(),
        3 => jsonl_stream(),
        3 => json_value(4).prop_map(|value| serde_json::to_string(&value)
            .expect("a generated value always serializes")
            .into_bytes()),
    ]
}

/// Limits biased toward the edges: mostly defaults, sometimes one cap
/// tightened, sometimes everything tight, sometimes the output cap small.
/// Keeps the cap-accounting properties honest without spending the whole
/// budget on degenerate configurations. (`max_output_bytes` is ignored by the
/// library — only the CLI enforces it — so the small-output branch is inert
/// here and load-bearing in the CLI properties.)
fn limits_strategy() -> impl Strategy<Value = Limits> {
    prop_oneof![
        4 => Just(Limits::default()),
        3 => any::<usize>().prop_map(|seed| {
            let mut limits = Limits::default();
            let small = 1 + seed % 8;
            match seed % 9 {
                0 => limits.max_paths = small,
                1 => limits.max_depth = small,
                2 => limits.max_variants = small,
                3 => limits.max_examples = small,
                4 => limits.max_example_bytes = small,
                5 => limits.max_exact_values = small,
                6 => limits.max_records = small,
                7 => limits.max_record_bytes = small,
                _ => limits.max_diagnostics = small,
            }
            limits
        }),
        2 => any::<usize>().prop_map(|seed| Limits {
            max_paths: 1 + seed % 4,
            max_depth: 1 + seed % 4,
            max_variants: 1 + seed % 4,
            max_examples: seed % 3,
            max_example_bytes: seed % 16,
            max_exact_values: seed % 4,
            max_records: seed % 4,
            max_record_bytes: 1 + seed % 64,
            max_diagnostics: seed % 4,
            max_output_bytes: Limits::default().max_output_bytes,
        }),
        1 => any::<usize>().prop_map(|seed| Limits {
            max_output_bytes: 1 + seed % 512,
            ..Limits::default()
        }),
    ]
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The CLI binary under test, built fresh by cargo for the test process.
fn binary() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_shapeprint"))
}

struct CliRun {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs the binary against a temporary input file.
///
/// File input rather than a stdin pipe: a piped stdin can deadlock against a
/// full stdout pipe (the child exits early → EPIPE on our write, or blocks on
/// a stdout nobody drains), and these properties generate enough input and
/// enough distinct paths for that to be a real risk. With an explicit
/// `--format`, file and stdin take the identical code path through
/// `profile_json`; stdin-specific behaviour is pinned in `tests/cli.rs`.
fn run_with_input_file(args: &[&str], input: &[u8]) -> CliRun {
    let dir = tempfile::tempdir().expect("tempdir");
    let input_path = dir.path().join("input.bin");
    let stdout_path = dir.path().join("stdout.bin");
    let stderr_path = dir.path().join("stderr.bin");
    std::fs::write(&input_path, input).expect("write input");

    let mut child = Command::new(binary())
        .args(args)
        .arg(&input_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            std::fs::File::create(&stdout_path).expect("create stdout file"),
        ))
        .stderr(Stdio::from(
            std::fs::File::create(&stderr_path).expect("create stderr file"),
        ))
        .spawn()
        .expect("spawn shapeprint");
    let status = child.wait().expect("wait for shapeprint");
    CliRun {
        // A signal death (stack overflow, abort) yields `None` here; mapping
        // it to -1 keeps the "outside the contract" assertion below as the
        // single place that catches crashes, with a useful message.
        code: status.code().unwrap_or(-1),
        stdout: std::fs::read(&stdout_path).expect("read stdout"),
        stderr: std::fs::read(&stderr_path).expect("read stderr"),
    }
}

/// The CLI flag form of a `Limits` value — every cap is a flag.
fn limit_args(limits: &Limits) -> Vec<String> {
    let mut args = Vec::new();
    let mut push = |flag: &str, value: usize| {
        args.push(flag.to_owned());
        args.push(value.to_string());
    };
    push("--max-paths", limits.max_paths);
    push("--max-depth", limits.max_depth);
    push("--max-variants", limits.max_variants);
    push("--max-examples", limits.max_examples);
    push("--max-example-bytes", limits.max_example_bytes);
    push("--max-exact-values", limits.max_exact_values);
    push("--max-records", limits.max_records);
    push("--max-record-bytes", limits.max_record_bytes);
    push("--max-diagnostics", limits.max_diagnostics);
    push("--max-output-bytes", limits.max_output_bytes);
    args
}

/// Mirrors `read_bounded_line`'s line division exactly: a line runs through
/// (and includes) the next `'\n'`; a final line without a newline is still a
/// line; empty input has no lines. The accounting properties compute their
/// buckets from this mirror, so they measure what the profiler measured, not
/// what the generator intended.
fn split_lines(input: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in input.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(&input[start..=index]);
            start = index + 1;
        }
    }
    if start < input.len() {
        lines.push(&input[start..]);
    }
    lines
}

/// Truncation as a comparable string. The struct does not derive
/// `PartialEq`; serialization compares the contract fields exactly (and the
/// comparison is itself a check that the block renders).
fn truncation_json(truncation: &shapeprint::Truncation) -> String {
    serde_json::to_string(truncation).expect("truncation serializes")
}

/// Recursively checks the unconditional sample bounds on a stored example:
/// string values ≤ 129 chars (128 kept + the `…` appended on truncation),
/// array/object values ≤ 16 entries, container nesting ≤ 8 levels.
///
/// Object *keys* are deliberately unchecked: `sample_value` clones keys as-is
/// (only values are bounded), and an oversized example is discarded whole
/// rather than key-truncated — the encoded-size bound is asserted by the
/// caller against `max_example_bytes`.
///
/// Returns `Result` because `prop_assert!` expands to a `return Err(..)`: it
/// is only usable in functions whose return type accommodates that.
fn check_sample_bounds(value: &Value, depth: usize) -> Result<(), TestCaseError> {
    match value {
        Value::String(text) => prop_assert!(
            text.chars().count() <= 129,
            "string value exceeds 128 chars + ellipsis: {}",
            text.chars().count()
        ),
        Value::Array(items) => {
            prop_assert!(depth < 8, "container nesting exceeds 8 levels");
            prop_assert!(items.len() <= 16, "array exceeds 16 entries");
            for item in items {
                check_sample_bounds(item, depth + 1)?;
            }
        }
        Value::Object(entries) => {
            prop_assert!(depth < 8, "container nesting exceeds 8 levels");
            prop_assert!(entries.len() <= 16, "object exceeds 16 entries");
            for (_, child) in entries {
                check_sample_bounds(child, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The exit-code ladder as a biconditional against the profile's own account
/// of itself (SCHEMA.md §Exit codes). Shared by
/// the record-stream and document properties. Returns `Result` because
/// `prop_assert!` expands to a `return Err(..)`.
fn assert_exit_contract(run: &CliRun) -> Result<(), TestCaseError> {
    // A panic exits 101; a signal kills the process (mapped to -1). Neither
    // is in the contract. This one assertion is the end-to-end no-crash
    // promise: the binary must only ever speak 0, 2, 3, 4, or 5.
    prop_assert!(
        matches!(run.code, 0 | 2 | 3 | 4 | 5),
        "exit {} is outside the contract; stderr={}",
        run.code,
        String::from_utf8_lossy(&run.stderr)
    );

    if run.code == 5 {
        // Output-cap refusal: the message must name the cap. (A broken pipe
        // cannot happen here — stdout is a file.)
        let stderr = String::from_utf8_lossy(&run.stderr);
        prop_assert!(
            stderr.contains("max-output-bytes"),
            "exit 5 must name the cap; stderr={stderr}"
        );
        return Ok(());
    }
    if run.code == 2 {
        // Usage error / unreadable input / malformed document: no profile is
        // emitted, so stdout must be empty.
        prop_assert!(run.stdout.is_empty(), "exit 2 must not emit a profile");
        return Ok(());
    }

    // Codes 0/3/4 emit a profile, and the exit code must match the profile's
    // own account of itself in both directions.
    let profile: Profile =
        serde_json::from_slice(&run.stdout).expect("a completed run emits a parseable profile");
    let t = &profile.truncation;
    let diagnostics = !profile.diagnostics.is_empty();
    let structural_loss = !t.structural_complete || t.diagnostics > 0;

    match run.code {
        0 => prop_assert!(
            !diagnostics && t.structural_complete && t.diagnostics == 0,
            "exit 0 over a profile that is not complete: {:?}",
            t
        ),
        3 => prop_assert!(
            diagnostics,
            "exit 3 with an empty diagnostics list: {:?}",
            profile.diagnostics
        ),
        4 => prop_assert!(
            !diagnostics && structural_loss,
            "exit 4 without diagnostics and without structural loss: {:?}",
            t
        ),
        _ => prop_assert!(false, "unreachable: code {}", run.code),
    }

    // The converse: whatever the profile says, the code must follow.
    if diagnostics {
        prop_assert_eq!(run.code, 3, "diagnostics must exit 3 (precedence over 4)");
    } else if structural_loss {
        prop_assert_eq!(run.code, 4, "structural loss must exit 4");
    } else {
        prop_assert_eq!(run.code, 0, "a complete profile must exit 0");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Property 1 — no panic, on any bytes and any JSON value
// ---------------------------------------------------------------------------

proptest! {
    /// `profile_json` must return — Ok or Err — for every byte run, in every
    /// format and mode, under every limit configuration. Err is a legitimate
    /// outcome (a malformed document has no partial profile); a panic is not.
    #[test]
    fn profile_json_never_panics_on_any_bytes(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
        is_jsonl in any::<bool>(),
        mode in 0..3usize,
    ) {
        let format = if is_jsonl { "jsonl" } else { "json" };
        let mode = ["profile", "variants", "erased"][mode];
        let _ = profile_json(&input[..], format, limits, mode);
    }

    /// The same promise for structured input: every random JSON value,
    /// serialized and profiled in every format and mode, plus the public
    /// `fingerprint_value` entry point.
    #[test]
    fn profile_json_never_panics_on_any_json_value(value in json_value(4)) {
        let text = serde_json::to_string(&value)
            .expect("a generated value always serializes");
        for format in ["json", "jsonl"] {
            for mode in ["profile", "variants", "erased"] {
                let _ = profile_json(text.as_bytes(), format, Limits::default(), mode);
            }
        }
        let _ = shapeprint::fingerprint_value(&value);
    }
}

// ---------------------------------------------------------------------------
// Property 2 — the rendered profile is always valid JSON
// ---------------------------------------------------------------------------

proptest! {
    /// Every rendered profile parses back: as untyped JSON, as the typed v1
    /// contract, and in the pretty form the CLI actually emits.
    #[test]
    fn rendered_profile_is_always_valid_json(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
        is_jsonl in any::<bool>(),
    ) {
        let format = if is_jsonl { "jsonl" } else { "json" };
        let outcome = profile_json(&input[..], format, limits, "profile");
        // A malformed document has no profile to render — that exit-2 path is
        // pinned by the no-panic and CLI exit-code properties. The invariant
        // here is about profiles that exist.
        let Ok(profile) = outcome else { return Ok(()) };

        let rendered = serde_json::to_string(&profile)
            .expect("a profile serializes");
        let value: Value = serde_json::from_str(&rendered)
            .expect("the rendered profile is valid JSON");
        let back: Profile = serde_json::from_str(&rendered)
            .expect("the rendered profile matches the v1 contract");
        prop_assert_eq!(
            back.profile_version.as_str(),
            profile.profile_version.as_str()
        );
        prop_assert_eq!(value["profile_version"].as_str(), Some(PROFILE_VERSION));

        // The CLI emits the pretty form through the capped writer; it must
        // parse too.
        let pretty = serde_json::to_vec_pretty(&profile)
            .expect("a profile serializes in pretty form");
        let _parsed: Value = serde_json::from_slice(&pretty)
            .expect("the pretty profile is valid JSON");
    }
}

// ---------------------------------------------------------------------------
// Property 3 — determinism
// ---------------------------------------------------------------------------

proptest! {
    /// Same input, same limits, same mode → byte-identical profile. The
    /// eval's headline strength, as a property: a consumer may cache and diff
    /// profiles, which is only true if the output is a function of the input.
    #[test]
    fn profiling_is_deterministic(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
        is_jsonl in any::<bool>(),
        mode in 0..3usize,
    ) {
        let format = if is_jsonl { "jsonl" } else { "json" };
        let mode = ["profile", "variants", "erased"][mode];
        let first = profile_json(&input[..], format, limits.clone(), mode);
        let second = profile_json(&input[..], format, limits, mode);
        // Determinism covers both outcomes: identical profiles, or the same
        // error for the same malformed input. Divergent outcomes would be a
        // broken promise either way.
        match (first, second) {
            (Ok(first), Ok(second)) => prop_assert_eq!(
                serde_json::to_string(&first).expect("serializes"),
                serde_json::to_string(&second).expect("serializes"),
                "same input must produce byte-identical profiles"
            ),
            (Err(first_err), Err(second_err)) => prop_assert_eq!(
                first_err.to_string(),
                second_err.to_string(),
                "the same malformed input must produce the same error"
            ),
            (Ok(_), Err(_)) | (Err(_), Ok(_)) => {
                prop_assert!(false, "deterministic input produced divergent outcomes")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Property 4 — cap accounting: nothing is dropped silently
// ---------------------------------------------------------------------------

proptest! {
    /// `truncation.structural_complete` is exactly the four-counter check,
    /// the record counts are ordered, every path's presence is bounded by the
    /// records processed, and no path keeps more variants than the cap allows.
    #[test]
    fn structural_complete_matches_the_structural_counters(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
        is_jsonl in any::<bool>(),
    ) {
        let format = if is_jsonl { "jsonl" } else { "json" };
        let outcome = profile_json(&input[..], format, limits.clone(), "profile");
        // A malformed document yields no profile; the invariants below are
        // about profiles that exist (the exit-2 path is pinned elsewhere).
        let Ok(profile) = outcome else { return Ok(()) };
        let t = &profile.truncation;

        prop_assert_eq!(
            t.structural_complete,
            t.paths == 0 && t.depth == 0 && t.variants == 0 && t.records == 0,
            "structural_complete must be exactly the four-counter check"
        );
        prop_assert!(
            profile.records_processed <= profile.records_seen,
            "more records processed than seen"
        );
        for path in profile.paths.values() {
            prop_assert!(
                path.presence <= profile.records_processed.max(1),
                "path presence {} exceeds records processed {}",
                path.presence,
                profile.records_processed
            );
            prop_assert!(
                path.variants.len() <= limits.max_variants,
                "path keeps more variants than the cap allows"
            );
        }
    }

    /// The accounting identity — "nothing is dropped silently" as an equation.
    ///
    /// Every line the reader saw is exactly one of: too long for
    /// `--max-record-bytes` (a diagnostic), blank (skipped by design), over
    /// the `--max-records` budget (counted in `truncation.records`), a parse
    /// failure (a diagnostic), or processed. Diagnostics dropped at
    /// `--max-diagnostics` are counted, not lost — so the identity holds even
    /// when the list itself is short or empty.
    ///
    /// The buckets are computed from the mirrored line split and the same
    /// lossy-decode the profiler uses, so the equation measures the
    /// implementation rather than the generator's intent.
    #[test]
    fn every_jsonl_line_is_accounted_for(
        input in jsonl_stream(),
        limits in limits_strategy(),
    ) {
        let profile = profile_json(&input[..], "jsonl", limits.clone(), "profile")
            .expect("profiling succeeds");

        let lines = split_lines(&input);
        prop_assert_eq!(
            profile.records_seen,
            lines.len(),
            "records_seen must count every line the reader saw"
        );

        let mut blank = 0usize;
        let mut too_long = 0usize;
        for line in &lines {
            let content = String::from_utf8_lossy(line);
            // profile_json checks the record budget BEFORE the blank check;
            // the mirror must apply the same order.
            if content.len() > limits.max_record_bytes {
                too_long += 1;
            } else if content.trim().is_empty() {
                blank += 1;
            }
        }

        prop_assert_eq!(
            profile.records_seen,
            profile.records_processed
                + profile.truncation.records
                + profile.diagnostics.len()
                + profile.truncation.diagnostics
                + blank,
            "every line must be accounted for: processed {}, budget-skipped {}, \
             diagnostics {} (+{} dropped), blank {}",
            profile.records_processed,
            profile.truncation.records,
            profile.diagnostics.len(),
            profile.truncation.diagnostics,
            blank
        );
        // Too-long lines are diagnostics by construction; the bucket must not
        // exceed what the profiler reported.
        prop_assert!(
            too_long <= profile.diagnostics.len() + profile.truncation.diagnostics,
            "more too-long lines than diagnostics reported"
        );
    }
}

// ---------------------------------------------------------------------------
// Property 5 — exit codes tell the truth (CLI)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// The exit-code ladder on record streams, as a biconditional against the
    /// profile's own account of itself — including the 3-over-4 precedence and
    /// the dropped-diagnostics retention edge at `--max-diagnostics 0`.
    #[test]
    fn exit_codes_tell_the_truth_on_record_streams(
        input in prop_oneof![
            4 => arbitrary_input_bytes(),
            6 => jsonl_stream(),
        ],
        limits in limits_strategy(),
    ) {
        let mut args = vec!["--format".to_owned(), "jsonl".to_owned()];
        args.extend(limit_args(&limits));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let run = run_with_input_file(&refs, &input);
        assert_exit_contract(&run)?;
    }

    /// The same ladder on documents, where the exit-2 branch lives: a
    /// malformed document emits no profile at all.
    #[test]
    fn exit_codes_tell_the_truth_on_documents(
        input in document_input(),
        limits in limits_strategy(),
    ) {
        let mut args = vec!["--format".to_owned(), "json".to_owned()];
        args.extend(limit_args(&limits));
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let run = run_with_input_file(&refs, &input);
        assert_exit_contract(&run)?;
    }

    /// Determinism end-to-end: two runs of the binary on the same input
    /// produce byte-identical stdout and the same exit code.
    #[test]
    fn cli_profiling_is_deterministic(input in jsonl_stream()) {
        let args = ["--format", "jsonl"];
        let first = run_with_input_file(&args, &input);
        let second = run_with_input_file(&args, &input);
        prop_assert_eq!(first.code, second.code);
        prop_assert_eq!(first.stdout, second.stdout, "byte-identical output");
    }
}

// ---------------------------------------------------------------------------
// Property 6 — example bounds and the mode ladder
// ---------------------------------------------------------------------------

proptest! {
    /// Stored examples respect every bound the docs claim: encoded within
    /// `max_example_bytes`, at most `max_examples` per variant, string values
    /// ≤ 129 chars, containers ≤ 16 entries, nesting ≤ 8 levels.
    #[test]
    fn stored_examples_respect_every_bound(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
    ) {
        let profile = profile_json(&input[..], "jsonl", limits.clone(), "profile")
            .expect("profiling succeeds");
        for path in profile.paths.values() {
            prop_assert!(
                path.variants.len() <= limits.max_variants,
                "variants exceed the cap"
            );
            for variant in path.variants.values() {
                prop_assert!(
                    variant.examples.len() <= limits.max_examples,
                    "examples exceed the cap"
                );
                for example in &variant.examples {
                    prop_assert!(
                        example.len() <= limits.max_example_bytes,
                        "stored example exceeds max_example_bytes: {} > {}",
                        example.len(),
                        limits.max_example_bytes
                    );
                    let parsed: Value = serde_json::from_str(example)
                        .expect("a stored example is a JSON sample");
                    check_sample_bounds(&parsed, 0)?;
                }
            }
        }
    }

    /// The mode ladder is a real ladder: `variants` and `erased` carry no
    /// payload (no examples, no value counts; `erased` no variants at all),
    /// while the census itself — the path keys and their structural fields,
    /// and the whole `truncation` block — is identical across modes.
    #[test]
    fn mode_ladder_drops_payload_but_keeps_the_census(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
    ) {
        let full = profile_json(&input[..], "jsonl", limits.clone(), "profile")
            .expect("profiling succeeds");
        let variants = profile_json(&input[..], "jsonl", limits.clone(), "variants")
            .expect("profiling succeeds");
        let erased = profile_json(&input[..], "jsonl", limits, "erased")
            .expect("profiling succeeds");

        prop_assert_eq!(
            full.paths.keys().collect::<Vec<_>>(),
            variants.paths.keys().collect::<Vec<_>>(),
            "the census is mode-independent"
        );
        prop_assert_eq!(
            full.paths.keys().collect::<Vec<_>>(),
            erased.paths.keys().collect::<Vec<_>>(),
            "the census is mode-independent"
        );
        prop_assert_eq!(
            truncation_json(&full.truncation),
            truncation_json(&variants.truncation),
            "truncation is mode-independent"
        );
        prop_assert_eq!(
            truncation_json(&full.truncation),
            truncation_json(&erased.truncation),
            "truncation is mode-independent"
        );

        for (key, full_path) in &full.paths {
            let variants_path = &variants.paths[key];
            let erased_path = &erased.paths[key];
            for (label, projected) in
                [("variants", variants_path), ("erased", erased_path)]
            {
                prop_assert_eq!(
                    full_path.kind.as_str(),
                    projected.kind.as_str(),
                    "{}: kind",
                    label
                );
                prop_assert_eq!(
                    &full_path.observed_types,
                    &projected.observed_types,
                    "{}: observed_types",
                    label
                );
                prop_assert_eq!(full_path.presence, projected.presence, "{}: presence", label);
                prop_assert_eq!(full_path.nullable, projected.nullable, "{}: nullable", label);
                prop_assert_eq!(full_path.optional, projected.optional, "{}: optional", label);
            }
            prop_assert_eq!(variants_path.exact_distinct_values, 0, "variants counts no values");
            prop_assert_eq!(erased_path.exact_distinct_values, 0, "erased counts no values");
            for variant in variants_path.variants.values() {
                prop_assert!(variant.examples.is_empty(), "variants mode stores no examples");
            }
            prop_assert!(erased_path.variants.is_empty(), "erased mode stores no variants");
        }
    }
}

// ---------------------------------------------------------------------------
// Property 7 — round-trip: the self-profiling / discovery path
// ---------------------------------------------------------------------------

proptest! {
    /// Profile serialization is a fixed point: serialize → deserialize →
    /// serialize reproduces the bytes exactly.
    #[test]
    fn profile_serialization_is_a_fixed_point(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
    ) {
        let profile = profile_json(&input[..], "jsonl", limits, "profile")
            .expect("profiling succeeds");
        let rendered = serde_json::to_string(&profile).expect("serializes");
        let back: Profile = serde_json::from_str(&rendered)
            .expect("deserializes");
        prop_assert_eq!(
            serde_json::to_string(&back).expect("serializes"),
            rendered,
            "serialize → deserialize → serialize must be stable"
        );
    }

    /// Profiling a profile yields a valid profile — the discovery protocol's
    /// first step (`shapeprint profile.json`), as a property: the result
    /// carries the v1 version, has paths (a profile document always has
    /// some), and is itself deterministic.
    #[test]
    fn profiling_a_profile_yields_a_valid_profile(
        input in arbitrary_input_bytes(),
        limits in limits_strategy(),
    ) {
        let first = profile_json(&input[..], "jsonl", limits, "profile")
            .expect("profiling succeeds");
        let rendered = serde_json::to_string(&first).expect("serializes");

        let second = profile_json(rendered.as_bytes(), "json", Limits::default(), "profile")
            .expect("profiling a profile succeeds");
        prop_assert_eq!(second.profile_version.as_str(), PROFILE_VERSION);
        prop_assert!(
            !second.paths.is_empty(),
            "a profile document always carries paths"
        );

        let third = profile_json(rendered.as_bytes(), "json", Limits::default(), "profile")
            .expect("profiling a profile succeeds");
        prop_assert_eq!(
            serde_json::to_string(&second).expect("serializes"),
            serde_json::to_string(&third).expect("serializes"),
            "profiling a profile is deterministic"
        );
    }
}

// ---------------------------------------------------------------------------
// Property 8 — a leading BOM is a transport artifact, not payload
// ---------------------------------------------------------------------------

proptest! {
    /// Prepending the UTF-8 BOM to any input must yield exactly the profile
    /// of the input without it, in both formats: the BOM is stripped once, at
    /// the head of the stream, and never again. Arbitrary bytes cover the
    /// refuted-BOM paths too — a stream that merely starts with `EF` or
    /// `EF BB` must be replayed to the parser untouched — so the equation
    /// holds for every input shape, not just well-formed ones.
    ///
    /// The filter is load-bearing, not a convenience: stripping is exactly
    /// once, so an input that ALREADY starts with a BOM would have its own
    /// head BOM stripped by the plain call but not by the prepend call (the
    /// prepended BOM is the one removed). Double-BOM input is therefore
    /// deliberately outside the equation — a second BOM is data, and this
    /// tool reports what it does not strip rather than stripping twice.
    #[test]
    fn leading_bom_is_transparent(
        input in arbitrary_input_bytes()
            .prop_filter("input must not already start with a BOM", |bytes| {
                !bytes.starts_with(&[0xEF, 0xBB, 0xBF])
            }),
        is_jsonl in any::<bool>(),
    ) {
        let format = if is_jsonl { "jsonl" } else { "json" };
        let mut with_bom = vec![0xEF, 0xBB, 0xBF];
        with_bom.extend_from_slice(&input);

        let plain = profile_json(&input[..], format, Limits::default(), "profile");
        let bommed = profile_json(&with_bom[..], format, Limits::default(), "profile");
        // Both outcomes must agree, profiles or errors alike (as in
        // `profiling_is_deterministic`): a BOM changes the bytes' framing,
        // never the parse result.
        match (plain, bommed) {
            (Ok(plain), Ok(bommed)) => prop_assert_eq!(
                serde_json::to_string(&plain).expect("serializes"),
                serde_json::to_string(&bommed).expect("serializes"),
                "a leading BOM must not change the profile"
            ),
            (Err(plain_err), Err(bommed_err)) => prop_assert_eq!(
                plain_err.to_string(),
                bommed_err.to_string(),
                "a leading BOM must not change the parse outcome"
            ),
            (Ok(_), Err(_)) | (Err(_), Ok(_)) => {
                prop_assert!(false, "a leading BOM changed the parse outcome")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The discovery path, end to end (example-based; the properties above cover
// the library leg, this pins the CLI leg the docs point agents at)
// ---------------------------------------------------------------------------

/// `shapeprint profile.json` — the discovery protocol's first step — must
/// work on a real profile: exit 0, a parseable profile out, paths in.
#[test]
fn profiling_a_profile_works_end_to_end() {
    let input = b"{\"id\":\"abc\",\"tags\":[\"a\",\"b\"],\"score\":1.5}\n";
    let first = profile_json(&input[..], "jsonl", Limits::default(), "profile")
        .expect("profiling succeeds");
    let rendered = serde_json::to_vec_pretty(&first).expect("serializes");

    let dir = tempfile::tempdir().expect("tempdir");
    let profile_path = dir.path().join("profile.json");
    std::fs::write(&profile_path, &rendered).expect("write profile");

    let run = run_with_input_file(&["--format", "json"], &rendered);
    assert_eq!(
        run.code,
        0,
        "profiling a profile must exit 0; stderr={}",
        String::from_utf8_lossy(&run.stderr)
    );
    let second: Profile =
        serde_json::from_slice(&run.stdout).expect("the output is a parseable profile");
    assert_eq!(second.profile_version, PROFILE_VERSION);
    assert!(!second.paths.is_empty(), "the self-profile carries paths");
    // And the file-argument form the docs show (`shapeprint profile.json`).
    let via_file = Command::new(binary())
        .arg(&profile_path)
        .output()
        .expect("run shapeprint on a file");
    assert!(via_file.status.success(), "file-arg self-profiling exits 0");
    let _parsed: Value =
        serde_json::from_slice(&via_file.stdout).expect("file-arg self-profiling emits valid JSON");
}
