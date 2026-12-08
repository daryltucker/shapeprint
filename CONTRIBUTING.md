# Contributing to shapeprint

## Setup

```bash
git clone https://github.com/daryltucker/shapeprint.git
cd shapeprint
cargo build --release
```

Rust 1.85 or newer is the only prerequisite — that is the `rust-version`
declared in `Cargo.toml` and the floor the CI MSRV job enforces.

## Enable the commit gate — do this first

The gate lives in the repository at `.githooks/pre-commit` rather than in
`.git/hooks`, so it travels with a clone instead of depending on what a given
machine happens to have installed. Git only reads it once you point it there:

```bash
git config core.hooksPath .githooks
```

This step is per-clone and **cannot be committed**, because `core.hooksPath`
is local repository configuration. A clone without it commits ungated.

The gate takes about a third of a second on a warm build and checks:

| Check | Catches |
|---|---|
| private material | a staged path or line carrying a private path into a published repo |
| `cargo fmt --check` | formatting drift |
| `cargo clippy -D warnings` | lints, as errors |
| `cargo test` | failing tests, before the commit exists |
| publishable file list | `cargo package` sweeping local files into the shipped artifact |

`--no-verify` skips it. That is a deliberate act, not a workaround.

## Why the gate lives at commit time

The failures this gate exists to catch are **silent**: a profile can look
complete while having lost data, and none of them produce a compile error. CI
catches them too, but CI runs on push — by which point the commit is history and
the repair is revert-shaped rather than fix-shaped.

## Tests

- `src/lib.rs` — unit tests for the profiler core, co-located with the code
  (plus `prop_tests` there: property-based tests for the private
  `read_bounded_line` byte logic, which integration tests cannot reach)
- `tests/cli.rs` — integration tests for the published contract: exit codes,
  format detection, `--help` surface, and end-to-end behaviour
- `tests/properties.rs` — property-based tests (proptest) that encode the two
  headline promises — nothing dropped silently, no crash on bad input, truthful
  exit codes — as invariants over the whole input space: random bytes, random
  JSON values, random JSONL streams, random limit configurations. A property
  failure is a promise break, not a fixture mismatch.
- `fuzz/` — coverage-guided fuzzing (cargo-fuzz), a separate nightly-isolated
  crate: its own `rust-toolchain.toml` (never move it to the root — the stable
  and MSRV jobs must stay stable) and its own workspace. Four targets:
  `profile_json` (whole pipeline), `read_bounded_line` (the chunk-boundary
  reader), `jsonl_line` (the parse path), `deep_nesting` (stack-overflow
  hunting). Committed seeds live in `fuzz/seeds/<target>/`; libFuzzer's
  runtime corpus (`fuzz/corpus/`) is git-ignored churn. CI runs a 30s-per-target
  smoke (`fuzz-smoke` job); for longer campaigns:

  ```bash
  cd fuzz
  mkdir -p corpus/<target>
  cargo +nightly fuzz run <target> corpus/<target> seeds/<target> \
    -- -max_total_time=3600
  ```

Run everything:

```bash
cargo test --all-targets --locked
```

Tests are named after the invariant they protect, never after the defect they
originally caught. A test named for a bug stops reading as a statement about
required behaviour the moment that bug feels old.

### Writing a boundary-condition test

Some of these fixtures require byte-exact alignment and will look over-fitted.
That is deliberate: `utf8_multibyte_spanning_chunk_boundary` must place a
multibyte character so it straddles the read buffer's boundary. The obvious
"simplification" — a long run of accented characters — **would not exercise
the boundary at all**, because any corruption would fall outside the window
where parsed values are observable.

A regression test that cannot fail is worse than no test, because it
manufactures confidence that was never earned. If you simplify such a fixture,
verify it still fails against a known-bad build first.

## Output contract

`SCHEMA.md` is normative. `shape-profile.v1` is frozen: within v1, fields are
not removed, renamed, retyped, or repurposed.

Additive fields **may** land in patch releases, so consumers must tolerate
unknown fields rather than rejecting them. Anything more is `v2`, and the
`profile_version` field exists so the boundary is detectable rather than
discovered.

When you change the output shape, change `SCHEMA.md` in the same commit and
say so in the message.

## Commits and releases

Releases are cut from tags and built by CI:

```bash
git tag v0.0.1 && git push --tags
```

The tag must match the crate `version` in `Cargo.toml` (currently `0.0.1`):
the release workflow smoke-tests that the artifact's `--version` output reports
the tag's own version, and a mismatched tag fails that check.

The release workflow runs tests, clippy, and formatting checks before it
builds, so a release cannot publish a commit the gate has not blessed. It
smoke-tests the artifact for static linkage and for reporting the tag's own
version, then attaches it with a SHA256 checksum.

Do not build release binaries by hand. The point of building in CI is that the
artifact provably comes from the source in the tag.