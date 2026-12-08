//! Target 1 — the whole pipeline over arbitrary bytes.
//!
//! `profile_json` on both parse paths, all three modes, with limits derived
//! from the input itself so the cap-accounting code runs too (small budgets
//! fire the too-long, record-budget, variant, example, and diagnostics-retention
//! paths on ordinary-looking input). Err is a legitimate outcome — a malformed
//! document has no partial profile; a panic is not. The serialized profile is
//! rendered as well: the Serialize surface is part of the promise.
#![no_main]

use libfuzzer_sys::fuzz_target;
use shapeprint::{Limits, profile_json};

fuzz_target!(|data: &[u8]| {
    let mode = match data.first() {
        Some(first) => match first % 3 {
            0 => "profile",
            1 => "variants",
            _ => "erased",
        },
        None => "profile",
    };

    // Every cap gets a slice of the input's own length, so a single seed can
    // drive any combination of cap paths as the fuzzer grows and shrinks it.
    let len = data.len();
    let limits = Limits {
        max_paths: len % 65,
        max_depth: 1 + len % 33,
        max_variants: 1 + len % 17,
        max_examples: len % 5,
        max_example_bytes: 1 + len % 257,
        max_exact_values: len % 129,
        max_records: len % 13,
        max_record_bytes: 1 + len % 1024,
        max_diagnostics: len % 37,
        // The library does not enforce this cap — the CLI's capped writer
        // does — so it stays out of the way here.
        max_output_bytes: usize::MAX,
    };

    if let Ok(profile) = profile_json(data, "jsonl", limits.clone(), mode) {
        let _ = serde_json::to_string(&profile);
    }
    if let Ok(profile) = profile_json(data, "json", limits, mode) {
        let _ = serde_json::to_string(&profile);
    }
});
