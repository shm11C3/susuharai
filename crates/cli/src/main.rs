//! `susuharai` command-line interface.

mod output;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use susuharai_core::clean::{self, Method};
use susuharai_core::rules::{Env, Rule, RuleSet, Safety, builtin_rules, parse_rules};
use susuharai_core::scan::{ScanResult, scan};
use susuharai_core::suggest::{Suggestion, suggest};

use crate::output::Format;

/// 1 MiB: smaller matches are not worth a line in the report.
const DEFAULT_MIN_SIZE: u64 = 1024 * 1024;

/// Find what is filling your disk and what is safe to delete.
///
/// Every command accepts --json. The JSON output carries a `schema` field and
/// is meant to be read by scripts and AI agents.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the largest entries under a path.
    Scan {
        path: PathBuf,
        /// Number of entries to show.
        #[arg(long, default_value_t = 20)]
        top: usize,
        #[command(flatten)]
        output: OutputArgs,
    },
    /// Suggest what can be deleted, with reasons and safety levels.
    Suggest {
        path: PathBuf,
        #[command(flatten)]
        rules: RuleArgs,
        /// Hide matches smaller than this many bytes.
        #[arg(long, default_value_t = DEFAULT_MIN_SIZE)]
        min_size: u64,
        #[command(flatten)]
        output: OutputArgs,
    },
    /// Delete suggested items. Without --apply, only shows what would happen.
    Clean {
        path: PathBuf,
        #[command(flatten)]
        rules: RuleArgs,
        /// Hide matches smaller than this many bytes.
        #[arg(long, default_value_t = DEFAULT_MIN_SIZE)]
        min_size: u64,
        /// Actually delete, permanently unless --trash is given. Without this
        /// flag nothing is touched.
        #[arg(long)]
        apply: bool,
        /// Also clean items marked "review" (default: only "safe").
        #[arg(long)]
        include_review: bool,
        /// Move to the trash instead of deleting. The space comes back only
        /// once the trash is emptied.
        #[arg(long)]
        trash: bool,
        #[command(flatten)]
        output: OutputArgs,
    },
    /// List the cleanup rules in use.
    Rules {
        #[command(flatten)]
        rules: RuleArgs,
        #[command(flatten)]
        output: OutputArgs,
    },
}

#[derive(clap::Args)]
struct RuleArgs {
    /// Extra TOML rule file. Its rules take precedence over the built-in ones.
    #[arg(long = "rules", value_name = "FILE")]
    files: Vec<PathBuf>,
}

impl RuleArgs {
    fn load(&self) -> Result<Vec<Rule>> {
        let mut rules = Vec::new();
        for file in &self.files {
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("reading {}", file.display()))?;
            rules.extend(parse_rules(&text).with_context(|| format!("in {}", file.display()))?);
        }
        rules.extend(builtin_rules());
        Ok(rules)
    }
}

#[derive(clap::Args)]
struct OutputArgs {
    /// Print JSON for scripts and AI agents.
    #[arg(long)]
    json: bool,
}

impl OutputArgs {
    const fn format(&self) -> Format {
        if self.json {
            Format::Json
        } else {
            Format::Human
        }
    }
}

fn main() -> Result<()> {
    let mut out = std::io::stdout().lock();
    run(Cli::parse().command, &mut out)?;
    out.flush()?;
    Ok(())
}

fn run(command: Command, out: &mut impl Write) -> Result<()> {
    match command {
        Command::Scan { path, top, output } => {
            let result = scan_path(&path)?;
            output::print_scan(out, &result, top, output.format())
        }
        Command::Suggest {
            path,
            rules,
            min_size,
            output,
        } => {
            let (result, suggestions) = analyze(&path, &rules, min_size)?;
            output::print_suggest(out, &result, &suggestions, output.format())
        }
        Command::Clean {
            path,
            rules,
            min_size,
            apply,
            include_review,
            trash,
            output,
        } => {
            let (_, suggestions) = analyze(&path, &rules, min_size)?;
            let max = if include_review {
                Safety::Review
            } else {
                Safety::Safe
            };
            let selected = clean::select(&suggestions, max);
            let method = if trash {
                Method::Trash
            } else {
                Method::Permanent
            };
            let outcomes = apply.then(|| clean::apply(&selected, method));
            output::print_clean(out, &selected, outcomes.as_deref(), method, output.format())
        }
        Command::Rules { rules, output } => {
            output::print_rules(out, &rules.load()?, output.format())
        }
    }
}

fn scan_path(path: &Path) -> Result<ScanResult> {
    scan(path).with_context(|| format!("cannot scan {}", path.display()))
}

fn analyze(path: &Path, rules: &RuleArgs, min_size: u64) -> Result<(ScanResult, Vec<Suggestion>)> {
    let set = RuleSet::new(rules.load()?, &Env::from_system());
    let result = scan_path(path)?;
    let mut suggestions = suggest(&result.root, &set, SystemTime::now());
    suggestions.retain(|s| s.size >= min_size);
    Ok((result, suggestions))
}
