# shapeprint

**Bounded-memory JSON/JSONL structural profiler.**

You have a JSON payload. You want to know what is actually in it — every path,
its types, which fields are optional, which are null, how many distinct shapes
exist, what the real values look like — without loading the whole thing into
memory and without guessing from vendor documentation.

`shapeprint` answers that from the payload itself.

```console
$ shapeprint match.json > match.profile.json
$ cat match.profile.json
```

One static binary. No runtime, no dependencies, no config.

---

## Why

The question "what is actually in this JSON?" gets answered from memory, or
from a vendor's documentation, or from a schema file that drifted three
versions ago. All three are worse than reading the payload.

The failure this prevents is mundane and expensive: a payload carrying months
of item-purchase history gets described as having none, because nobody ran a
tool against it and the documentation said nothing about it. The data was
there the whole time.

`shapeprint` is the answer to *"ask the payload, not the docs."*

---

## Install

### Release binary

Grab the static Linux x86-64 binary from
[releases](https://github.com/daryltucker/shapeprint/releases) and put it on
your `PATH`:

```bash
install -Dm755 shapeprint-linux-x86_64-musl ~/.local/bin/shapeprint
```

It is statically linked: no glibc, no runtime, nothing to install alongside it.

### Cargo

```bash
cargo install --git https://github.com/daryltucker/shapeprint
```

### From source

Rust 1.85 or newer, no other prerequisites:

```bash
cargo build --release
```

### Library

```toml
[dependencies]
shapeprint = { git = "https://github.com/daryltucker/shapeprint" }
```

---

## Use

```bash
# a JSON document
shapeprint match.json

# a record stream
shapeprint events.jsonl

# from a pipe — stdin is assumed to be jsonl (it cannot be sniffed without
# consuming it; see Limitations); pass --format if you need certainty
cat events.jsonl | shapeprint -

# structure without any payload values
shapeprint events.jsonl --mode variants

# no structure, no examples, no values — just the field census
shapeprint events.jsonl --mode erased
```

### Input & format detection

```text
Usage: shapeprint [OPTIONS] [INPUT] [COMMAND]
```

`INPUT` is a file path or `-` for stdin; **stdin is the default**, so a bare
`shapeprint` with no arguments reads a stream from the pipe.

`--format` selects how the input is parsed: `json` (one document), `jsonl`
(one record per line), or `auto` (the default). Under `auto`, files are
classified by extension first (`.jsonl` / `.ndjson` → `jsonl`), then by
sniffing the leading bytes — a root value that closes inside the prefix is a
document, a record boundary or depth-zero newline means a stream. Stdin has no
extension and cannot be sniffed without consuming it, so it is assumed to be
`jsonl`. That assumption degrades gracefully for a **compact** document — the
JSONL grammar accepts one line as one record — and **not** for a pretty-printed
one. Each line is attempted as a record on its own, so piping a 14-line
`match.json` through the §Use idiom yields `records_seen: 14`,
`records_processed: 1`, 13 parse diagnostics that blame the *content*, four
phantom paths, and exit `3`. Stderr names the assumption when the assumed
format fails most records (`N/M records failed; stdin is assumed JSONL —
piping a single document? use --format json`), so the trap announces itself at
the moment of failure instead of blaming the data alone. Pass `--format`
whenever the input is not known to be JSONL; `--format json` is the remedy,
and it produces the same profile the file argument would.

`--mode` selects the detail retained per path: `profile` (default — variants,
examples, distinct-value counts), `variants` (fingerprints and counts, no
payload values), or `erased` (field census only). See [Modes](#modes).

### Output

```json
{
  "profile_version": "shape-profile.v1",
  "mode": "profile",
  "source_kind": "jsonl",
  "records_seen": 3,
  "records_processed": 3,
  "paths": {
    "$.id": {
      "kind": "string",
      "observed_types": ["string"],
      "presence": 3,
      "nullable": false,
      "optional": false,
      "variants": {
        "string": { "count": 3, "examples": ["\"abc\"", "\"def\""] }
      },
      "exact_distinct_values": 2
    }
  },
  "limits":   { "max_paths": 10000, "max_depth": 64, "...": "..." },
  "truncation": {
    "paths": 0, "depth": 0, "variants": 0, "examples": 0,
    "exact_values": 0, "records": 0, "diagnostics": 0,
    "output_bytes": 0, "structural_complete": true
  },
  "diagnostics": []
}
```

Paths use `.` for objects and `[]` for arrays. A root array is the record
stream: each element is profiled as a record at `$`.

| Field | Meaning |
|---|---|
| `presence` | records in which this path appeared |
| `optional` | present in some records but not all (requires >1 record — see Limitations) |
| `nullable` | `null` was observed at this path |
| `variants` | distinct structural fingerprints, with counts and sample examples (bounded — see Limitations) |
| `exact_distinct_values` | distinct scalar values observed, up to `--max-exact-values` |

The full output contract is in [SCHEMA.md](SCHEMA.md).

---

## Agent interface

The binary embeds its own agent-facing specification — PURPOSE, discovery
protocol, exit-code contract, token-economy ladder, recipes, troubleshooting —
written to an agent as audience, not to a human reading over one:

```bash
shapeprint man --agent
```

`shapeprint man` without the flag points at the spec and at
[SCHEMA.md](SCHEMA.md) — the same two-way manual split as the sister tool
`vecq`.

---

## Nothing is dropped silently

This is the point of the tool, so it is enforced rather than promised.

**Every cap that fires is reported** — in `truncation`, in `diagnostics`
(`--max-record-bytes`), or via the exit code (`--max-output-bytes`: the profile
is refused, not reported in). A spec that silently omits what was capped is
worse than no spec, because it reads as complete.

**A malformed record does not abort the run.** Inside a JSONL stream it is
recorded in `diagnostics` and processing continues. (A single JSON *document*
that fails to parse is the exception — there is no partial profile to emit, so
it exits `2` with the parse error on stderr; see Limitations.)

**Trailing content is reported.** A record stream misread as a document
produces a diagnostic rather than a short, successful-looking profile.

**The exit code tells you what happened.**

| Code | Meaning |
|---|---|
| `0` | clean — nothing structural or diagnostic was lost (detail caps may still be counted in `.truncation`) |
| `2` | usage error, input unreadable, or the input is a malformed JSON *document* (no profile is emitted; see the note below) |
| `3` | completed, but diagnostics were recorded (parse failures, oversized records, or trailing content) |
| `4` | completed, but structural caps fired — `.truncation.structural_complete` is `false` — or diagnostics were dropped at `--max-diagnostics` |
| `5` | the rendered profile exceeded `--max-output-bytes`, or stdout could not be written (e.g. broken pipe) |

Malformed *records* inside a JSONL stream never abort the run — they are
recorded in `diagnostics` (exit `3`). A malformed single JSON *document* has no
partial profile to emit, so it exits `2` with the parse error on stderr.

So a pipeline can check whether anything was lost:

```bash
shapeprint events.jsonl > profile.json
case $? in
  0) echo "complete" ;;
  3) echo "diagnostics — see .diagnostics" ;;
  4) echo "structural caps fired — see .truncation" ;;
  *) echo "failed — check exit $?" ;;
esac
```

The converse caveat matters just as much: **exit `0` does not mean no caps
fired.** The `examples` and `exact_values` counters are *detail* caps — they
bound payload samples, not structure — and they never move the exit code. A
perfectly captured structure exits `0` even when `truncation.examples` runs
into the thousands, because example slots fill per *visit* (an array-element
path is visited once per element per record) and long streams outlast three
slots per variant. Read `.truncation` when sample completeness matters; only
`paths`, `depth`, `variants`, and `records` — equivalently,
`truncation.structural_complete: false` — mean the structural census itself is
partial:

```bash
jq '.truncation | {paths, depth, variants, records}' profile.json
```

The converse is the trap, and the check above does not cover it: **records can
be lost without moving any structural counter.** `--max-record-bytes`
rejections, parse failures, and trailing content are reported through
`diagnostics` alone. Measured: a stream where all 20 records exceed
`--max-record-bytes` gives `records_seen: 20`, `records_processed: 0`, 20
diagnostics, and *every* truncation counter zero — the check above returns all
zeros and reads as "complete" over an empty profile.

So the completeness test has two halves:

```bash
jq -c '{complete: (.truncation.structural_complete
               and (.truncation.diagnostics == 0)
               and (.diagnostics | length) == 0),
        coverage: "\(.records_processed)/\(.records_seen)"}' profile.json
```

`complete: true` means no structural cap fired (`structural_complete` is the
binary's own answer to that half), nothing was rejected or failed to parse, and
no diagnostics were dropped at `--max-diagnostics` — the one case where the list
itself can be empty despite losses. `coverage` is the raw record ratio: a gap
alongside `complete: true` is blank lines — counted in `records_seen`, carrying
no record, producing no diagnostic — not loss.

---

## Bounded by construction

Ten caps, each with a flag. Seven are counted in `truncation` when they fire;
`--max-record-bytes` reports through `diagnostics`, and `--max-output-bytes`
reports through the exit code (`5`) — the profile itself is refused rather than
reported in:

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
| `--max-output-bytes` | 1,000,000 bytes | size of the rendered profile |

Input is streamed. The reader holds only the current record; peak memory
tracks the largest single entry plus the bounded profile state above, not the
size of the input file. `--max-output-bytes` is enforced *while* serializing,
so an oversized profile is stopped rather than built and discarded — though
"stopped" means the bytes written before the stop are already on stdout, and
they are not valid JSON (see Limitations).

---

## Modes

A ladder of detail. Each step drops the layer most likely to carry payload
content.

| Mode | Variants | Examples | Value counts |
|---|:---:|:---:|:---:|
| `profile` | ✅ | ✅ | ✅ |
| `variants` | ✅ | — | — |
| `erased` | — | — | — |

`variants` is the useful setting for sharing a shape description without
republishing the data it came from.

---

## Optional: a human-readable rendering

`tools/profile_to_md.py` turns a `profile`-mode profile into a markdown spec —
paths, types, optionality and real examples in a table — for the reader who will
not parse JSON to find out what is in their data. It is an optional companion,
**not** a runtime dependency: the binary stays one static file with no Python
requirement, and the machine-readable profile remains the product.

```bash
shapeprint --mode profile payload.json > profile.json
tools/profile_to_md.py profile.json --title "Riot match-v5" > SPEC.md
tools/profile_to_md.py profile.json --grep item --depth 4
```

Flags: `--title`, `--source`, `--grep <substring>` (only matching paths),
`--depth <n>`, `--max-examples <n>` (default 2). Run it with no arguments for
the full list.

The rendering opens with a header listing every cap that fired. Read that header
against the detail-vs-structural distinction above: a non-zero `examples` or
`exact_values` does **not** mean the table is structurally incomplete — only
`paths`, `depth`, `variants` and `records` mean that.

---

## Limitations

Stated here rather than discovered later:

- **`optional` requires more than one record.** Presence is counted per record,
  so a single JSON *document* is one record and every path reports
  `optional: false`. Use a record stream, or an array, if you want optionality
  inference. Nullability and variant analysis work on single documents.
- **A single JSON document's root object gets no whole-object fingerprint.** One
  document has exactly one whole-object shape, so that fingerprint would be
  tautological; the per-key census is where the signal is. In record streams
  (JSONL lines, root-array elements) `$` *does* carry one fingerprint per record
  shape.
- **Stored examples are samples, not payloads.** Three of the bounds below
  belong to no flag at all: strings truncate to 128 characters (`…` appended),
  arrays/objects to 16 entries, nesting to depth 8 — unconditionally, in every
  mode. Measured: `--max-examples 1`, `--max-examples 10`, and a raised
  `--max-example-bytes` all store the same 129-character sample. What the flags
  do control: `--max-examples` sets how many samples per variant are kept, and
  `--max-example-bytes` discards a sample whose encoding still exceeds it
  (counted in `truncation.examples`) rather than truncating it to fit.
- **Format detection on stdin assumes `jsonl`.** stdin cannot be sniffed
  without consuming it. That grammar accepts a *compact*, single-line document
  as one record and degrades gracefully there. A pretty-printed document does
  **not** survive it — every line boundary becomes a bogus record — so pass
  `--format` if you need certainty. See
  [Input & format detection](#input--format-detection) for the measured failure
  mode.
- **Exit `0` does not mean no caps fired.** The
  `examples` counter counts every observation whose example slot was already
  full (default: 3 per variant, and slots fill per *visit* — an array-element
  path is visited once per element per record), and `exact_values` counts every
  path past 256 distinct scalars. Neither is structural loss, and neither moves
  the exit code: a long stream with fully captured structure exits `0` with
  those counters in the thousands. Read `.truncation` if sample completeness
  matters. This holds in every mode, including `erased`, which still counts
  examples it never stores.
- **A malformed JSON *document* aborts with exit `2`.** The "malformed records
  never abort" guarantee covers records inside a JSONL stream; a single document
  that fails to parse has no partial profile to emit, so the parse error goes to
  stderr and the exit code is `2`.
- **Exit `5` can mean a broken pipe.** Any stdout write failure — including a
  downstream reader hanging up — exits `5`, the same code as an exceeded
  `--max-output-bytes`. The stderr message distinguishes them.
- **Exit `5` can leave a truncated prefix on stdout.** Because the cap stops the
  writer mid-serialization, the bytes emitted before the stop are already in the
  pipe. Measured: `--max-output-bytes 5000` on a 100-record stream leaves 4,999
  bytes of unparseable JSON on stdout, with
  `shapeprint: profile output exceeds --max-output-bytes (5001 > 5000)` on
  stderr. Check the exit status **before** parsing stdout, and treat any
  non-zero exit as "no usable profile". The remedy the message does not name:
  raise `--max-output-bytes`, lower `--max-paths`, or use `--mode erased` /
  `--mode variants` — a wide census in `profile` mode is the usual cause.
- **Extremely deep nesting (>50k levels) can overflow the stack — library API
  only, never through input.** The public `fingerprint_value` recursion has no
  depth cap of its own: a `serde_json::Value` built programmatically and nested
  past roughly 50k levels (threshold is platform/stack-size dependent — a
  hand-built 200,000-deep chain was measured to overflow an 8 MiB stack) can
  overflow it. This is unreachable through the tool: serde_json's parser caps
  nesting at 127 levels, so the CLI and `profile_json` can never hand the
  recursion a value deep enough to matter. It is a library consumer's concern
  only — a deep `Value` built by hand and passed to `fingerprint_value`.

---

## License

MIT — see [LICENSE](LICENSE).