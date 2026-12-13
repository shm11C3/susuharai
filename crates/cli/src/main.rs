mod output;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use susuharai_core::clean::{self, Method};
use susuharai_core::rules::{Env, Rule, RuleSet, Safety, builtin_rules, parse_rules};
use susuharai_core::scan::{ScanResult, scan};
use susuharai_core::suggest::{Suggestion, suggest};

/// Find what is filling your disk and what is safe to delete.
///
/// Every command accepts --json. The JSON output carries a `schema` field and
/// is meant to be read by scripts and AI agents.
/// 1 MiB: smaller matches are not worth a line in the report.
const DEFAULT_MIN_SIZE: u64 = 1024 * 1024;

#[derive(Parser)]
#[command(version, about)]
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
        #[arg(long)]
        json: bool,
    },
    /// Suggest what can be deleted, with reasons and safety levels.
    Suggest {
        path: PathBuf,
        #[command(flatten)]
        rules: RuleArgs,
        /// Hide matches smaller than this many bytes.
        #[arg(long, default_value_t = DEFAULT_MIN_SIZE)]
        min_size: u64,
        #[arg(long)]
        json: bool,
    },
    /// Delete suggested items. Without --apply, only shows what would happen.
    Clean {
        path: PathBuf,
        #[command(flatten)]
        rules: RuleArgs,
        /// Hide matches smaller than this many bytes.
        #[arg(long, default_value_t = DEFAULT_MIN_SIZE)]
        min_size: u64,
        /// Actually delete. Without this flag nothing is touched.
        #[arg(long)]
        apply: bool,
        /// Also clean items marked "review" (default: only "safe").
        #[arg(long)]
        include_review: bool,
        /// Delete permanently instead of moving to the trash.
        #[arg(long)]
        permanent: bool,
        #[arg(long)]
        json: bool,
    },
    /// List the cleanup rules in use.
    Rules {
        #[command(flatten)]
        rules: RuleArgs,
        #[arg(long)]
        json: bool,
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

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Scan { path, top, json } => {
            let result = scan_path(&path)?;
            output::print_scan(&result, top, json)
        }
        Command::Suggest {
            path,
            rules,
            min_size,
            json,
        } => {
            let (result, suggestions) = analyze(&path, &rules, min_size)?;
            output::print_suggest(&result, &suggestions, json)
        }
        Command::Clean {
            path,
            rules,
            min_size,
            apply,
            include_review,
            permanent,
            json,
        } => {
            let (_, suggestions) = analyze(&path, &rules, min_size)?;
            let max = if include_review {
                Safety::Review
            } else {
                Safety::Safe
            };
            let selected = clean::select(&suggestions, max);
            let method = if permanent {
                Method::Permanent
            } else {
                Method::Trash
            };
            let outcomes = apply.then(|| clean::apply(&selected, method));
            output::print_clean(&selected, outcomes.as_deref(), method, json)
        }
        Command::Rules { rules, json } => output::print_rules(&rules.load()?, json),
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
