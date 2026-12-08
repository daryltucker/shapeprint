//! Target 2 — `read_bounded_line`, the prime UTF-8/chunk-boundary suspect.
//!
//! The function is private; the jsonl path of `profile_json` is its only
//! entry point, so this target drives it through that door. Two runs per
//! input:
//!
//!   * a small record budget — forces the TooLong path, including the carry
//!     flush at newline and the unguarded lossy pushes;
//!   * an unbounded budget — pure reader stress: carry across chunk
//!     boundaries, `valid_up_to` slicing, EOF flushing.
//!
//! The production reader is an 8192-byte `BufReader`; inputs past that
//! straddle chunk boundaries, where a multibyte character can split. Run this
//! target with `-max_len` above 8192 (the CI smoke job does: 20000) so
//! boundary splits are the common case, not the accident.
#![no_main]

use libfuzzer_sys::fuzz_target;
use shapeprint::{Limits, profile_json};

fuzz_target!(|data: &[u8]| {
    let bounded = Limits {
        max_record_bytes: 1 + data.len() % 512,
        ..Limits::default()
    };
    let _ = profile_json(data, "jsonl", bounded, "profile");

    let unbounded = Limits {
        max_record_bytes: usize::MAX,
        ..Limits::default()
    };
    let _ = profile_json(data, "jsonl", unbounded, "profile");
});
