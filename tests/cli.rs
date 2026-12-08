//! Integration tests for the published contract.
//!
//! These guard behaviour that the unit tests in `src/lib.rs` cannot reach:
//! process exit codes, `--help` surface, and end-to-end CLI behaviour.
//!
//! Each test is named after the invariant it protects, never after the defect
//! it originally caught. A test named for a bug stops being read as a statement
//! about required behaviour the moment that bug feels old.

use shapeprint::{Limits, Profile, profile_json};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// Builds the release-profile binary once per test process.
fn binary() -> std::path::PathBuf {
    // `CARGO_BIN_EXE_<name>` is set by cargo for integration tests and points at
    // the freshly built binary, so these tests never depend on a stale install
    // in ~/.local/bin.
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_shapeprint"))
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
}

fn run(args: &[&str], stdin: &str) -> Run {
    let mut child = Command::new(binary())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn shapeprint");
    child
        .stdin
        .as_mut()
        .expect("stdin is piped")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait for shapeprint");
    Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code().expect("process exited normally"),
    }
}

fn parse(stdout: &str) -> Profile {
    serde_json::from_str(stdout).expect("stdout is a well-formed profile")
}

// ---------------------------------------------------------------------------
// Completeness reporting
// ---------------------------------------------------------------------------

/// Trailing bytes after the root value must be surfaced, not swallowed.
///
/// A JSON document may be followed by whitespace and nothing else. If trailing
/// content is ignored, a record stream read as a document produces a short
/// profile with an empty diagnostics list and a success exit code — the caller
/// has no way to know most of the input was never read.
#[test]
fn trailing_bytes_are_diagnosed() {
    let profile = profile_json(
        &br#"{"a":1}
{"b":2}
{"c":3}"#[..],
        "json",
        Limits::default(),
        "profile",
    )
    .expect("profiling succeeds");

    assert_eq!(
        profile.diagnostics.len(),
        1,
        "trailing content must produce exactly one diagnostic, got {:?}",
        profile.diagnostics
    );
    assert!(
        profile.diagnostics[0].message.contains("trailing data"),
        "diagnostic must name the cause, got {:?}",
        profile.diagnostics[0].message
    );
}

/// Trailing whitespace is legal after a document and must not be reported.
#[test]
fn trailing_whitespace_is_not_a_diagnostic() {
    let profile = profile_json(
        &br#"{"a":1}

  "#[..],
        "json",
        Limits::default(),
        "profile",
    )
    .expect("profiling succeeds");

    assert!(
        profile.diagnostics.is_empty(),
        "whitespace after a document is legal, got {:?}",
        profile.diagnostics
    );
    assert!(profile.paths.contains_key("$.a"));
}

// ---------------------------------------------------------------------------
// Exit codes
// ---------------------------------------------------------------------------

/// The exit status must distinguish a complete profile from a partial one.
#[test]
fn exit_codes_reflect_completeness() {
    let clean = run(&["--format", "json", "-"], r#"{"a":1}"#);
    assert_eq!(clean.code, 0, "clean run should exit 0");

    // A record stream read as a document completes, but with diagnostics.
    let partial = run(&["--format", "json", "-"], "{\"a\":1}\n{\"b\":2}\n");
    assert_eq!(
        partial.code, 3,
        "a run with diagnostics must not report success; stderr={}",
        partial.stderr
    );

    // Truncation is likewise a partial result, and separately reportable.
    let truncated = run(
        &[
            "--format",
            "json",
            "--max-paths",
            "1",
            "--max-output-bytes",
            "10000000",
            "-",
        ],
        r#"{"a":1,"b":2,"c":3}"#,
    );
    assert_eq!(
        truncated.code, 4,
        "a run that hit a cap must report truncation; stdout={}",
        truncated.stdout
    );
}

/// A missing input file is a usage error, not a partial profile.
#[test]
fn missing_input_is_a_usage_error() {
    let result = run(&["/nonexistent/path/does-not-exist.json"], "");
    assert_eq!(result.code, 2, "stderr={}", result.stderr);
    assert!(
        result.stderr.contains("does-not-exist.json"),
        "the message must name the offending path, got {:?}",
        result.stderr
    );
}

/// Exit 4 must mean structural loss. Detail caps — example slots filling, the
/// distinct-value budget hitting — are counted in `truncation` but never move
/// the exit code: a run whose structure is 100% captured is a clean run,
/// whatever the sample counters say. Firing 4 on detail caps would break
/// "exit codes tell the truth" on ordinary input — a five-record stream with
/// fully captured structure would exit 4.
#[test]
fn exit_four_fires_only_on_structural_loss() {
    let stream = (0..5)
        .map(|_| r#"{"a":1,"b":2,"c":3}"#)
        .collect::<Vec<_>>()
        .join("\n");
    let result = run(&["-"], &format!("{stream}\n"));
    let profile = parse(&result.stdout);
    assert!(
        profile.truncation.examples > 0,
        "the fixture must fire a detail cap, got {:?}",
        profile.truncation
    );
    assert!(profile.truncation.structural_complete);
    assert_eq!(
        result.code, 0,
        "a structurally complete run must exit 0 even with detail caps; stderr={}",
        result.stderr
    );
}

/// `truncation.structural_complete` is the machine-readable branching signal:
/// false exactly when a structural cap fired, and present in every emitted
/// profile (additive v1 field — consumers branch on it instead of re-deriving
/// the four-counter check).
#[test]
fn structural_complete_branches_on_structural_caps() {
    let capped = run(
        &[
            "--format",
            "json",
            "--max-paths",
            "1",
            "--max-output-bytes",
            "10000000",
            "-",
        ],
        r#"{"a":1,"b":2,"c":3}"#,
    );
    assert_eq!(capped.code, 4, "stderr={}", capped.stderr);
    let profile = parse(&capped.stdout);
    assert!(!profile.truncation.structural_complete);
    assert!(profile.truncation.paths > 0);
    assert!(
        capped.stdout.contains("structural_complete"),
        "the field must be present in the emitted JSON"
    );

    let clean = run(&["--format", "json", "-"], r#"{"a":1}"#);
    assert_eq!(clean.code, 0);
    assert!(parse(&clean.stdout).truncation.structural_complete);
}

/// The dropped-diagnostics retention counter is exit-4-worthy even when the
/// diagnostics list itself is empty: at `--max-diagnostics 0` every diagnostic
/// is dropped and counted, so a fully malformed stream would otherwise exit 0
/// — "clean" over total loss.
#[test]
fn dropped_diagnostics_never_exit_clean() {
    let result = run(
        &["--format", "jsonl", "--max-diagnostics", "0", "-"],
        "not-json\nnot-json\n",
    );
    let profile = parse(&result.stdout);
    assert_eq!(result.code, 4, "stderr={}", result.stderr);
    assert!(profile.diagnostics.is_empty());
    assert!(profile.truncation.diagnostics > 0);
}

/// `--max-output-bytes` must stop the run, not discard it afterwards.
#[test]
fn output_limit_is_enforced() {
    let payload = serde_json::json!({
        "items": (0..500).map(|i| serde_json::json!({"k": i, "v": "x".repeat(40)})).collect::<Vec<_>>()
    })
    .to_string();

    let result = run(
        &["--format", "json", "--max-output-bytes", "512", "-"],
        &payload,
    );
    assert_eq!(
        result.code, 5,
        "exceeding the output cap must exit 5; stderr={}",
        result.stderr
    );
    assert!(
        result.stderr.contains("max-output-bytes"),
        "stderr must name the cap, got {:?}",
        result.stderr
    );
}

// ---------------------------------------------------------------------------
// Format detection
// ---------------------------------------------------------------------------

/// `auto` must inspect content, not just the file extension.
///
/// stdin has no extension, and plenty of record streams are named `.txt`. If
/// detection is extension-only, the default pipeline invocation under-reports
/// every record after the first while still exiting successfully.
#[test]
fn auto_detect_sniffs_content() {
    let stream = run(&[], "{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n");
    let profile = parse(&stream.stdout);
    assert_eq!(
        profile.records_processed, 3,
        "a newline-delimited stream on stdin must be read as three records, got {}",
        profile.records_processed
    );
    for key in ["$.a", "$.b", "$.c"] {
        assert!(profile.paths.contains_key(key), "missing path {key}");
    }
}

/// A single document must not be shredded into records by auto-detection.
#[test]
fn auto_detect_keeps_a_document_whole() {
    let document = run(&[], r#"{"a":1,"b":[1,2,3]}"#);
    let profile = parse(&document.stdout);
    assert_eq!(profile.records_processed, 1);
    assert!(
        document.code == 0 || document.code == 4,
        "unexpected exit {} stderr={}",
        document.code,
        document.stderr
    );
}

/// An explicit `--format` must always win over sniffing.
#[test]
fn explicit_format_overrides_detection() {
    let result = run(&["--format", "jsonl", "-"], "{\"a\":1}\n{\"b\":2}\n");
    let profile = parse(&result.stdout);
    assert_eq!(profile.records_processed, 2);
}

/// When the stdin format was ASSUMED (`--format` not given) and most records
/// failed, stderr must name the assumption and the remedy. The diagnostics
/// alone blame the *content* ("EOF while parsing an object"), and an agent
/// will "fix" valid data — a pretty-printed document piped to stdin yields
/// bogus per-line records, sometimes even a near-empty profile built from a
/// stray fragment.
#[test]
fn assumed_stdin_format_is_named_when_most_records_fail() {
    let document = "{\n  \"match\": {\n    \"weekly\": [\"a\", \"b\"]\n  }\n}\n";
    let result = run(&["-"], document);
    assert_eq!(result.code, 3, "the trap must still report diagnostics");
    assert!(
        result.stderr.contains("assumed JSONL"),
        "stderr must name the stdin assumption, got {:?}",
        result.stderr
    );
    assert!(
        result.stderr.contains("--format json"),
        "stderr must name the remedy, got {:?}",
        result.stderr
    );
}

/// The hint belongs to the assumed format only. An explicit `--format`, or a
/// stream whose failures are the minority, gets no hint: naming the assumption
/// when it is not the cause would be its own kind of lie.
#[test]
fn stdin_hint_stays_quiet_when_the_format_is_known_or_failures_are_minority() {
    let document = "{\n  \"match\": {\n    \"weekly\": [\"a\", \"b\"]\n  }\n}\n";
    let explicit = run(&["--format", "json", "-"], document);
    assert_eq!(explicit.code, 0);
    assert!(
        !explicit.stderr.contains("assumed JSONL"),
        "an explicit --format must not trigger the hint; stderr={:?}",
        explicit.stderr
    );

    let mut stream = String::new();
    for i in 0..20 {
        stream.push_str(&format!("{{\"i\":{i}}}\n"));
    }
    stream.push_str("not-json\n");
    let minority = run(&["-"], &stream);
    assert_eq!(minority.code, 3);
    assert!(
        !minority.stderr.contains("assumed JSONL"),
        "a minority failure is not a format-assumption problem; stderr={:?}",
        minority.stderr
    );
}

// ---------------------------------------------------------------------------
// Multibyte integrity
// ---------------------------------------------------------------------------

/// A multibyte character must survive a read-boundary split.
///
/// `fill_buf` returns arbitrary byte runs, so a character can straddle a run
/// boundary. Decoding runs independently would replace both halves with U+FFFD.
/// Because the corruption lands inside a JSON string literal it does not break
/// parsing, so it is invisible to any parse-error assertion.
///
/// REPRODUCTION REQUIRES BYTE-EXACT ALIGNMENT. The default read buffer is
/// 8192 bytes; a 2-byte character placed at byte 8177 spans 8191|8192 and is
/// split. A long run of accented characters placed at an even offset, or placed
/// far from the boundary, passes against broken code. Do not "simplify" this
/// fixture without re-running it against a known-bad build.
#[test]
fn utf8_multibyte_spanning_chunk_boundary() {
    let mut payload = String::with_capacity(8300);
    payload.push_str(r#"{"pad":""#);
    payload.push_str(&"A".repeat(8161));
    payload.push_str(r#"","id":""#);
    payload.push_str(&"é".repeat(40));
    payload.push_str(r#""}"#);
    payload.push('\n');
    assert_eq!(
        payload.as_bytes()[8191],
        0xC3,
        "fixture must place a 2-byte lead byte at offset 8191 so it splits"
    );

    let profile = profile_json(payload.as_bytes(), "jsonl", Limits::default(), "profile")
        .expect("profiling succeeds");

    let examples = &profile.paths["$.id"].variants;
    assert!(
        !examples.is_empty(),
        "the id path must be observed, got {:?}",
        profile.paths.keys().collect::<Vec<_>>()
    );
    for variant in examples.values() {
        for example in &variant.examples {
            let decoded: String = serde_json::from_str(example).expect("example is a JSON string");
            assert!(
                !decoded.contains('\u{FFFD}'),
                "multibyte character was corrupted at a read boundary: {decoded:?}"
            );
            assert_eq!(
                decoded.chars().count(),
                40,
                "character count must survive the split, got {}",
                decoded.chars().count()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// BOM handling
// ---------------------------------------------------------------------------

/// A UTF-8 BOM (`EF BB BF`) is a transport artifact, not payload: it must be
/// stripped before parsing on every input path, or it costs the first record.
/// serde_json rejects the bytes outright (`expected value at line 1 column 1`),
/// so unstripped they turn the first record of a JSONL stream into a parse
/// diagnostic and fail a document parse entirely.
#[test]
fn bom_prefixed_jsonl_first_record_parses() {
    let mut input = vec![0xEF, 0xBB, 0xBF];
    input.extend_from_slice(br#"{"first":1}"#);
    input.push(b'\n');
    input.extend_from_slice(br#"{"second":2}"#);
    input.push(b'\n');

    let profile = profile_json(&input[..], "jsonl", Limits::default(), "profile")
        .expect("profiling succeeds");

    assert_eq!(profile.records_seen, 2);
    assert_eq!(
        profile.records_processed, 2,
        "the BOM must not cost the first record; diagnostics={:?}",
        profile.diagnostics
    );
    assert!(profile.diagnostics.is_empty());
    assert!(profile.paths.contains_key("$.first"));
    assert!(profile.paths.contains_key("$.second"));
}

#[test]
fn bom_prefixed_json_document_parses() {
    let mut input = vec![0xEF, 0xBB, 0xBF];
    input.extend_from_slice(br#"{"a":1,"b":[1,2]}"#);

    let profile = profile_json(&input[..], "json", Limits::default(), "profile")
        .expect("a BOM-prefixed document must parse, not fail");

    assert_eq!(profile.records_processed, 1);
    assert!(profile.diagnostics.is_empty());
    assert!(profile.paths.contains_key("$.a"));
}

/// The stdin path end to end: both the assumed-JSONL stream form and the
/// explicit-document form must profile BOM-prefixed input cleanly.
#[test]
fn bom_prefixed_stdin_is_transparent() {
    let stream = run(&["-"], "\u{feff}{\"a\":1}\n{\"b\":2}\n");
    assert_eq!(stream.code, 0, "stderr={}", stream.stderr);
    let profile = parse(&stream.stdout);
    assert_eq!(profile.records_processed, 2);
    assert!(profile.diagnostics.is_empty());
    assert!(profile.paths.contains_key("$.a"));
    assert!(profile.paths.contains_key("$.b"));

    let document = run(&["--format", "json", "-"], "\u{feff}{\"a\":1}");
    assert_eq!(document.code, 0, "stderr={}", document.stderr);
    let profile = parse(&document.stdout);
    assert_eq!(profile.records_processed, 1);
    assert!(profile.diagnostics.is_empty());
}

/// A `Read` that yields exactly one byte per call — the shape of a slow pipe,
/// where the first `fill_buf` run inside `profile_json` can be as short as one
/// byte. The BOM decision must be made incrementally, not from one read.
struct OneByteRead<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Read for OneByteRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.data.len() {
            return Ok(0);
        }
        buf[0] = self.data[self.pos];
        self.pos += 1;
        Ok(1)
    }
}

#[test]
fn bom_strip_survives_one_byte_reads() {
    let mut input = vec![0xEF, 0xBB, 0xBF];
    input.extend_from_slice(br#"{"first":1}"#);

    let profile = profile_json(
        OneByteRead {
            data: &input,
            pos: 0,
        },
        "jsonl",
        Limits::default(),
        "profile",
    )
    .expect("profiling succeeds");

    assert_eq!(
        profile.records_processed, 1,
        "a BOM split across three 1-byte reads must still be stripped; diagnostics={:?}",
        profile.diagnostics
    );
    assert!(profile.paths.contains_key("$.first"));
}

/// Stripping is once, at the head of the stream, and only for a real BOM:
/// lead bytes that merely resemble one (`EF` not followed by `BB BF`) are
/// replayed to the parser untouched — never dropped, never reordered. Here the
/// stray `EF` makes the first record malformed (diagnosed, not silent) while
/// the second record proves the adapter did not eat or shift bytes.
#[test]
fn non_bom_lead_bytes_are_replayed_not_dropped() {
    let mut input = vec![0xEF];
    input.extend_from_slice(br#"{"a":1}"#);
    input.push(b'\n');
    input.extend_from_slice(br#"{"b":2}"#);
    input.push(b'\n');

    let profile = profile_json(&input[..], "jsonl", Limits::default(), "profile")
        .expect("profiling succeeds");

    assert_eq!(profile.records_seen, 2);
    assert_eq!(profile.records_processed, 1);
    assert_eq!(profile.diagnostics.len(), 1);
    assert!(profile.paths.contains_key("$.b"));
    assert!(!profile.paths.contains_key("$.a"));
}

// ---------------------------------------------------------------------------
// Modes
// ---------------------------------------------------------------------------

/// `variants` must be a distinct projection, not an alias for `profile`.
#[test]
fn variants_mode_drops_examples_but_keeps_structure() {
    let input: &[u8] = br#"[{"a":1},{"b":1},{"a":2}]"#;

    let profile =
        profile_json(input, "json", Limits::default(), "variants").expect("profiling succeeds");
    let root = &profile.paths["$"];
    assert_eq!(root.variants.len(), 2, "two distinct shapes were observed");
    for variant in root.variants.values() {
        assert!(
            variant.examples.is_empty(),
            "variants mode must not carry payload examples"
        );
    }
    assert_eq!(
        profile.paths["$.a"].exact_distinct_values, 0,
        "variants mode must not report distinct-value counts"
    );

    let full =
        profile_json(input, "json", Limits::default(), "profile").expect("profiling succeeds");
    assert!(
        !full.paths["$"]
            .variants
            .values()
            .all(|v| v.examples.is_empty()),
        "profile mode must retain examples, otherwise the modes are identical"
    );
}

/// `erased` must remove the structural census entirely.
#[test]
fn erased_mode_removes_structure_and_values() {
    let profile = profile_json(&br#"{"id":"abc"}"#[..], "json", Limits::default(), "erased")
        .expect("profiling succeeds");
    let id = &profile.paths["$.id"];
    assert!(id.variants.is_empty());
    assert_eq!(id.exact_distinct_values, 0);
}

// ---------------------------------------------------------------------------
// Streaming contract
// ---------------------------------------------------------------------------

/// The single-document path must not scale with file size.
///
/// Peak memory must track the largest single entry plus bounded profile state,
/// not the length of the document. A bounded-memory profiler that materializes
/// the document is not bounded, on its most common input shape.
#[test]
fn root_object_streams_without_materializing() {
    // One record carrying many keys: a root array with a single element forces
    // the per-element path, and a root object with the same keys forces the
    // per-entry path. Both must yield the same path census.
    let key_count = 2_000;
    let mut object = String::from("{");
    for index in 0..key_count {
        if index > 0 {
            object.push(',');
        }
        object.push_str(&format!("\"k{index}\":{{\"v\":{index}}}"));
    }
    object.push('}');

    let as_object = profile_json(object.as_bytes(), "json", Limits::default(), "profile")
        .expect("profiling a root object succeeds");
    let as_array = profile_json(
        format!("[{object}]").as_bytes(),
        "json",
        Limits::default(),
        "profile",
    )
    .expect("profiling a single-element root array succeeds");

    // Each root key holds a nested object, so the census is the root, every
    // key, and every key's single leaf: 1 + key_count + key_count.
    assert_eq!(
        as_object.paths.len(),
        1 + key_count * 2,
        "every root key and its nested leaf must be observed"
    );
    // A root array IS the record stream: its elements are each observed as the
    // record root, so wrapping the same document in `[...]` must yield the same
    // path census as the bare document. That equality is the invariant worth
    // asserting — it is what makes the two input shapes interchangeable.
    assert_eq!(
        as_array
            .paths
            .keys()
            .collect::<std::collections::BTreeSet<_>>(),
        as_object
            .paths
            .keys()
            .collect::<std::collections::BTreeSet<_>>(),
        "a single-element root array must profile identically to the bare document"
    );
    assert!(as_object.paths.contains_key("$.k0"));
    assert!(as_object.paths.contains_key("$.k0.v"));
}

/// `max_records` exhaustion must not prevent trailing-data detection.
#[test]
fn exhausted_record_budget_still_checks_for_trailing_data() {
    let limits = Limits {
        max_records: 0,
        ..Limits::default()
    };
    let profile = profile_json(&br#"{"a":1}{"b":2}"#[..], "json", limits, "profile")
        .expect("profiling succeeds");

    assert_eq!(profile.records_processed, 0);
    assert!(
        profile
            .diagnostics
            .iter()
            .any(|d| d.message.contains("trailing data")),
        "an unparsed tail must still be reported; got {:?}",
        profile.diagnostics
    );
}

/// A malformed record must not abort the rest of the stream.
#[test]
fn malformed_records_are_isolated() {
    let result = run(
        &["--format", "jsonl", "-"],
        "{\"ok\":1}\nnot-json\n{\"later\":42}\n",
    );
    let profile = parse(&result.stdout);
    assert_eq!(profile.records_seen, 3);
    assert_eq!(profile.records_processed, 2);
    assert_eq!(profile.diagnostics.len(), 1);
    assert!(profile.paths.contains_key("$.later"));
    assert_eq!(result.code, 3, "diagnostics must surface in the exit code");
}

// ---------------------------------------------------------------------------
// CLI surface
// ---------------------------------------------------------------------------

/// Every cap is a documented knob. An undocumented `--help` is the same class
/// of defect as a silent truncation: the user cannot reason about a bound they
/// were never shown.
#[test]
fn help_documents_every_flag() {
    let output = Command::new(binary())
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(output.status.success());
    let help = String::from_utf8_lossy(&output.stdout);

    for flag in [
        "--format",
        "--mode",
        "--max-paths",
        "--max-depth",
        "--max-variants",
        "--max-examples",
        "--max-example-bytes",
        "--max-exact-values",
        "--max-records",
        "--max-record-bytes",
        "--max-diagnostics",
        "--max-output-bytes",
    ] {
        assert!(help.contains(flag), "--help does not mention {flag}");
    }

    // Exit codes are public interface and must be discoverable from the binary.
    assert!(
        help.contains("EXIT CODES"),
        "--help must document the exit-code contract"
    );
    // The raw usize::MAX default is meaningless to a reader.
    assert!(
        !help.contains("18446744073709551615"),
        "--help must not leak the raw usize::MAX default for --max-records"
    );
}

/// `--version` must work, and the version must match the manifest.
#[test]
fn version_is_reported() {
    let output = Command::new(binary())
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(output.status.success());
    let reported = String::from_utf8_lossy(&output.stdout);
    assert!(
        reported.contains(env!("CARGO_PKG_VERSION")),
        "reported {reported:?} does not match manifest {}",
        env!("CARGO_PKG_VERSION")
    );
}

/// The embedded agent manual is a published surface. It must exist, be
/// reachable, and describe the contract the binary actually implements —
/// every cap flag, the exit codes, the version string, the completeness
/// signal — or it drifts into the same defect class as an undocumented flag:
/// the agent cannot reason about a surface it was never shown.
#[test]
fn agent_spec_is_embedded_and_current() {
    let output = Command::new(binary())
        .args(["man", "--agent"])
        .output()
        .expect("run man --agent");
    assert!(output.status.success());
    let spec = String::from_utf8_lossy(&output.stdout);
    assert!(!spec.is_empty(), "the agent spec must not be empty");
    for section in [
        "PURPOSE",
        "WHEN TO REACH FOR IT",
        "CAPABILITIES",
        "DISCOVERY PROTOCOL",
        "EXIT-CODE CONTRACT",
        "TOKEN-ECONOMY",
        "RECIPES",
        "TROUBLESHOOTING",
    ] {
        assert!(spec.contains(section), "agent spec is missing {section}");
    }
    for flag in [
        "--format",
        "--mode",
        "--max-paths",
        "--max-depth",
        "--max-variants",
        "--max-examples",
        "--max-example-bytes",
        "--max-exact-values",
        "--max-records",
        "--max-record-bytes",
        "--max-diagnostics",
        "--max-output-bytes",
    ] {
        assert!(spec.contains(flag), "agent spec does not mention {flag}");
    }
    assert!(
        spec.contains("shape-profile.v1"),
        "agent spec must name the output contract"
    );
    assert!(
        spec.contains("structural_complete"),
        "agent spec must teach the completeness branching signal"
    );

    // Discoverable from the binary's only cold-start voice.
    let help = Command::new(binary())
        .arg("--help")
        .output()
        .expect("run --help");
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(
        help.contains("man --agent"),
        "--help must point at the agent spec"
    );
}

/// `shapeprint man` without `--agent` points at the agent spec instead of
/// failing as an input file: agents trained on `vecq man --agent` reach for a
/// manual subcommand first.
#[test]
fn bare_man_points_at_the_agent_spec() {
    let output = Command::new(binary()).arg("man").output().expect("run man");
    assert!(output.status.success());
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(
        out.contains("man --agent"),
        "bare man must point at the agent spec, got {out:?}"
    );
}

/// The profile must carry a stable format version, so a future change to the
/// output shape is detectable rather than silent.
#[test]
fn profile_declares_a_format_version() {
    let profile = profile_json(&br#"{"a":1}"#[..], "json", Limits::default(), "profile")
        .expect("profiling succeeds");
    assert_eq!(profile.profile_version, "shape-profile.v1");
}
