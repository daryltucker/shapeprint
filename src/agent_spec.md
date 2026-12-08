# AGENT INTERFACE SPECIFICATION: shapeprint
Version: this manual ships inside the binary — it describes the `shapeprint --version` you are running.

## PURPOSE
shapeprint answers "what is actually in this JSON payload?" from the payload itself — every path, its types, optionality, nullability, structural variants, and sample values, emitted as a bounded, deterministic `shape-profile.v1` JSON document — so you never guess a payload's shape again.

## WHEN TO REACH FOR IT
Before you guess a payload's shape from a sample or a vendor doc. Before you write jq against keys you have not seen. Before you trust a schema file that may have drifted three versions ago. shapeprint reads the payload and reports what is there — and reports what it could not capture, so a degraded answer never masquerades as a complete one.

- Unknown record stream? `shapeprint events.jsonl` — the census first, values on request.
- Share the shape, not the data? `shapeprint events.jsonl --mode variants` — structure with zero payload values.
- Just the field names and types? `shapeprint events.jsonl --mode erased` — the smallest useful output.

## CAPABILITIES

### 1. Profiling (default)
- **Action**: Walk a JSON document or JSONL stream; per path record observed types, presence, optionality, nullability, structural variants (fingerprints, counts, sample examples), and distinct-value counts.
- **Usage**: `shapeprint <INPUT>` — a file path, or `-` for stdin (the default; a bare `shapeprint` reads the pipe).
- **Output**: one `shape-profile.v1` JSON document on stdout. Paths are keyed `$.a.b` for objects and `$.tags[]` for array elements. A root array IS the record stream: each element is profiled as a record at `$`.
- **Format**: `--format json|jsonl|auto` (default `auto`). Files are classified by extension (`.jsonl` / `.ndjson` → `jsonl`) then by sniffing the leading bytes. **stdin is not sniffed — it is assumed `jsonl`.** A compact one-line document survives that assumption; a pretty-printed one does not (see TROUBLESHOOTING). Pass `--format` whenever the input is not known to be a record stream.

### 2. The mode ladder (`--mode`)
| Mode | Variants | Examples | Value counts | Use when |
|---|:---:|:---:|:---:|---|
| `profile` (default) | yes | yes | yes | you need real values |
| `variants` | yes | — | — | you need shapes, not payload |
| `erased` | — | — | — | you need the field census only |

The structural fields (`kind`, `observed_types`, `presence`, `nullable`, `optional`) are identical in all three modes; only the detail layers drop. `truncation` is also identical across modes (projection happens after accumulation) — but only structural counters move the exit code (see EXIT-CODE CONTRACT).

### 3. The ten caps — bounded by construction
Every cap has a flag; every cap that fires is reported — most through `truncation` counters, `--max-record-bytes` through `diagnostics`, and `--max-output-bytes` through exit `5` (the profile is refused, not reported in):

| Flag | Default | Bounds |
|---|---|---|
| `--max-paths` | 10000 | distinct paths recorded |
| `--max-depth` | 64 | nesting depth below the root |
| `--max-variants` | 32 | distinct structural variants per path |
| `--max-examples` | 3 | example payloads per variant |
| `--max-example-bytes` | 512 | size of a single example |
| `--max-exact-values` | 256 | distinct scalar values counted per path |
| `--max-records` | unlimited | records processed |
| `--max-record-bytes` | 16 MiB | size of a single record |
| `--max-diagnostics` | 256 | diagnostics retained |
| `--max-output-bytes` | 1000000 | size of the rendered profile |

An unlimited budget echoes in `limits` as `18446744073709551615` (`usize::MAX`): read it as "unlimited", not as a budget.

One honest caveat to "bounded by construction": the caps bound the profile *state*, and every input path is parser-guarded — but the public library recursion (`fingerprint_value`) has no depth cap of its own. Extremely deep nesting (on the order of >50k levels, platform/stack-size dependent) can overflow the stack there. This is unreachable through input: serde_json's parser caps nesting at 127 levels, so the CLI and `profile_json` can never hand the recursion a value deep enough to matter. It is a library consumer's concern only.

### 4. What a profile carries
- `records_seen` / `records_processed` — coverage. A gap means something was skipped; `diagnostics` (rejections, parse failures) or `truncation.records` (budget exhausted) says what. Blank lines inflate `records_seen` and lose nothing.
- `paths` — the census. `presence` is record-scoped; `optional` requires more than one record (a single document is one record, so nothing is optional in it).
- `variants` — structural fingerprints (`object{a:number}`-style; keys sorted, array members sorted) with counts and up to `--max-examples` bounded samples. On a `[]` path, `count` is element visits, not records.
- `limits` — the caps in force for this run, echoed into the profile: a stored profile is interpretable later without its flags.
- `truncation` — one counter per cap that fired, plus `structural_complete` (see EXIT-CODE CONTRACT).
- `diagnostics` — `[{record, message}]` with a 1-based record index: parse failures, oversized records, trailing content. A malformed record never aborts a stream; the run continues and the exit code says so.
- Determinism: the same input produces byte-identical output across runs. Profiles are cacheable, diffable agent-memory artifacts.

## DISCOVERY PROTOCOL
Do not hallucinate the profile schema. Verify it:

1. **Profile a profile.** Run shapeprint on its own output to introspect the contract without reading SCHEMA.md:
   `shapeprint --mode erased profile.json`
   enumerates the document's own fields — `profile_version`, `paths`, `truncation`, … — as a census. Pass the file as an argument (files are sniffed); piping a pretty-printed profile through stdin hits the JSONL assumption (TROUBLESHOOTING). If the rendered output approaches `--max-output-bytes` the run exits `5` — keep `--mode erased`, or raise the cap deliberately.
2. **Read the `limits` echo.** Every profile carries the caps in force. Compare a count against it before trusting it: `exact_distinct_values` equal to `limits.max_exact_values` means "at least that many", not "exactly that many".
3. **Check completeness before trusting.** `.truncation.structural_complete` is `true` iff no structural cap fired. It is not the whole story: records can be lost without moving a structural counter (`--max-record-bytes` rejections, parse failures, and trailing content report through `diagnostics` alone). The full two-half test is in RECIPES.
4. **Check a path before building on it.** `kind: "union"` means several types were seen; `nullable` is independent of `optional`; `count` on a `[]` path counts element visits, not records.

## EXIT-CODE CONTRACT
| Code | Means | What to do |
|---|---|---|
| `0` | Clean: nothing structural or diagnostic was lost | Trust the profile. Detail caps may still be counted in `.truncation` — they bound samples, not structure |
| `2` | Usage error, unreadable input, or a malformed single JSON *document* (no profile emitted) | Fix the invocation or the document; stderr names the parse error |
| `3` | Diagnostics were recorded: parse failures, oversized records, trailing content | Read `.diagnostics`. Malformed *records* in a stream never abort — the run continued |
| `4` | Structural caps fired (`paths` / `depth` / `variants` / `records`), or diagnostics were dropped at `--max-diagnostics` | The structure is PARTIAL — `.truncation.structural_complete` is `false`. Read `.truncation` for which counter moved |
| `5` | The rendered profile exceeded `--max-output-bytes`, or stdout could not be written | stdout may hold a truncated, INVALID prefix. Check the exit code BEFORE parsing stdout |

- `3` takes precedence over `4`.
- **Detail caps never move the exit code.** `examples` (example slots full, or a sample discarded for size) and `exact_values` (distinct-value budget hit) are counted in `.truncation` but are not structural loss. A run whose structure is 100% captured exits `0` even when `truncation.examples` runs into the thousands — slots fill per *visit*, and an array-element path is visited once per element, so the counter grows with visits, not records. Conversely, exit `0` does not promise uncapped samples: read `.truncation` if sample completeness matters.
- **The branching signal**: `.truncation.structural_complete` — `true` iff `paths`, `depth`, `variants`, and `records` are all zero. The exit code is its fast path; the boolean is what you store and diff.

## TOKEN-ECONOMY MINDSET
Your context window is the budget. Spend it on structure, not on bulk.

1. **Start cheap, escalate deliberately.** `--mode erased` first (field census); `variants` when you need shapes; `profile` when you need values.
2. **Output scales with structure, not volume.** A 100,000-record, 9 MB stream produced a 9 KB profile (2.3 KB erased). A big file is not a big profile; a shape-diverse file is.
3. **A wide census is the usual cause of exit `5`.** Recover by dropping a mode rung or lowering `--max-paths` — not by reflexively raising `--max-output-bytes`, which spends the context you were trying to save.
4. **Cache and diff.** Byte-identical determinism makes profiles storeable: profile once, compare later, re-profile only on change.
5. **The privacy ladder is real.** `variants` and `erased` carry zero payload values (verified by grep over real payloads): share those rungs when the shape matters and the data must not travel. `profile` carries real samples — treat its output as sensitive.

## RECIPES

### Profile a stream
```bash
shapeprint events.jsonl > profile.json
```

### The completeness check (two halves)
Structural completeness AND nothing rejected — plus the coverage ratio:
```bash
jq -c '{complete: (.truncation.structural_complete
               and (.truncation.diagnostics == 0)
               and (.diagnostics | length) == 0),
        coverage: "\(.records_processed)/\(.records_seen)"}' profile.json
```
`complete: true` means no structural cap fired (`structural_complete` is the binary's own answer to that half), nothing was rejected or failed to parse, and no diagnostics were dropped at `--max-diagnostics` — the one case where the list itself can be empty despite losses. A coverage gap alongside `complete: true` is blank lines — counted in `records_seen`, carrying no record — not loss.

### Which structural cap fired
```bash
jq '.truncation | {paths, depth, variants, records}' profile.json
```

### Is the structure complete? (single signal)
```bash
jq '.truncation.structural_complete' profile.json
```

### Optional fields, unions, enums
```bash
jq '.paths | to_entries[] | select(.value.optional) | .key' profile.json
jq '.paths["$.score"] | {kind, observed_types, nullable}' profile.json
jq '.paths["$.level"].exact_distinct_values' profile.json
```
An enum-shaped path reports its cardinality in `exact_distinct_values`; the sample values themselves are in `variants[...].examples` (bounded — see TROUBLESHOOTING for the silent cap).

### The record-shape census
```bash
jq '.paths["$"].variants | keys' profile.json
```

### Pair with vecq — code structure beside data structure
vecq profiles what the code does; shapeprint profiles what the data holds. The handoff:
```bash
vecq --convert file.json | shapeprint --format json -
vecq SCHEMA.md -q '.headers[] | .content'
```
Pass `--format json` on the shapeprint leg: a pretty-printed intermediate piped through stdin would hit the JSONL assumption above.

### Introspect a profile's own schema
```bash
shapeprint --mode erased profile.json
```

## TROUBLESHOOTING

### "N/M records failed" but your data looks fine
You piped a pretty-printed document to stdin. stdin is assumed JSONL (it cannot be sniffed without consuming it); every line boundary became a bogus record, and the diagnostics blame the *content*. The tool names the assumption on stderr when the assumed format fails most records (`N/M records failed; stdin is assumed JSONL — piping a single document? use --format json`). The fix is `--format json`, or pass the file as an argument (files are sniffed). A compact one-line document survives the assumption; a pretty-printed one does not — and a stray line that happens to be valid JSON alone can yield a near-empty profile built from a fragment. Do not build conclusions on it.

### Exit `4` — structural loss, and nothing else
It means the structural census is partial (`.truncation.structural_complete: false`): a `paths` / `depth` / `variants` / `records` cap fired, or diagnostics were dropped at `--max-diagnostics`. Two mistakes to avoid:

- Treating it as detail-cap noise to ignore ("it's just examples filling up") — no: detail caps never produce exit `4`. If you see `4`, read `.truncation`; structure was capped.
- Treating it as total loss — no: often a single cap fired, most commonly `variants` at `$` on a shape-diverse stream (more than `--max-variants` record shapes). Read which counter moved; the rest of the census stands as reported.

### Exit `0` — what it does not mean
It does not mean no caps fired. Example slots and the distinct-value budget are detail caps: a long stream exits `0` with `truncation.examples` in the thousands, because slots fill per *visit* and array-element paths are visited once per element. Structure and diagnostics are complete; samples are bounded. Read `.truncation` if you need sample completeness.

### You parsed stdout and got invalid JSON
Exit `5` can leave a truncated prefix: the output cap stops the writer mid-serialization, and the bytes written before the stop are already on the pipe. Check the exit status BEFORE parsing stdout; treat any non-zero exit as "no usable profile". Remedies: raise `--max-output-bytes`, lower `--max-paths`, or use `--mode erased` / `--mode variants`. Exit `5` also means a broken pipe — the stderr message distinguishes them.

### `count` on a `[]` path looks like too many records
`count` is the occurrence count of that fingerprint. On a `[]` path one record contributes one visit per array element, so `count` is element visits, not records. `presence` stays record-scoped. Do not compute record frequency from `count` on array paths.

### `exact_distinct_values` looks suspiciously round
The cap is silent: a path reporting exactly `limits.max_exact_values` means "at least that many". There is no per-path capped flag — compare against the `limits` echo. Also: `null` is not a distinct value, so `0` with `kind: "null"` means "always null", not "never populated".

### Getting help
- `shapeprint --help` — flags, defaults, exit codes
- `shapeprint man --agent` — this document
- `SCHEMA.md` — the normative `shape-profile.v1` contract
- `README.md` — human surface: install, modes, limitations