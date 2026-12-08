# `shape-profile.v1` — output contract

This document is the **normative specification** of the document `shapeprint`
emits. The value of `profile_version` in every profile identifies which
contract that profile conforms to.

**`shape-profile.v1` is frozen.** Within v1 the field names, types, and
meanings below do not change. A future breaking change increments the version
to `v2`; consumers should compare the value and refuse a version they were not
built for, rather than assuming a newer shape is compatible.

---

## Top level

```jsonc
{
  "profile_version": "string",   // "shape-profile.v1"
  "mode":          "string",     // "profile" | "variants" | "erased"
  "source_kind":   "string",     // "json" | "jsonl"
  "records_seen":  integer,      // records encountered, including unparseable ones
  "records_processed": integer,  // records successfully profiled
  "paths":   { <path>: PathProfile },
  "limits":  LimitsOutput,
  "truncation": Truncation,
  "diagnostics": [ Diagnostic ]
}
```

### `records_seen` vs `records_processed`

`records_seen` counts every line the JSONL reader encountered — including lines
that failed to parse, lines that exceeded `--max-record-bytes`, and blank lines
(which are skipped silently and produce no diagnostic). `records_processed`
counts those that were profiled. A gap between the two means *something* was
skipped; the cause is in `diagnostics` (parse failures, oversized records) or
in `truncation.records` (the `--max-records` budget was exhausted — skipped
records produce no diagnostics). A line that failed to parse does not consume
`--max-records` budget: only successfully profiled records count against it.

For a root array, each element is a record. For a root object, the whole
document is one record.

---

## `PathProfile`

```jsonc
{
  "kind": "string",                        // single type, or "union"
  "observed_types": [ "string" ],          // sorted; may hold >1 iff kind=="union"
  "presence": integer,                     // records in which this path appeared
  "nullable": boolean,                     // null was observed here
  "optional": boolean,                     // present in some records but not all
  "variants": { <fingerprint>: VariantProfile },
  "exact_distinct_values": integer
}
```

| Field | Type | Semantics |
|---|---|---|
| `kind` | `string` | The single observed JSON type, or `union` when more than one was seen. `unknown` if no type was recorded. |
| `observed_types` | `[string]` | Sorted set of every type observed at this path: `null`, `boolean`, `number`, `string`, `array`, `object`. |
| `presence` | integer | Count of **records** in which this path appeared at least once. Not a count of occurrences: a path appearing three times inside one record counts once. |
| `nullable` | boolean | `null` was observed at this path. Independent of `optional`. |
| `optional` | boolean | `true` only when `records_processed > 1` **and** `presence < records_processed`. |
| `exact_distinct_values` | integer | Distinct scalar values observed, capped at `--max-exact-values`. Non-scalar paths report `0`. Carries **no** per-path "capped" flag — see the note below. |

> **`optional` and single documents.** Because `presence` is record-scoped, a
> single JSON *document* is one record and every path reports
> `optional: false`. Optionality inference requires a record stream (JSONL) or
> a root array. Nullability and variant analysis are unaffected.

> **Reading `exact_distinct_values`.** Two measured properties a consumer needs,
> neither of which the field itself signals.
>
> 1. **The cap is silent.** A path reporting exactly `limits.max_exact_values`
>    means "at least that many", not "exactly that many". Compare the value
>    against the `limits` echo; there is no boolean to read. Measured: 1000
>    distinct ids under the default cap of 256 report `256`, with
>    `truncation.exact_values: 1`; 100 distinct ids report `100`.
> 2. **`null` is not a distinct value.** A path whose only observed value is
>    `null` reports `exact_distinct_values: 0` with `kind: "null"` and
>    `observed_types: ["null"]`. A `0` therefore does not mean "no values seen" —
>    check `kind` to tell "never populated" from "always null".

---

## `VariantProfile`

```jsonc
{ "count": integer, "examples": [ "string" ] }
```

| Field | Semantics |
|---|---|
| `count` | Occurrences of this exact structural fingerprint — one per visit. On `[]` paths a single record contributes one visit per array element, so `count` there is the element-visit total, not a record count; `presence` remains record-scoped. |
| `examples` | Up to `--max-examples` **samples** of real payloads, JSON-encoded as strings. Samples are bounded before storage: strings truncated to 128 characters (`…` appended), arrays/objects to 16 entries, nesting to depth 8. A sample whose encoding still exceeds `--max-example-bytes` is **discarded** (counted in `truncation.examples`), not truncated to fit. **Empty in `variants` and `erased` modes.** |

### Fingerprints

A fingerprint is a canonical, key-sorted structural signature that ignores
values entirely.

| Value | Fingerprint |
|---|---|
| `null` | `null` |
| `true` | `boolean` |
| `42` | `number` |
| `"x"` | `string` |
| `[1, 2]` | `array[number,number]` |
| `[1, "x"]` | `array[number,string]` |
| `[]` | `array[]` |
| `{"a":1}` | `object{a:number}` |
| `{"a":1,"b":2}` | `object{a:number,b:number}` |
| `{}` | `object{}` |

Key order does not matter: object members are sorted before the signature is
formed. Array members **are** sorted, so `[1,2]` and `[2,1]` share a
fingerprint.

Fingerprints are a **structural** contract, not a stable serialisation format.
Their exact spelling may change between minor versions; their *distinguishing
power* will not.

---

## `LimitsOutput`

Echoes the caps in force for this run, so a stored profile is interpretable
later without knowing the flags that produced it. Mirrors the `Limits` struct
field for field: `max_paths`, `max_depth`, `max_variants`, `max_examples`,
`max_example_bytes`, `max_exact_values`, `max_records`, `max_record_bytes`,
`max_diagnostics`, `max_output_bytes`.

When a cap is unlimited — the default for `--max-records` — the echoed value is
the raw `usize::MAX`: `"max_records": 18446744073709551615`. Consumers should
treat that number as "unlimited", not as a budget.

---

## `Truncation`

One counter per cap that fired. Counters divide into two classes:

- **Structural** — `paths`, `depth`, `variants`, `records`: a non-zero value
  means the profile is a **partial** description of the input's structure.
- **Detail** — `examples`, `exact_values`: these bound payload *samples*, not
  structure. They fire routinely (the default retains 3 examples per variant
  and 256 distinct values per path), so a structurally complete profile of a
  long stream can still be non-zero.

A boolean accompanies the counters: **`structural_complete`** is `true` iff all
four structural counters are zero — the machine-readable form of "the profile
describes the input's shape completely", for pipelines that branch on a field
instead of re-deriving the check. It covers the structural counters only.

`diagnostics` counts dropped *diagnostic messages* and is non-zero only when
`--max-diagnostics` was reached. It is neither structural nor detail: it counts
information about lost records that the `diagnostics` list no longer shows. At
any positive cap the list is full whenever this counter moves (so exit `3`
already fires); at `--max-diagnostics 0` the list can be empty while records
were rejected, and this counter is the only remaining signal — which is why it
fires exit `4` too.

A profile is a **complete** description of the input's shape when
`truncation.structural_complete` is `true`, its `diagnostics` array is empty,
and `truncation.diagnostics` is zero — whatever the detail counters say. The
`diagnostics` half is not redundant: `--max-record-bytes` rejections move **no**
truncation counter at all, so a profile can be entirely empty while still
satisfying "structural counters are all zero". Measured: 20 of 20 records
rejected at `--max-record-bytes 100` gives `records_seen: 20`,
`records_processed: 0`, 20 diagnostics, and every truncation counter `0`. Parse
failures and trailing content are diagnostic-only in the same way.

The converse does not hold either: blank lines inflate `records_seen` with no
diagnostic and no truncation, and lose nothing. `records_processed` over
`records_seen` is the coverage ratio — a gap with empty `diagnostics` and zero
structural counters is blank lines, not loss.

| Field | Counts |
|---|---|
| `paths` | Path observations dropped because `--max-paths` was reached |
| `depth` | Subtrees not descended because `--max-depth` was reached |
| `variants` | Observations of new fingerprints not recorded because `--max-variants` was reached (counts each occurrence, not each distinct fingerprint) |
| `examples` | Example observations not stored because `--max-examples` or `--max-example-bytes` was reached (counts each over-budget occurrence, not each variant) |
| `exact_values` | Paths whose distinct-value counting stopped at `--max-exact-values` |
| `records` | Records not profiled because `--max-records` was reached |
| `diagnostics` | Diagnostics not retained because `--max-diagnostics` was reached |
| `structural_complete` | Not a counter: `true` iff `paths`, `depth`, `variants`, and `records` are all zero. Detail counters (`examples`, `exact_values`) never move it; neither does `diagnostics` (see above) |

`output_bytes` is reserved in the struct and always `0` in v1; an oversized
profile is reported through exit code `5` rather than as a truncation counter.

Exit-code tie-in: exit `4` fires on
structural loss only — a non-zero `paths` / `depth` / `variants` / `records`
counter, equivalently `structural_complete: false`, plus the
dropped-diagnostics edge above. The detail counters `examples` and
`exact_values` bound samples, not structure, and deliberately do **not** fire
exit `4`: a structurally complete profile of a long stream exits `0` however
large those counters grow.

---

## `Diagnostic`

```jsonc
{ "record": integer, "message": "string" }
```

`record` is the 1-based index of the record the diagnostic refers to.

Conditions that produce a diagnostic:

- a record failed to parse;
- a record exceeded `--max-record-bytes`;
- content trailed the root value of a JSON document.

**None of the three moves a structural `truncation` counter** (measured: a stream
of 20 oversized records gives `records_processed: 0` with every structural counter
`0`). A diagnostic is therefore the only signal that records were lost, which is
why the completeness rule in [§Truncation](#truncation) requires an empty
`diagnostics` array and not just zeroed counters. (The structural half of that
rule is a field: `truncation.structural_complete`.)

---

## Modes

| Mode | `variants` map | `examples` | `exact_distinct_values` |
|---|---|---|---|
| `profile` | populated | populated | real count |
| `variants` | populated | **always empty** | always `0` |
| `erased` | **always empty** | **always empty** | always `0` |

`paths`, `kind`, `observed_types`, `presence`, `nullable`, `optional`,
`limits`, `truncation`, and `diagnostics` are identical in all three modes.

Read that as the *census*, not the whole `paths` map: the map carries the same
keys and the same `kind` / `observed_types` / `presence` / `nullable` /
`optional` values in every mode (verified by comparing the projected census
fields across a mode sweep — identical), and the only thing that differs inside
it is the `variants` sub-map, exactly as the table above specifies. The
`variants` **key is always present**, even when empty: `erased` emits `"variants":
{}`, it does not omit the field. Consumers can therefore read
`.paths[p].variants` unconditionally.

Note also that mode projection happens *after* accumulation, so `truncation` is
byte-identical across modes — `erased` still counts the examples it never stores.
Those are detail counters, though: only structural counters (and the
dropped-diagnostics retention counter) move the exit code. See
[§Exit codes](#exit-codes).

---

## Exit codes

| Code | Condition |
|---|---|
| `0` | No diagnostics, no structural truncation, no dropped diagnostics. Detail caps (`examples`, `exact_values`) may be counted in `truncation` without affecting the exit code |
| `2` | Usage error, the input could not be opened, or a JSON *document* failed to parse (no profile is emitted; the parse error goes to stderr) |
| `3` | Completed with a non-empty `diagnostics` |
| `4` | Completed with structural truncation — `paths`, `depth`, `variants`, or `records` non-zero, equivalently `truncation.structural_complete: false` — or with diagnostics dropped at `--max-diagnostics` (`truncation.diagnostics` non-zero). Detail caps never fire `4` |
| `5` | The rendered profile exceeded `--max-output-bytes`, or writing stdout failed (e.g. broken pipe) |

`3` takes precedence over `4`. These codes are public interface.

---

## Stability promise

Within `shape-profile.v1`:

- no field is removed or renamed;
- no field changes type or meaning;
- no field changes from optional to always-present;
- exit codes do not change.

Additive fields **may** appear in patch releases. Consumers must therefore
tolerate unknown fields rather than rejecting them. `truncation.structural_complete`
is such a field: consumers that ignore unknown fields are unaffected, and
consumers that read it must tolerate its absence — the deserializer defaults
it to `false`, because an unverified claim of completeness is not a
completeness claim.

A change to any of the above produces `shape-profile.v2`. The
`profile_version` field exists so that this boundary is detectable rather than
discovered by a consumer that silently mis-parses a new shape.

---

## Rust API

The crate is also a library. `Profile` and its nested types implement both
`Serialize` and `Deserialize`, so a profile can be round-tripped and its shape
checked by Rust callers without re-parsing untyped JSON.

```rust
use shapeprint::{Limits, PROFILE_VERSION, profile_json};

let profile = profile_json(std::io::stdin().lock(), "json", Limits::default(), "profile")?;
assert_eq!(profile.profile_version, PROFILE_VERSION);
# Ok::<(), shapeprint::ShapeError>(())
```