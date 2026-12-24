//! `parity-gen`: the generated cases, printed.
//!
//! ```text
//! parity-gen list [--seed N]
//!     one line per shape of the catalogue: id, tier, participants,
//!     comments, density in parts per million (tab-separated)
//! parity-gen case <shape> [--seed N] [--participants N] [--comments N] [--density-ppm N]
//!     the case file on standard output (`polis-parity-case/1`)
//! parity-gen sums [--seed N]
//!     the SHA256SUMS lines of every short case's file, `<id>.json`, by id
//! ```
//!
//! It reads only its arguments and writes only to standard output (and a
//! message to standard error when it refuses); whoever runs it puts the
//! bytes in a file. The same arguments always print the same bytes.

use std::io::Write;
use std::process::ExitCode;

use polis_math_parity::case::Tier;
use polis_math_parity::generate::{DEFAULT_SEED, Shape, Spec, catalogue};
use polis_math_parity::sha256_hex;

const USAGE: &str = "usage:
  parity-gen list [--seed N]
  parity-gen case <shape> [--seed N] [--participants N] [--comments N] [--density-ppm N]
  parity-gen sums [--seed N]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(text) => {
            let mut out = std::io::stdout().lock();
            if out
                .write_all(text.as_bytes())
                .and_then(|()| out.flush())
                .is_err()
            {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("parity-gen: {message}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// The flags after the subcommand (and its shape).
#[derive(Default)]
struct Flags {
    seed: Option<u64>,
    participants: Option<u32>,
    comments: Option<u32>,
    density_ppm: Option<u32>,
}

fn flags(rest: &[String]) -> Result<Flags, String> {
    let mut out = Flags::default();
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?
            .as_str();
        let number = |name: &str| format!("{name} takes a whole number, not {value:?}");
        match flag.as_str() {
            "--seed" => out.seed = Some(value.parse().map_err(|_| number(flag))?),
            "--participants" => out.participants = Some(value.parse().map_err(|_| number(flag))?),
            "--comments" => out.comments = Some(value.parse().map_err(|_| number(flag))?),
            "--density-ppm" => out.density_ppm = Some(value.parse().map_err(|_| number(flag))?),
            other => return Err(format!("unknown flag {other:?}")),
        }
    }
    Ok(out)
}

fn tier_name(tier: Tier) -> &'static str {
    match tier {
        Tier::Short => "short",
        Tier::Long => "long",
    }
}

fn run(args: &[String]) -> Result<String, String> {
    let (command, rest) = args.split_first().ok_or("no command")?;
    match command.as_str() {
        "list" => {
            let f = flags(rest)?;
            let mut text = String::new();
            for spec in catalogue(f.seed.unwrap_or(DEFAULT_SEED)) {
                text.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\n",
                    spec.id(),
                    tier_name(spec.tier()),
                    spec.participants,
                    spec.comments,
                    spec.density_ppm
                ));
            }
            Ok(text)
        }
        "case" => {
            let (shape, rest) = rest.split_first().ok_or("case needs a shape")?;
            let shape = Shape::parse(shape).map_err(|e| e.to_string())?;
            let f = flags(rest)?;
            let seed = f.seed.unwrap_or(DEFAULT_SEED);
            let (participants, comments, density_ppm) = shape.size();
            let spec = Spec::sized(
                shape,
                seed,
                f.participants.unwrap_or(participants),
                f.comments.unwrap_or(comments),
                f.density_ppm.unwrap_or(density_ppm),
            )
            .map_err(|e| e.to_string())?;
            let case = spec.generate().map_err(|e| e.to_string())?;
            case.to_json().map_err(|e| e.to_string())
        }
        "sums" => {
            let f = flags(rest)?;
            let mut lines = Vec::new();
            for spec in catalogue(f.seed.unwrap_or(DEFAULT_SEED)) {
                if spec.tier() != Tier::Short {
                    continue;
                }
                let text = spec
                    .generate()
                    .and_then(|case| Ok(case.to_json()?))
                    .map_err(|e| e.to_string())?;
                lines.push(format!(
                    "{}  {}.json\n",
                    sha256_hex(text.as_bytes()),
                    spec.id()
                ));
            }
            lines.sort_by(|a, b| {
                a.split_once("  ")
                    .map(|x| x.1)
                    .cmp(&b.split_once("  ").map(|x| x.1))
            });
            Ok(lines.concat())
        }
        other => Err(format!("unknown command {other:?}")),
    }
}
