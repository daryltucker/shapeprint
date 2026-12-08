use clap::{Parser, ValueEnum};
use shapeprint::{Limits, profile_json};
use std::fs::File;
use std::io::{self, Write};

/// Exit-code contract.
///
/// A run that dropped records or hit a cap is a *partial* result, not a
/// successful one. Callers must be able to tell the two apart without parsing
/// the profile, so the status is derived from the profile's own `diagnostics`
/// and `truncation` fields rather than from whether the process happened to
/// finish. These codes are public interface; they are also listed in `--help`
/// and SCHEMA.md, and changing one is a breaking change.
///
/// Exit `4` fires on STRUCTURAL loss only: the `paths`/`depth`/`variants`/`records`
/// counters, plus the
/// dropped-diagnostics retention counter. Detail caps — `examples` slots
/// filling, the `exact_values` budget hitting — bound payload *samples*, not
/// structure; firing `4` on them made the code cry wolf on ordinary input (a
/// five-record stream with 100% captured structure exited `4`) and broke the
/// promise above. They are counted in `truncation` and readable there; they
/// do not move the exit code. `truncation.structural_complete` is the
/// machine-readable form of the same check.
mod exit {
    /// Completed cleanly: no diagnostics, no structural truncation. Detail caps
    /// (`examples`, `exact_values`) may be counted in `truncation` without
    /// moving the exit code — they bound samples, not structure.
    pub const CLEAN: i32 = 0;
    /// Usage error, or the input could not be read at all.
    pub const USAGE: i32 = 2;
    /// Completed, but diagnostics were recorded (see `diagnostics`).
    pub const DIAGNOSTICS: i32 = 3;
    /// Completed, but structural caps fired, or diagnostics were dropped at
    /// `--max-diagnostics` (see `truncation`).
    pub const TRUNCATED: i32 = 4;
    /// The rendered profile exceeded `--max-output-bytes`.
    pub const OUTPUT_LIMIT: i32 = 5;
}

#[derive(Parser, Debug)]
#[command(
    name = "shapeprint",
    version,
    about = "Bounded-memory JSON/JSONL structural profiler",
    long_about = "Profile arbitrary JSON or JSONL into a bounded, loss-aware structural \
                  description: every path, its observed types, optionality, nullability, \
                  structural variants, distinct-value counts and real examples.\n\n\
                  Every configured cap is reported — in truncation, in diagnostics, or via \
                  the exit code. Nothing that was capped is ever dropped silently.",
    after_help = "EXIT CODES:\n  \
                  0  clean: nothing structural or diagnostic was lost\n  \
                  2  usage error, input unreadable, or malformed JSON document\n  \
                  3  completed, but diagnostics were recorded (parse failures,\n     \
                  oversized records, trailing content)\n  \
                  4  completed, but structural caps fired or diagnostics were\n     \
                  dropped; see .truncation\n  \
                  5  rendered profile exceeded --max-output-bytes, or stdout\n     \
                  could not be written\n\n\
                  EXAMPLES:\n  \
                  shapeprint match.json > match.profile.json\n  \
                  shapeprint events.jsonl --mode erased\n  \
                  cat events.jsonl | shapeprint -            # stdin is assumed JSONL\n  \
                  shapeprint --format json -                 # force document parsing\n  \
                  shapeprint man --agent                     # agent interface spec\n  \
                  shapeprint --help\n\n\
                  Output contract: SCHEMA.md (shape-profile.v1).\n  \
                  Discover a profile's schema without reading docs:\n  \
                  shapeprint profile.json"
)]
struct Cli {
    /// Embedded manual. `man --agent` prints the agent interface
    /// specification — PURPOSE, discovery protocol, exit-code contract,
    /// recipes, troubleshooting.
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Input file, or `-` for stdin (the default).
    #[arg(value_name = "INPUT", default_value = "-")]
    input: String,

    /// Input encoding. `auto` sniffs the content, not just the file extension.
    #[arg(long, value_enum, default_value_t = Format::Auto)]
    format: Format,

    /// How much detail to retain per path.
    ///
    /// `profile` — variants + examples + distinct-value counts
    ///
    /// `variants` — structural fingerprints + counts, no payload values
    ///
    /// `erased` — no variants, no examples, no value counts
    #[arg(long, value_enum, default_value_t = Mode::Profile)]
    mode: Mode,

    /// Stop recording new paths past this many distinct paths.
    #[arg(long, default_value_t = 10_000)]
    max_paths: usize,

    /// Descend no deeper than this many levels below the root.
    #[arg(long, default_value_t = 64)]
    max_depth: usize,

    /// Retain at most this many distinct structural variants per path.
    #[arg(long, default_value_t = 32)]
    max_variants: usize,

    /// Retain at most this many example payloads per variant.
    #[arg(long, default_value_t = 3)]
    max_examples: usize,

    /// Discard any single example larger than this many bytes.
    #[arg(long, default_value_t = 512)]
    max_example_bytes: usize,

    /// Count at most this many exact distinct scalar values per path.
    #[arg(long, default_value_t = 256)]
    max_exact_values: usize,

    /// Stop after this many records (JSONL lines, or root-array elements).
    /// Unlimited by default.
    #[arg(long, default_value_t = usize::MAX, hide_default_value = true)]
    max_records: usize,

    /// Reject any single JSONL record larger than this many bytes.
    #[arg(long, default_value_t = 16 * 1024 * 1024)]
    max_record_bytes: usize,

    /// Retain at most this many parse diagnostics; the rest are counted only.
    #[arg(long, default_value_t = 256)]
    max_diagnostics: usize,

    /// Fail with exit code 5 rather than emit a profile larger than this.
    #[arg(long, default_value_t = 1_000_000)]
    max_output_bytes: usize,
}

/// Subcommands. `man` mirrors the `vecq man --agent` idiom: agents trained on
/// vecq reach for a manual subcommand first. Matching `man` before any input
/// handling means a file named `man` is still profileable as `./man`; only the
/// bare token is reserved, the same trade vecq makes.
#[derive(clap::Subcommand, Debug)]
enum Cmd {
    /// Print the embedded manual
    Man {
        /// Print the agent interface specification
        #[arg(long)]
        agent: bool,
    },
}

/// The embedded agent manual. Shipped as a file next to the source so it can
/// be reviewed, diffed, and tested like any other source, and embedded
/// verbatim at compile time: `shapeprint man --agent` prints exactly this
/// text, from the binary that describes itself. Single source of truth.
const AGENT_SPEC: &str = include_str!("agent_spec.md");

fn print_manual(agent: bool) {
    if agent {
        print!("{AGENT_SPEC}");
        return;
    }
    // shapeprint ships one embedded manual — the agent interface spec. The
    // human surface lives in the repository (README.md, SCHEMA.md); pointing
    // there is more honest than embedding a second copy that can drift from
    // the binary's voice.
    println!("shapeprint embeds one manual: the agent interface specification.");
    println!();
    println!("  shapeprint man --agent    the agent-facing specification (complete, current)");
    println!();
    println!("The human surface lives in the repository:");
    println!("  README.md   install, flags, modes, limitations");
    println!("  SCHEMA.md   the shape-profile.v1 output contract (normative)");
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Format {
    Auto,
    Json,
    Jsonl,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Mode {
    Profile,
    Erased,
    Variants,
}

/// Counts bytes on the way out and refuses to exceed a ceiling.
///
/// Rendering the profile to a `Vec` and measuring it afterwards would allocate
/// the whole document before the cap could reject it, so the cap would bound
/// nothing. Streaming through this adapter makes `--max-output-bytes` a real
/// bound on resident memory: the process stops at the ceiling rather than after
/// it.
struct CappedWriter<W: Write> {
    inner: W,
    cap: usize,
    written: usize,
}

impl<W: Write> Write for CappedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let would_be = self.written.saturating_add(buf.len());
        if would_be > self.cap {
            return Err(io::Error::other(format!(
                "profile output exceeds --max-output-bytes ({} > {})",
                would_be, self.cap
            )));
        }
        self.written += buf.len();
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn main() {
    // Exit codes are decided from the *profile*, not from whether the process
    // happened to succeed. See the `exit` module for the contract.
    let cli = Cli::parse();

    // The manual is documentation, not a profile: no truncation, no exit-code
    // contract beyond success. Matched before any input handling so `shapeprint
    // man` never tries to open a file named "man".
    if let Some(Cmd::Man { agent }) = cli.command {
        print_manual(agent);
        std::process::exit(exit::CLEAN);
    }

    let format = resolve_format(&cli);
    let limits = Limits {
        max_paths: cli.max_paths,
        max_depth: cli.max_depth,
        max_variants: cli.max_variants,
        max_examples: cli.max_examples,
        max_example_bytes: cli.max_example_bytes,
        max_exact_values: cli.max_exact_values,
        max_records: cli.max_records,
        max_record_bytes: cli.max_record_bytes,
        max_diagnostics: cli.max_diagnostics,
        max_output_bytes: cli.max_output_bytes,
    };

    let profile = if cli.input == "-" {
        profile_json(
            io::stdin().lock(),
            format,
            limits.clone(),
            mode_name(cli.mode),
        )
    } else {
        File::open(&cli.input)
            .map_err(|e| usage(format!("{}: {e}", cli.input)))
            .and_then(|file| profile_json(file, format, limits.clone(), mode_name(cli.mode)))
    };
    let profile = match profile {
        Ok(profile) => profile,
        Err(error) => {
            // A malformed JSON document is a data problem, not a usage problem,
            // but there is no partial profile to emit — report it cleanly instead
            // of Rust's `Debug` rendering (`Json(Error("...", line: 1, col: 8))`).
            eprintln!("shapeprint: {error}");
            std::process::exit(exit::USAGE);
        }
    };

    // Name the stdin assumption at the moment it misleads. When
    // `--format` was not given, stdin is assumed JSONL; when most records then
    // fail, the diagnostics blame the *content* and an agent will "fix" valid
    // data — a pretty-printed document piped to stdin yields bogus per-line
    // records, sometimes even a near-empty profile built from a stray fragment.
    // The hint costs nothing when the assumption was right (the failure rate
    // stays low) and redirects exactly when it was wrong. Emitted before
    // rendering so it accompanies the run even when the output cap fires.
    if cli.input == "-" && matches!(cli.format, Format::Auto) && profile.records_seen >= 2 {
        let failed = profile.diagnostics.len();
        if failed * 2 > profile.records_seen {
            eprintln!(
                "shapeprint: {failed}/{} records failed; stdin is assumed JSONL \
                 — piping a single document? use --format json",
                profile.records_seen
            );
        }
    }

    // Render through the capped writer so the ceiling is enforced while
    // streaming, not after the fact.
    let stdout = io::stdout();
    let mut capped = CappedWriter {
        inner: stdout.lock(),
        cap: limits.max_output_bytes,
        written: 0,
    };
    if let Err(error) = write_profile(&mut capped, &profile) {
        eprintln!("shapeprint: {error}");
        std::process::exit(exit::OUTPUT_LIMIT);
    }
    if let Err(error) = capped.flush() {
        eprintln!("shapeprint: {error}");
        std::process::exit(exit::OUTPUT_LIMIT);
    }

    std::process::exit(status_code(&profile));
}

/// Resolves `--format auto`: extension first, then content.
///
/// Detection on the extension alone is wrong for the two most common
/// invocations — stdin has no extension, and plenty of record streams are named
/// `.txt`, `.log`, or downloaded blobs. Guessing `json` in either case
/// under-reports every record after the first while still exiting successfully,
/// which is the worst possible failure shape: it looks like it worked. Sniffing
/// the leading bytes removes the need for the caller to declare the format.
fn resolve_format(cli: &Cli) -> &'static str {
    match cli.format {
        Format::Json => "json",
        Format::Jsonl => "jsonl",
        Format::Auto => {
            if cli.input.ends_with(".jsonl") || cli.input.ends_with(".ndjson") {
                return "jsonl";
            }
            if cli.input == "-" {
                return sniff_stdin();
            }
            match read_prefix(&cli.input) {
                Some(prefix) => sniff(&prefix),
                // Unreadable: fall back to the extension guess; the open will
                // fail with a proper message a moment later.
                None => "json",
            }
        }
    }
}

/// Classifies a leading slice of the input as `jsonl` or `json`.
///
/// A single JSON document is grammatically a valid single-record JSONL file, so
/// the two are not symmetric — reading a document as JSONL under-reports it,
/// while reading a record stream as JSON would discard all but the first
/// record. The discriminating signal is therefore whether the root value
/// closes within the prefix: if it does, the input is a document; if the prefix
/// instead ends at a record boundary with the value still open or a newline
/// already seen at depth zero, it is a stream.
fn sniff(prefix: &str) -> &'static str {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in prefix.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    // Root value closed inside the prefix: single document.
                    return "json";
                }
            }
            // A newline at depth zero means the root value ended on an earlier
            // line, so more records follow.
            b'\n' if depth == 0 => return "jsonl",
            _ => {}
        }
    }
    // No closing bracket in the prefix: assume a document and let the parser
    // report a real error rather than silently treating it as one record.
    "json"
}

fn sniff_stdin() -> &'static str {
    // stdin cannot be sniffed without consuming it, and the profiler needs the
    // bytes it would consume. Default to `jsonl`: that grammar accepts a single
    // document as one record as well as a full stream, so guessing this way
    // degrades gracefully, whereas guessing `json` would silently discard every
    // record after the first. Callers who need certainty pass `--format`.
    //
    // "Degrades gracefully" has a limit: a pretty-printed document does not
    // survive it (every line boundary becomes a bogus record). The hint in
    // `main` names this assumption on stderr when most records fail, so the
    // diagnostics never blame the content alone.
    "jsonl"
}

fn read_prefix(path: &str) -> Option<String> {
    use std::io::Read as _;
    let mut file = File::open(path).ok()?;
    let mut buffer = vec![0u8; 64 * 1024];
    let count = file.read(&mut buffer).ok()?;
    buffer.truncate(count);
    Some(String::from_utf8_lossy(&buffer).into_owned())
}

fn write_profile<W: Write>(out: &mut W, profile: &shapeprint::Profile) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut *out, profile)?;
    out.write_all(b"\n")
}

fn status_code(profile: &shapeprint::Profile) -> i32 {
    if !profile.diagnostics.is_empty() {
        return exit::DIAGNOSTICS;
    }
    let t = &profile.truncation;
    // Exit 4 means STRUCTURAL loss: the profile is a partial description of the
    // input's shape. The detail caps (`examples` slots full, `exact_values`
    // budget hit) bound payload samples, not structure — firing 4 on them made
    // the code cry wolf on ordinary input and broke the "exit codes tell the
    // truth" promise. They are counted
    // in `truncation` and readable there; they do not move the exit code.
    // `t.structural_complete` is the machine-readable form of the check below.
    //
    // The `diagnostics` retention counter is included although it is neither a
    // structural nor a detail cap: it counts diagnostics DROPPED at
    // `--max-diagnostics` — information about lost records that the `diagnostics`
    // list no longer shows. At `--max-diagnostics 0` the list can be empty
    // while records were rejected; without this term that run would exit 0,
    // "clean" over total loss. (At any positive cap the list is full whenever
    // the counter moves, so exit 3 already fires — this term only matters in
    // that one edge, and there it is the whole truth.)
    if t.paths > 0 || t.depth > 0 || t.variants > 0 || t.records > 0 || t.diagnostics > 0 {
        return exit::TRUNCATED;
    }
    exit::CLEAN
}

fn usage(message: String) -> shapeprint::ShapeError {
    shapeprint::ShapeError::Io(io::Error::other(message))
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Profile => "profile",
        Mode::Erased => "erased",
        Mode::Variants => "variants",
    }
}
