#!/usr/bin/env python3
"""profile_to_md — turn a shapeprint profile into a readable spec document.

    shapeprint --mode profile payload.json > profile.json
    tools/profile_to_md.py profile.json --title "Riot match-v5" > SPEC.md
    tools/profile_to_md.py profile.json --grep item --depth 4

WHY THIS EXISTS
    shapeprint answers "what is actually in this JSON" in ~0.2s for a 1 MB
    file, which is exactly the question that otherwise gets answered from
    memory or from a vendor's documentation -- both of which drift from the
    payload. But its output is a 540 KB JSON object, so in practice nobody
    reads it and the knowledge evaporates at the end of the session.

    This is the other half: profile -> a table a human or a model can read,
    with REAL examples drawn from the payload rather than invented ones.

    The failure it prevents is a payload carrying months of event history being
    described as carrying none, because nobody ran a tool against it and the
    documentation said nothing about it. The data was there the whole time.

NOT A RUNTIME DEPENDENCY
    shapeprint itself is a single static binary with no Python dependency.
    This script is an optional companion: the machine-readable profile is the
    product, and a human-readable rendering is a convenience on top of it.

TRUNCATION IS REPORTED, NEVER HIDDEN
    shapeprint is bounded-memory and caps variants, examples and distinct
    values. A spec that silently omits what was capped is worse than no spec,
    so every cap that fired is printed in the header.
"""

import argparse
import json
import sys


def esc(s):
    """Markdown table cells: pipes break the row, newlines break the table."""
    return str(s).replace("|", "\\|").replace("\n", " ").strip()


def load(path):
    with open(path) as fh:
        return json.load(fh)


def depth_of(path):
    """Nesting depth of a JSONPath-ish key. '$' is 0; '[]' is not a level."""
    return path.replace("[]", "").count(".")


def row(path, info, max_examples):
    kind = info.get("kind", "?")
    types = info.get("observed_types") or []
    if len(types) > 1:                      # a union is a finding, not noise
        kind = " \\| ".join(types)

    flags = []
    if info.get("optional"):
        flags.append("optional")
    if info.get("nullable"):
        flags.append("nullable")

    examples, count = [], None
    for variant in (info.get("variants") or {}).values():
        count = variant.get("count", count)
        for ex in (variant.get("examples") or []):
            if len(examples) < max_examples:
                # shapeprint stores examples as JSON text, so strings arrive
                # already quoted. Strip for readability, keep the value.
                examples.append(ex[1:-1] if ex[:1] == '"' and ex[-1:] == '"' else ex)

    distinct = info.get("exact_distinct_values") or 0
    return (
        f"| `{esc(path)}` | {esc(kind)} | {esc(', '.join(flags) or '—')} | "
        f"{esc(count if count is not None else '—')} | {esc(distinct or '—')} | "
        f"{esc(', '.join(f'`{e}`' for e in examples) or '—')} |"
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("profile", help="shapeprint --mode profile output")
    ap.add_argument("--title", default="Structural spec")
    ap.add_argument("--source", default=None,
                    help="what was profiled, recorded in the header as provenance")
    ap.add_argument("--grep", default=None, help="only paths containing this substring")
    ap.add_argument("--depth", type=int, default=None, help="max nesting depth to print")
    ap.add_argument("--max-examples", type=int, default=2)
    args = ap.parse_args()

    prof = load(args.profile)
    paths = prof.get("paths") or {}
    if not paths:
        print("profile has no paths -- wrong mode? use --mode profile", file=sys.stderr)
        return 2

    selected = sorted(
        p for p in paths
        if (args.grep is None or args.grep.lower() in p.lower())
        and (args.depth is None or depth_of(p) <= args.depth)
    )

    print(f"# {args.title}\n")
    print("> **Derived from a real payload by `shapeprint`, not from vendor "
          "documentation.** Regenerate rather than hand-editing:\n>")
    print("> ```bash")
    print(f"> shapeprint --mode profile <payload> > profile.json")
    print(f"> tools/profile_to_md.py profile.json --title {args.title!r}")
    print("> ```\n")
    if args.source:
        print(f"**Source:** `{args.source}`  ")
    print(f"**Profile:** `{prof.get('profile_version')}` · mode `{prof.get('mode')}` · "
          f"`{prof.get('source_kind')}` · records {prof.get('records_processed')}  ")
    print(f"**Paths:** {len(paths)} total, {len(selected)} shown"
          + (f" (grep `{args.grep}`)" if args.grep else "")
          + (f" (depth ≤ {args.depth})" if args.depth is not None else "") + "\n")

    # LAW-6 shaped: a cap that fired is a hole in this document. Say so.
    fired = {k: v for k, v in (prof.get("truncation") or {}).items() if v}
    if fired:
        print("> ⚠️ **Bounded profile — these caps fired, so the table is "
              "incomplete where noted:** "
              + ", ".join(f"`{k}`={v}" for k, v in sorted(fired.items()))
              + ". Raise the matching `--max-*` flag and re-run to see past them.\n")

    print("| path | type | flags | n | distinct | examples |")
    print("|---|---|---|---|---|---|")
    for p in selected:
        print(row(p, paths[p], args.max_examples))
    return 0


if __name__ == "__main__":
    sys.exit(main())
