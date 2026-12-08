//! Target 4 — deep-nesting stack-overflow hunting.
//!
//! The recursion surfaces: serde_json's parser, `walk`, `fingerprint`, and
//! `sample_value`. serde_json's parser rejects nesting
//! beyond 127 levels ("recursion limit exceeded") on BOTH paths — json
//! documents (the exit-2 class) and jsonl records (the diagnostic class) —
//! so input cannot drive the recursion past the guard, and `walk`/`fingerprint`
//! only ever see parsed values. This target pins that from the fuzz side:
//!
//!   * nesting depth scales with input length — libFuzzer explores the length
//!     dimension, and the seed corpus straddles the 127/128 boundary
//!     (lengths 100, 127, 128, 129, 300, 4096);
//!   * the nesting shape (array vs object) is chosen by the first byte, so
//!     the two parser shapes both get exercised;
//!   * any depth at which a crash returns — stack overflow, panic, abort —
//!     is a finding, filed like any other.
//!
//! (The one known stack-overflow path is `fingerprint_value` on a hand-built
//! deep `Value` — a library-API-only exposure, not reachable from input.)
#![no_main]

use libfuzzer_sys::fuzz_target;
use shapeprint::{Limits, profile_json};

fuzz_target!(|data: &[u8]| {
    let depth = data.len();
    let as_array = matches!(data.first(), Some(first) if first % 2 == 0);

    let doc = if as_array {
        "[".repeat(depth) + &"]".repeat(depth)
    } else {
        "{\"a\":".repeat(depth) + &"}".repeat(depth)
    };

    // Document path: the parser's recursion limit turns deep input into an
    // Err (the exit-2 class) — never a crash.
    let _ = profile_json(doc.as_bytes(), "json", Limits::default(), "profile");

    // Record path: the same input as one jsonl record — the limit turns deep
    // input into a diagnostic (the exit-3 class).
    let mut line = doc.into_bytes();
    line.push(b'\n');
    let _ = profile_json(&line[..], "jsonl", Limits::default(), "profile");
});
