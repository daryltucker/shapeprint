//! Target 3 — the JSONL line path: `serde_json::from_str` over arbitrary bytes.
//!
//! Mirrors what `profile_json` does per record: decode lossily, then parse.
//! Whatever parses is fingerprinted — the recursion surface for structural
//! signatures. (Parsed values are depth-bounded by serde_json's 128-level
//! parser recursion limit, so the fingerprint recursion cannot be driven into
//! a stack overflow from input. The overflow that `fingerprint_value` IS
//! vulnerable to requires a hand-built deep `Value` through the library API —
//! unreachable from bytes.)
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        let _ = shapeprint::fingerprint_value(&value);
    }
});
