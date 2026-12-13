//! `susuharai` command-line interface.

mod output;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use susuharai_core::clean::{self, Method};
use susuharai_core::history::{
    DATA_DIR_ENV, DEFAULT_DEPTH, Snapshot, Store, baseline, data_dir, diff,
};
use susuharai_core::rules::{Env, Rule, RuleSet, Safety, load_rules};
use susuharai_core::scan::{ScanResult, scan};
use susuharai_core::suggest::{Suggestion, suggest};

use crate::output::Format;

/// 1 MiB: smaller matches are not worth a line in the report.
const DEFAULT_MIN_SIZE: u64 = 1024 * 1024;
const SECS_PER_DAY: u64 = 86_400;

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
    /// Scan a path and save the sizes of its top folders to the history.
    Snapshot {
        path: PathBuf,
        #[command(flatten)]
        output: OutputArgs,
    },
    /// List the snapshots saved for a path.
    History {
        path: PathBuf,
        #[command(flatten)]
        output: OutputArgs,
    },
    /// Show what grew or shrank between two snapshots of a path.
    ///
    /// Compares the newest snapshot with the newest one taken at least
    /// --since days before it (or the oldest, if none is that old).
    Diff {
        path: PathBuf,
        /// How many days back the comparison starts.
        #[arg(long, default_value_t = 7)]
        since: u64,
        /// Number of changes to show.
        #[arg(long, default_value_t = 20)]
        top: usize,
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
        Ok(load_rules(&self.files)?)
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
        Command::Snapshot { path, output } => {
            let path = absolute(&path)?;
            let result = scan_path(&path)?;
            let snapshot = Snapshot::from_tree(&result.root, unix_now(), DEFAULT_DEPTH);
            let file = store()?.save(&snapshot)?;
            output::print_snapshot_saved(out, &snapshot, &file, output.format())
        }
        Command::History { path, output } => {
            let path = absolute(&path)?;
            let snapshots = store()?.list(&path)?;
            output::print_history(out, &path, &snapshots, output.format())
        }
        Command::Diff {
            path,
            since,
            top,
            output,
        } => {
            let path = absolute(&path)?;
            let snapshots = store()?.list(&path)?;
            let (Some(newest), Some(base)) =
                (snapshots.last(), baseline(&snapshots, since * SECS_PER_DAY))
            else {
                anyhow::bail!(
                    "{} has fewer than two snapshots; take them over time with \
                     `susuharai snapshot {}`",
                    path.display(),
                    path.display()
                );
            };
            let changes = diff(base, newest);
            output::print_diff(out, base, newest, &changes, top, output.format())
        }
        Command::Rules { rules, output } => {
            output::print_rules(out, &rules.load()?, output.format())
        }
    }
}

/// History is keyed by absolute path, so `.` and its full path share it.
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("cannot resolve {}", path.display()))
}

fn store() -> Result<Store> {
    let dir = data_dir(&Env::from_system())
        .with_context(|| format!("no folder for susuharai's data; set {DATA_DIR_ENV}"))?;
    Ok(Store::new(&dir))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
