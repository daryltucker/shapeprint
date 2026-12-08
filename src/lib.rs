use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Read};
use thiserror::Error;

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_paths: usize,
    pub max_depth: usize,
    pub max_variants: usize,
    pub max_examples: usize,
    pub max_example_bytes: usize,
    pub max_exact_values: usize,
    pub max_records: usize,
    pub max_record_bytes: usize,
    pub max_diagnostics: usize,
    pub max_output_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_paths: 10_000,
            max_depth: 64,
            max_variants: 32,
            max_examples: 3,
            max_example_bytes: 512,
            max_exact_values: 256,
            max_records: usize::MAX,
            max_record_bytes: 16 * 1024 * 1024,
            max_diagnostics: 256,
            max_output_bytes: 1_000_000,
        }
    }
}
#[derive(Debug, Error)]
pub enum ShapeError {
    #[error("input error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
}
/// Version of the profile document shape emitted by this crate.
///
/// Bumped only for a breaking change to the output structure. Consumers should
/// compare `Profile::profile_version` against this value and refuse to parse a
/// version they were not built for, rather than assuming a newer shape is
/// compatible.
pub const PROFILE_VERSION: &str = "shape-profile.v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    /// Version of this output shape. Compare against [`PROFILE_VERSION`].
    pub profile_version: String,
    pub mode: String,
    pub source_kind: String,
    pub records_seen: usize,
    pub records_processed: usize,
    pub paths: BTreeMap<String, PathProfile>,
    pub limits: LimitsOutput,
    pub truncation: Truncation,
    pub diagnostics: Vec<Diagnostic>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LimitsOutput {
    pub max_paths: usize,
    pub max_depth: usize,
    pub max_variants: usize,
    pub max_examples: usize,
    pub max_example_bytes: usize,
    pub max_exact_values: usize,
    pub max_records: usize,
    pub max_record_bytes: usize,
    pub max_diagnostics: usize,
    pub max_output_bytes: usize,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Truncation {
    pub paths: usize,
    pub depth: usize,
    pub variants: usize,
    pub examples: usize,
    pub exact_values: usize,
    pub records: usize,
    pub diagnostics: usize,
    pub output_bytes: usize,
    /// True when no STRUCTURAL cap fired: `paths`, `depth`, `variants`, and
    /// `records` are all zero, i.e. the profile is a complete description of
    /// the input's shape.
    ///
    /// The detail caps (`examples`, `exact_values`) bound payload *samples*,
    /// not structure, and deliberately do not move this flag — they are not
    /// structural loss, and (per the exit-code contract in `main.rs`) they do
    /// not move the exit code either. Dropped diagnostics (the `diagnostics`
    /// counter, which fires when `--max-diagnostics` is reached) are likewise
    /// not covered here: they are a separate loss signal, also exit-4-worthy.
    ///
    /// Computed once, at profile time, where the counters are final — every
    /// consumer (the exit code, jq one-liners, agents branching on the field)
    /// reads the same answer instead of re-deriving it.
    ///
    /// Additive field, v1-patch-legal (SCHEMA.md §Stability promise).
    /// Defaults to `false` when deserializing a profile written before this
    /// field existed: an unverified claim of completeness is not a
    /// completeness claim.
    #[serde(default)]
    pub structural_complete: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub record: usize,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathProfile {
    pub kind: String,
    pub observed_types: BTreeSet<String>,
    pub presence: usize,
    pub nullable: bool,
    pub optional: bool,
    pub variants: BTreeMap<String, VariantProfile>,
    pub exact_distinct_values: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VariantProfile {
    pub count: usize,
    pub examples: Vec<String>,
}
#[derive(Default)]
struct Acc {
    paths: BTreeMap<String, State>,
    truncation: Truncation,
}
#[derive(Default)]
struct State {
    types: BTreeSet<String>,
    presence: usize,
    null: bool,
    variants: BTreeMap<String, Variant>,
    values: BTreeSet<String>,
    values_truncated: bool,
}
#[derive(Default)]
struct Variant {
    count: usize,
    examples: Vec<String>,
}

/// Strips a leading UTF-8 BOM (`EF BB BF`) from the head of a stream.
///
/// A BOM is not JSON: serde_json rejects it (`expected value at line 1 column
/// 1`), so unstripped it turns the first record of a JSONL stream into a parse
/// diagnostic and fails a document parse outright. Some producers (Windows
/// tooling, exported tables) prepend one anyway; the bytes are a transport
/// artifact rather than payload, so they are dropped once, at the head of the
/// stream, and never again — a U+FEFF appearing later in the input is data.
///
/// The decision is made incrementally: up to three bytes are gathered before
/// the BOM is confirmed or refuted, because the first `fill_buf` run of a pipe
/// can be as short as one byte. Bytes that turn out not to be a BOM are held
/// in `head` and replayed to the consumer — the adapter never drops, reorders,
/// or duplicates input, and a stream that merely starts with `EF` or `EF BB`
/// (valid UTF-8 lead bytes) is untouched.
struct BomStrip<R> {
    inner: R,
    /// False until the first up-to-three bytes have been gathered and
    /// classified; true for the life of the stream afterwards.
    decided: bool,
    /// True when those bytes were exactly `EF BB BF`.
    is_bom: bool,
    /// Classified-but-unconsumed bytes replayed to the consumer: a refuted
    /// BOM, or the partial gather before `decided`. Empty in steady state, so
    /// the per-call cost past the first three bytes is two branch checks.
    head: Vec<u8>,
    head_pos: usize,
}

impl<R: BufRead> BomStrip<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            decided: false,
            is_bom: false,
            head: Vec::with_capacity(3),
            head_pos: 0,
        }
    }

    /// Gather up to three bytes from `inner` and classify them as BOM or not.
    /// Runs exactly once, on the first `fill_buf`.
    fn decide(&mut self) -> io::Result<()> {
        debug_assert!(!self.decided);
        while self.head.len() < 3 {
            let available = self.inner.fill_buf()?;
            if available.is_empty() {
                // EOF before three bytes: there is not enough input for a BOM.
                break;
            }
            let take = (3 - self.head.len()).min(available.len());
            self.head.extend_from_slice(&available[..take]);
            self.inner.consume(take);
        }
        self.is_bom = self.head == [0xEF, 0xBB, 0xBF];
        self.decided = true;
        if self.is_bom {
            // A transport artifact: drop it, never replay it.
            self.head.clear();
            self.head_pos = 0;
        }
        Ok(())
    }
}

impl<R: BufRead> BufRead for BomStrip<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if !self.decided {
            self.decide()?;
        }
        if self.head_pos < self.head.len() {
            return Ok(&self.head[self.head_pos..]);
        }
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        let from_head = amt.min(self.head.len() - self.head_pos);
        self.head_pos += from_head;
        if self.head_pos == self.head.len() {
            self.head.clear();
            self.head_pos = 0;
        }
        if amt > from_head {
            self.inner.consume(amt - from_head);
        }
    }
}

impl<R: BufRead> Read for BomStrip<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let available = self.fill_buf()?;
        let take = available.len().min(buf.len());
        buf[..take].copy_from_slice(&available[..take]);
        self.consume(take);
        Ok(take)
    }
}

pub fn profile_json<R: Read>(
    reader: R,
    format: &str,
    limits: Limits,
    mode: &str,
) -> Result<Profile, ShapeError> {
    let mut acc = Acc::default();
    let mut seen = 0;
    let mut processed = 0;
    let mut diagnostics = Vec::new();
    // One BOM-strip wrapper covers every input path below — the JSONL record
    // stream, the JSON document, and stdin (which arrives as `reader`) — so a
    // BOM can never cost the first record or fail the document parse.
    let mut input = BomStrip::new(io::BufReader::new(reader));
    if format == "jsonl" {
        let mut line = String::new();
        // Holds an incomplete trailing codepoint between `fill_buf` runs. One buffer
        // per stream, reused across records so steady-state allocation is zero.
        let mut carry: Vec<u8> = Vec::with_capacity(4);
        loop {
            line.clear();
            let read =
                read_bounded_line(&mut input, &mut line, limits.max_record_bytes, &mut carry)?;
            if read == LineRead::End {
                break;
            }
            seen += 1;
            if read == LineRead::TooLong {
                add_diagnostic(
                    &mut diagnostics,
                    &mut acc,
                    &limits,
                    seen,
                    format!(
                        "record exceeds --max-record-bytes ({})",
                        limits.max_record_bytes
                    ),
                );
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
            if processed >= limits.max_records {
                acc.truncation.records += 1;
                continue;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(value) => {
                    observe(&mut acc, &value, &limits);
                    processed += 1;
                }
                Err(error) => {
                    add_diagnostic(&mut diagnostics, &mut acc, &limits, seen, error.to_string())
                }
            }
        }
    } else {
        let mut de = serde_json::Deserializer::from_reader(&mut input);
        let visitor = RootVisitor {
            acc: &mut acc,
            limits: &limits,
            seen: &mut seen,
            processed: &mut processed,
        };
        serde::de::Deserializer::deserialize_any(&mut de, visitor)?;
        // A JSON document may be followed by whitespace but by nothing else. Without
        // this check, bytes trailing the first complete value are discarded
        // silently: a record stream misread as a document yields a short
        // profile, an empty `diagnostics` list, and a success exit code. Callers
        // would have no way to notice that most of the input was never seen.
        // `end()` consumes trailing whitespace and reports anything else.
        if let Err(error) = de.end() {
            add_diagnostic(
                &mut diagnostics,
                &mut acc,
                &limits,
                seen,
                format!("trailing data after root JSON value: {error}"),
            );
        }
    }
    // The machine-readable completeness signal, computed once where the
    // counters are final. True iff no STRUCTURAL cap fired. Detail caps
    // (examples, exact_values) bound samples, not structure, and are
    // deliberately excluded; so is the dropped-diagnostics retention counter,
    // which is a separate signal (see Truncation::structural_complete).
    let mut truncation = acc.truncation;
    truncation.structural_complete = truncation.paths == 0
        && truncation.depth == 0
        && truncation.variants == 0
        && truncation.records == 0;
    Ok(Profile {
        profile_version: PROFILE_VERSION.to_owned(),
        mode: mode.to_owned(),
        source_kind: format.to_owned(),
        records_seen: seen,
        records_processed: processed,
        paths: finish(acc.paths, processed, mode),
        limits: LimitsOutput::from(&limits),
        truncation,
        diagnostics,
    })
}
struct RootVisitor<'a> {
    acc: &'a mut Acc,
    limits: &'a Limits,
    seen: &'a mut usize,
    processed: &'a mut usize,
}
impl<'de> serde::de::Visitor<'de> for RootVisitor<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(value) = seq.next_element::<Value>()? {
            *self.seen += 1;
            if *self.processed >= self.limits.max_records {
                self.acc.truncation.records += 1;
            } else {
                observe(self.acc, &value, self.limits);
                *self.processed += 1;
            }
        }
        Ok(())
    }
    /// Streams the root object, observing each entry as it arrives.
    ///
    /// Peak memory tracks the largest single entry rather than the size of the
    /// document. That is what keeps the single-document path inside the same
    /// memory envelope as the record-streaming path — a bounded-memory profiler
    /// that scales with file size on its most common input is not one.
    ///
    /// The root path `$` is recorded as an `object` with no whole-object
    /// variant: one document has exactly one whole-object shape, so that
    /// fingerprint is tautological. Per-key variant analysis is where the signal
    /// lives, and it is unaffected.
    ///
    /// When `max_records` is exhausted the map is still drained, via
    /// `IgnoredAny`, because the parser must reach the end of the value for
    /// trailing-data detection to have anything to inspect.
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        *self.seen = 1;
        if self.limits.max_records == 0 {
            // Budget exhausted. Drain so parsing completes and `end()` can still
            // report trailing data instead of seeing an unfinished value.
            while map
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            return Ok(());
        }
        {
            let state = self.acc.paths.entry("$".to_owned()).or_default();
            state.types.insert("object".to_owned());
            state.presence += 1;
        }
        while let Some((key, value)) = map.next_entry::<String, Value>()? {
            walk(
                self.acc,
                &value,
                &format!("$.{key}"),
                1,
                self.limits,
                &mut BTreeSet::new(),
            );
        }
        *self.processed = 1;
        Ok(())
    }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<(), E> {
        self.record_value(Value::String(v.to_owned()))
    }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<(), E> {
        self.record_value(Value::from(v))
    }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<(), E> {
        self.record_value(Value::from(v))
    }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<(), E> {
        self.record_value(Value::from(v))
    }
    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<(), E> {
        self.record_value(Value::Bool(v))
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        self.record_value(Value::Null)
    }
}

impl RootVisitor<'_> {
    fn record_value<E: serde::de::Error>(self, v: Value) -> Result<(), E> {
        *self.seen = 1;
        if self.limits.max_records > 0 {
            observe(self.acc, &v, self.limits);
            *self.processed = 1;
        }
        Ok(())
    }
}
fn observe(acc: &mut Acc, value: &Value, limits: &Limits) {
    walk(acc, value, "$", 0, limits, &mut BTreeSet::new());
}
fn walk(
    acc: &mut Acc,
    value: &Value,
    path: &str,
    depth: usize,
    limits: &Limits,
    seen: &mut BTreeSet<String>,
) {
    if depth > limits.max_depth {
        acc.truncation.depth += 1;
        return;
    }
    if !acc.paths.contains_key(path) && acc.paths.len() >= limits.max_paths {
        acc.truncation.paths += 1;
        return;
    }
    let state = acc.paths.entry(path.to_owned()).or_default();
    if seen.insert(path.to_owned()) {
        state.presence += 1;
    }
    state.types.insert(json_type(value).to_owned());
    state.null |= value.is_null();
    let fp = fingerprint(value);
    if !state.variants.contains_key(&fp) && state.variants.len() >= limits.max_variants {
        acc.truncation.variants += 1;
    } else {
        let v = state.variants.entry(fp).or_default();
        v.count += 1;
        if v.examples.len() < limits.max_examples {
            let sample = sample_value(value, 8, 16);
            if let Ok(example) = serde_json::to_string(&sample) {
                if example.len() <= limits.max_example_bytes {
                    v.examples.push(example);
                } else {
                    acc.truncation.examples += 1;
                }
            }
        } else {
            acc.truncation.examples += 1;
        }
    }
    if value.is_string() || value.is_number() || value.is_boolean() {
        if state.values.len() < limits.max_exact_values {
            state.values.insert(value.to_string());
        } else if !state.values_truncated {
            state.values_truncated = true;
            acc.truncation.exact_values += 1;
        }
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                walk(
                    acc,
                    child,
                    &format!("{path}.{key}"),
                    depth + 1,
                    limits,
                    seen,
                );
            }
        }
        Value::Array(items) => {
            for child in items {
                walk(acc, child, &format!("{path}[]"), depth + 1, limits, seen);
            }
        }
        _ => {}
    }
}
fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineRead {
    Complete,
    TooLong,
    End,
}

/// Reads one newline-terminated record, bounded to `max_bytes`.
///
/// `BufRead::fill_buf` yields arbitrary byte runs, so a multibyte character can
/// straddle a run boundary. Decoding each run independently would turn both
/// halves of that character into U+FFFD and silently corrupt the value — while
/// leaving the JSON itself still parseable, so the damage is invisible to a
/// parse-error check. `carry` holds an incomplete trailing sequence (1-3 bytes)
/// and prepends it to the next run so each character is decoded as a unit.
///
/// Lossy decoding is reserved for bytes that are genuinely invalid UTF-8, and
/// for a sequence still truncated at newline or EOF, where it can no longer be
/// completed. `max_bytes` bounds the decoded record; `carry` is capped at 4
/// bytes independently and cannot grow.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    line: &mut String,
    max_bytes: usize,
    carry: &mut Vec<u8>,
) -> io::Result<LineRead> {
    let mut too_long = false;
    let mut started = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            // EOF with a dangling partial codepoint: flush it lossily rather
            // than drop it silently.
            if !carry.is_empty() {
                if !too_long {
                    line.push_str(&String::from_utf8_lossy(carry));
                }
                carry.clear();
                started = true;
            }
            return Ok(if !started && line.is_empty() {
                LineRead::End
            } else if too_long || line.len() > max_bytes {
                LineRead::TooLong
            } else {
                LineRead::Complete
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let chunk_len = newline.map_or(available.len(), |position| position + 1);
        started = true;

        // Splice any carried partial codepoint onto the front of this run so the
        // character is decoded as a unit instead of two fragments.
        let joined: Vec<u8>;
        let bytes: &[u8] = if carry.is_empty() {
            &available[..chunk_len]
        } else {
            let mut buffer = Vec::with_capacity(carry.len() + chunk_len);
            buffer.extend_from_slice(carry);
            buffer.extend_from_slice(&available[..chunk_len]);
            carry.clear();
            joined = buffer;
            &joined
        };

        match std::str::from_utf8(bytes) {
            Ok(text) => {
                if too_long {
                    // Already over budget; skip work but keep consuming input.
                } else if line.len() + text.len() <= max_bytes {
                    line.push_str(text);
                } else {
                    too_long = true;
                }
            }
            Err(error) => {
                let valid_up_to = error.valid_up_to();
                if !too_long {
                    if line.len() + valid_up_to <= max_bytes {
                        line.push_str(
                            std::str::from_utf8(&bytes[..valid_up_to]).unwrap_or_default(),
                        );
                    } else {
                        too_long = true;
                    }
                }
                match error.error_len() {
                    // Incomplete trailing sequence: hold it for the next run.
                    None => {
                        carry.clear();
                        carry.extend_from_slice(&bytes[valid_up_to..]);
                    }
                    // Genuinely invalid UTF-8 at `valid_up_to..valid_up_to +
                    // len` — but the bytes AFTER it are not one lossy blob.
                    // Walk the remainder with the same trailing-sequence
                    // analysis the `None` arm has: push valid text, lossy-decode
                    // each further decided-invalid run, carry a trailing
                    // completable prefix. The result is then byte-for-byte the
                    // whole-buffer `from_utf8_lossy` decoding — the equation
                    // asserted by `read_bounded_line_lossy_decode_is_exact` in
                    // `prop_tests`.
                    Some(len) => {
                        carry.clear();
                        if !too_long {
                            line.push_str(&String::from_utf8_lossy(
                                &bytes[valid_up_to..valid_up_to + len],
                            ));
                        }
                        let mut rest = &bytes[valid_up_to + len..];
                        while !rest.is_empty() {
                            match std::str::from_utf8(rest) {
                                Ok(text) => {
                                    if too_long {
                                        // Already over budget; skip work but
                                        // keep consuming input.
                                    } else if line.len() + text.len() <= max_bytes {
                                        line.push_str(text);
                                    } else {
                                        too_long = true;
                                    }
                                    break;
                                }
                                Err(error) => {
                                    let valid = error.valid_up_to();
                                    if !too_long {
                                        if line.len() + valid <= max_bytes {
                                            line.push_str(
                                                std::str::from_utf8(&rest[..valid])
                                                    .unwrap_or_default(),
                                            );
                                        } else {
                                            too_long = true;
                                        }
                                    }
                                    match error.error_len() {
                                        // Truncated at the chunk end and still
                                        // completable: hold for the next run.
                                        None => {
                                            carry.extend_from_slice(&rest[valid..]);
                                            break;
                                        }
                                        Some(len) => {
                                            if !too_long {
                                                line.push_str(&String::from_utf8_lossy(
                                                    &rest[valid..valid + len],
                                                ));
                                            }
                                            rest = &rest[valid + len..];
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        reader.consume(chunk_len);
        if newline.is_some() {
            // A newline ends the record, so any carried bytes can never be
            // completed — flush them lossily rather than silently discard.
            if !carry.is_empty() {
                if !too_long {
                    line.push_str(&String::from_utf8_lossy(carry));
                }
                carry.clear();
            }
            return Ok(if too_long || line.len() > max_bytes {
                LineRead::TooLong
            } else {
                LineRead::Complete
            });
        }
    }
}

fn add_diagnostic(
    diagnostics: &mut Vec<Diagnostic>,
    acc: &mut Acc,
    limits: &Limits,
    record: usize,
    message: String,
) {
    if diagnostics.len() < limits.max_diagnostics {
        diagnostics.push(Diagnostic { record, message });
    } else {
        acc.truncation.diagnostics += 1;
    }
}

fn sample_value(value: &Value, depth: usize, entries: usize) -> Value {
    if depth == 0 {
        return Value::String("<depth-limited>".to_owned());
    }
    match value {
        Value::Null => Value::Null,
        Value::Bool(value) => Value::Bool(*value),
        Value::Number(value) => Value::Number(value.clone()),
        Value::String(value) => {
            let mut output = value.chars().take(128).collect::<String>();
            if output.len() < value.len() {
                output.push('…');
            }
            Value::String(output)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .take(entries)
                .map(|value| sample_value(value, depth - 1, entries))
                .collect(),
        ),
        Value::Object(values) => {
            let mut output = Map::new();
            for (key, value) in values.iter().take(entries) {
                output.insert(key.clone(), sample_value(value, depth - 1, entries));
            }
            Value::Object(output)
        }
    }
}
fn fingerprint(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(_) => "boolean".into(),
        Value::Number(_) => "number".into(),
        Value::String(_) => "string".into(),
        Value::Array(a) => {
            let mut x: Vec<_> = a.iter().map(fingerprint).collect();
            x.sort();
            format!("array[{}]", x.join(","))
        }
        Value::Object(o) => {
            let mut x: Vec<_> = o
                .iter()
                .map(|(k, v)| format!("{k}:{}", fingerprint(v)))
                .collect();
            x.sort();
            format!("object{{{}}}", x.join(","))
        }
    }
}
fn finish(
    states: BTreeMap<String, State>,
    records: usize,
    mode: &str,
) -> BTreeMap<String, PathProfile> {
    states
        .into_iter()
        .map(|(path, state)| {
            // The three modes form a ladder of detail, and each step drops the layer most
            // likely to carry payload content while keeping the structural
            // census:
            //   profile   variants + examples + distinct-value counts
            //   variants  structural fingerprints + counts, no payload values
            //   erased    no variants, no examples, no value counts
            // `variants` is the useful middle setting for sharing a shape
            // description without republishing the data it was derived from.
            let variants = if mode == "erased" {
                BTreeMap::new()
            } else {
                state
                    .variants
                    .into_iter()
                    .map(|(fp, v)| {
                        (
                            fp,
                            VariantProfile {
                                count: v.count,
                                examples: if mode == "variants" {
                                    Vec::new()
                                } else {
                                    v.examples
                                },
                            },
                        )
                    })
                    .collect()
            };
            let kind = if state.types.len() > 1 {
                "union".to_owned()
            } else {
                state
                    .types
                    .iter()
                    .next()
                    .map_or("unknown", String::as_str)
                    .to_owned()
            };
            (
                path,
                PathProfile {
                    kind,
                    observed_types: state.types,
                    presence: state.presence,
                    nullable: state.null,
                    optional: records > 1 && state.presence < records,
                    variants,
                    exact_distinct_values: if mode == "profile" {
                        state.values.len()
                    } else {
                        0
                    },
                },
            )
        })
        .collect()
}
impl From<&Limits> for LimitsOutput {
    fn from(l: &Limits) -> Self {
        Self {
            max_paths: l.max_paths,
            max_depth: l.max_depth,
            max_variants: l.max_variants,
            max_examples: l.max_examples,
            max_example_bytes: l.max_example_bytes,
            max_exact_values: l.max_exact_values,
            max_records: l.max_records,
            max_record_bytes: l.max_record_bytes,
            max_diagnostics: l.max_diagnostics,
            max_output_bytes: l.max_output_bytes,
        }
    }
}
pub fn fingerprint_value(value: &Value) -> String {
    fingerprint(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fingerprints_include_keys() {
        assert_ne!(
            fingerprint_value(&serde_json::json!({"a":1})),
            fingerprint_value(&serde_json::json!({"b":1}))
        );
    }
    #[test]
    fn presence_optional_null() {
        let p = profile_json(
            &br#"{"a":1}
{"a":null}"#[..],
            "jsonl",
            Limits::default(),
            "profile",
        )
        .unwrap();
        let a = &p.paths["$.a"];
        assert_eq!(a.presence, 2);
        assert!(a.nullable);
    }
    #[test]
    fn variants_are_retained() {
        let p = profile_json(
            &br#"[{"a":1},{"b":1}]"#[..],
            "json",
            Limits::default(),
            "variants",
        )
        .unwrap();
        assert_eq!(p.paths["$"].variants.len(), 2);
    }
    #[test]
    fn limits_are_explicit() {
        let l = Limits {
            max_paths: 1,
            ..Limits::default()
        };
        let p = profile_json(&br#"{"a":1}"#[..], "json", l, "profile").unwrap();
        assert!(p.truncation.paths > 0);
    }

    #[test]
    fn malformed_jsonl_is_reported_and_processing_continues() {
        let p = profile_json(
            &b"{\"ok\":true}\nnot-json\n{\"later\":42}\n"[..],
            "jsonl",
            Limits::default(),
            "profile",
        )
        .unwrap();
        assert_eq!(p.records_seen, 3);
        assert_eq!(p.records_processed, 2);
        assert_eq!(p.diagnostics.len(), 1);
        assert!(p.paths.contains_key("$.later"));
    }

    #[test]
    fn oversized_jsonl_record_is_bounded_and_reported() {
        let limits = Limits {
            max_record_bytes: 10,
            ..Limits::default()
        };
        let p = profile_json(
            &b"{\"long\":true}\n{\"ok\":1}\n"[..],
            "jsonl",
            limits,
            "profile",
        )
        .unwrap();
        assert_eq!(p.records_processed, 1);
        assert_eq!(p.diagnostics.len(), 1);
        assert!(p.diagnostics[0].message.contains("max-record-bytes"));
    }

    #[test]
    fn record_limit_is_explicit() {
        let limits = Limits {
            max_records: 1,
            ..Limits::default()
        };
        let p = profile_json(&b"{\"a\":1}\n{\"b\":2}\n"[..], "jsonl", limits, "profile").unwrap();
        assert_eq!(p.records_processed, 1);
        assert_eq!(p.truncation.records, 1);
        assert!(!p.paths.contains_key("$.b"));
    }

    #[test]
    fn erased_mode_removes_examples_and_values() {
        let p = profile_json(&br#"{"id":"abc"}"#[..], "json", Limits::default(), "erased").unwrap();
        let id = &p.paths["$.id"];
        assert!(id.variants.is_empty());
        assert_eq!(id.exact_distinct_values, 0);
    }

    #[test]
    fn large_jsonl_input_respects_record_budget() {
        let input = (0..1_000)
            .map(|index| format!("{{\"index\":{index}}}\n"))
            .collect::<String>();
        let limits = Limits {
            max_records: 2,
            ..Limits::default()
        };
        let profile = profile_json(input.as_bytes(), "jsonl", limits, "profile").unwrap();
        assert_eq!(profile.records_seen, 1_000);
        assert_eq!(profile.records_processed, 2);
        assert_eq!(profile.truncation.records, 998);
    }

    #[test]
    fn structural_complete_is_true_when_only_detail_caps_fire() {
        // Five identical records: every path is fully captured (no structural
        // cap can fire), but the 3-example slots fill and each over-budget
        // visit is counted in `examples`. Detail caps are not structural loss,
        // so the flag stays true.
        let input = (0..5)
            .map(|_| "{\"a\":1,\"b\":2,\"c\":3}\n")
            .collect::<String>();
        let p = profile_json(input.as_bytes(), "jsonl", Limits::default(), "profile").unwrap();
        assert!(
            p.truncation.examples > 0,
            "the fixture must fire a detail cap, got {:?}",
            p.truncation
        );
        assert_eq!(p.truncation.paths, 0);
        assert_eq!(p.truncation.depth, 0);
        assert_eq!(p.truncation.variants, 0);
        assert_eq!(p.truncation.records, 0);
        assert!(p.truncation.structural_complete);
    }

    #[test]
    fn structural_complete_is_false_when_a_structural_cap_fires() {
        let limits = Limits {
            max_paths: 1,
            ..Limits::default()
        };
        let p = profile_json(&br#"{"a":1,"b":2}"#[..], "json", limits, "profile").unwrap();
        assert!(p.truncation.paths > 0);
        assert!(!p.truncation.structural_complete);
    }

    #[test]
    fn structural_complete_survives_a_serialize_round_trip() {
        let p = profile_json(&br#"{"a":1}"#[..], "json", Limits::default(), "profile").unwrap();
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"structural_complete\":true"));
        let back: Profile = serde_json::from_str(&json).unwrap();
        assert!(back.truncation.structural_complete);
        // A profile written before the field existed must still deserialize;
        // the field defaults to false rather than claiming completeness.
        let mut legacy = serde_json::to_value(&p).unwrap();
        legacy["truncation"]
            .as_object_mut()
            .unwrap()
            .remove("structural_complete");
        let legacy: Profile = serde_json::from_value(legacy).unwrap();
        assert!(!legacy.truncation.structural_complete);
    }
}

/// Property-based unit tests for the hand-rolled line reader.
///
/// `read_bounded_line` is private, so these live here rather than in
/// `tests/`: the carry / `valid_up_to` / `chunk_len` byte logic is the prime
/// corruption suspect (a multibyte character straddling a `fill_buf` run
/// boundary), and `tests/cli.rs` pins one hand-picked alignment of it. These
/// properties generalize that fixture: read capacities from 1 byte (every
/// byte its own run — maximal carry stress) to 8 KiB, arbitrary byte runs,
/// arbitrary budgets. A regression in the carry logic fails here at an
/// alignment nobody had to think of.
#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::BufReader;

    /// Read-buffer capacities to sweep: 1 byte forces a carry through every
    /// character; 8192 is the production `BufReader` default.
    fn capacities() -> impl Strategy<Value = usize> {
        (0..8usize).prop_map(|index| [1usize, 2, 3, 5, 7, 64, 512, 8192][index])
    }

    /// Mirrors `read_bounded_line`'s line division: a line runs through (and
    /// includes) the next `'\n'`; a final line without a newline is still a
    /// line; empty input has no lines.
    fn mirror_lines(input: &[u8]) -> Vec<&[u8]> {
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

    proptest! {
        /// The reader must survive any byte run, at any capacity, under any
        /// budget: no panic, one call per line, termination, a `Complete`
        /// line never over budget, and `carry` never escaping a call (the
        /// doc's "capped at 4 bytes independently and cannot grow" — as an
        /// invariant: after every return it is empty, because every return
        /// path flushes it).
        #[test]
        fn read_bounded_line_never_panics(
            data in prop::collection::vec(any::<u8>(), 0..9_000),
            capacity in capacities(),
            max_bytes in 1..2_000usize,
        ) {
            let mut reader = BufReader::with_capacity(capacity, &data[..]);
            let mut line = String::new();
            let mut carry: Vec<u8> = Vec::new();
            let mut lines = 0usize;
            loop {
                line.clear();
                let read = read_bounded_line(&mut reader, &mut line, max_bytes, &mut carry)
                    .expect("a slice reader never fails");
                prop_assert!(carry.is_empty(), "carry must not survive a call");
                match read {
                    LineRead::End => break,
                    LineRead::Complete => {
                        prop_assert!(
                            line.len() <= max_bytes,
                            "a Complete line is within budget: {} > {}",
                            line.len(),
                            max_bytes
                        );
                    }
                    LineRead::TooLong => {}
                }
                lines += 1;
                prop_assert!(lines <= data.len() + 1, "the reader must terminate");
            }
            prop_assert_eq!(
                lines,
                mirror_lines(&data[..]).len(),
                "one call per line, by the reader's own division"
            );
        }

        /// For valid UTF-8 input under an unbounded budget, the lines
        /// reassemble to exactly the input — every character, including any
        /// that straddle a read-buffer boundary, survives the carry/decode
        /// path. This is the generalized form of the byte-exact boundary
        /// fixture in `tests/cli.rs`: with a 1-byte capacity every character
        /// is split, so any regression in the carry logic fails here rather
        /// than hiding behind one hand-picked alignment.
        #[test]
        fn read_bounded_line_conserves_valid_utf8(
            text in prop::collection::vec(any::<char>(), 0..3_000)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
            capacity in capacities(),
        ) {
            let input = text.as_bytes();
            let mut reader = BufReader::with_capacity(capacity, input);
            let mut line = String::new();
            let mut carry: Vec<u8> = Vec::new();
            let mut joined = String::new();
            loop {
                line.clear();
                let read = read_bounded_line(&mut reader, &mut line, usize::MAX, &mut carry)
                    .expect("a slice reader never fails");
                match read {
                    LineRead::End => break,
                    LineRead::Complete => joined.push_str(&line),
                    LineRead::TooLong => {
                        prop_assert!(false, "an unbounded budget never rejects")
                    }
                }
            }
            prop_assert_eq!(
                joined, text,
                "valid UTF-8 reassembles byte-for-byte across chunk boundaries"
            );
        }

        /// For ANY bytes under an unbounded budget, the reassembled lines are
        /// exactly the lossy decoding of the input: nothing is dropped, every
        /// invalid byte becomes one U+FFFD, and a sequence truncated at a
        /// newline or EOF is flushed lossily rather than discarded — the
        /// decoder's documented behavior, as an equation.
        #[test]
        fn read_bounded_line_lossy_decode_is_exact(
            data in prop::collection::vec(any::<u8>(), 0..9_000),
            capacity in capacities(),
        ) {
            let mut reader = BufReader::with_capacity(capacity, &data[..]);
            let mut line = String::new();
            let mut carry: Vec<u8> = Vec::new();
            let mut joined = String::new();
            loop {
                line.clear();
                let read = read_bounded_line(&mut reader, &mut line, usize::MAX, &mut carry)
                    .expect("a slice reader never fails");
                match read {
                    LineRead::End => break,
                    LineRead::Complete => joined.push_str(&line),
                    LineRead::TooLong => {
                        prop_assert!(false, "an unbounded budget never rejects")
                    }
                }
            }
            prop_assert_eq!(
                joined,
                String::from_utf8_lossy(&data[..]).into_owned(),
                "the reader's output is exactly the lossy decoding of the input"
            );
        }
    }
}
