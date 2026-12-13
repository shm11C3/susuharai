//! `susuharai` command-line interface.

mod mcp;
mod notify;
mod output;
mod schedule;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use susuharai_core::alerts::{Thresholds, check, disk_space};
use susuharai_core::clean::{self, Method};
use susuharai_core::history::{
    DATA_DIR_ENV, DEFAULT_DEPTH, Snapshot, Store, baseline, data_dir, diff,
};
use susuharai_core::rules::{Env, Rule, RuleSet, Safety, load_rules};
use susuharai_core::scan::{ScanResult, scan};
use susuharai_core::suggest::{Suggestion, suggest};

use crate::output::Format;
use crate::schedule::Every;

/// 1 MiB: smaller matches are not worth a line in the report.
const DEFAULT_MIN_SIZE: u64 = 1024 * 1024;
const SECS_PER_DAY: u64 = 86_400;
const GIB: u64 = 1024 * 1024 * 1024;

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
    /// Take a snapshot and raise alerts: low free space, or sudden growth.
    ///
    /// Meant to run on a schedule: --install registers it with the OS
    /// scheduler (Task Scheduler, launchd or a systemd user timer) with the
    /// same thresholds, and --uninstall removes it.
    Watch(WatchArgs),
    /// Summarize a path for an AI agent: drive space, largest folders,
    /// suggestions and growth, small enough for a model's context.
    AgentContext(AgentContextArgs),
    /// Serve the commands to AI agents over the Model Context Protocol
    /// (JSON-RPC on stdin and stdout).
    ///
    /// The tools are read-only unless --allow-clean is given; even then,
    /// `clean` only deletes the items of a plan made by `preview_clean`.
    Mcp {
        /// Also offer the `preview_clean` and `clean` tools.
        #[arg(long)]
        allow_clean: bool,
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
struct AgentContextArgs {
    path: PathBuf,
    #[command(flatten)]
    rules: RuleArgs,
    /// Hide suggestions smaller than this many bytes.
    #[arg(long, default_value_t = DEFAULT_MIN_SIZE)]
    min_size: u64,
    /// Number of folders and suggestions to list.
    #[arg(long, default_value_t = 10)]
    top: usize,
    /// Growth is measured against the snapshot this many days older than
    /// the newest one.
    #[arg(long, default_value_t = 7)]
    since: u64,
    #[command(flatten)]
    output: OutputArgs,
}

#[derive(clap::Args)]
struct WatchArgs {
    path: PathBuf,
    #[command(flatten)]
    thresholds: ThresholdArgs,
    /// Print alerts only; do not show desktop notifications.
    #[arg(long)]
    no_notify: bool,
    /// Register this watch with the OS scheduler instead of running it.
    #[arg(long, conflicts_with = "uninstall")]
    install: bool,
    /// How often the installed watch runs.
    #[arg(long, value_enum, default_value_t = Every::Daily, requires = "install")]
    every: Every,
    /// Remove this path's watch from the OS scheduler.
    #[arg(long)]
    uninstall: bool,
    #[command(flatten)]
    output: OutputArgs,
}

#[derive(clap::Args)]
struct ThresholdArgs {
    /// Alert when less than this share of the drive is free, in percent.
    #[arg(long, default_value_t = 10.0)]
    min_free_percent: f64,
    /// Alert when fewer than this many GiB are free.
    #[arg(long)]
    min_free_gib: Option<u64>,
    /// Alert when the path grew by at least this many GiB...
    #[arg(long, default_value_t = 10)]
    growth_gib: u64,
    /// ...within this many days.
    #[arg(long, default_value_t = 1)]
    growth_days: u64,
}

impl ThresholdArgs {
    fn thresholds(&self) -> Thresholds {
        Thresholds {
            min_free_bytes: self.min_free_gib.map(|g| g.saturating_mul(GIB)),
            min_free_ratio: Some(self.min_free_percent / 100.0),
            growth_bytes: Some(self.growth_gib.saturating_mul(GIB)),
            growth_window_secs: self.growth_days.saturating_mul(SECS_PER_DAY),
        }
    }

    /// The same thresholds as command-line arguments, for a scheduled run.
    fn to_args(&self) -> Vec<String> {
        let mut args = vec![
            "--min-free-percent".to_owned(),
            self.min_free_percent.to_string(),
            "--growth-gib".to_owned(),
            self.growth_gib.to_string(),
            "--growth-days".to_owned(),
            self.growth_days.to_string(),
        ];
        if let Some(g) = self.min_free_gib {
            args.extend(["--min-free-gib".to_owned(), g.to_string()]);
        }
        args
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
            let snapshot = Snapshot::from_scan(&result, unix_now(), DEFAULT_DEPTH);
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
        Command::Watch(args) => watch(&args, out),
        Command::AgentContext(args) => agent_context(&args, out),
        Command::Mcp { allow_clean } => {
            let access = if allow_clean {
                mcp::Access::AllowClean
            } else {
                mcp::Access::ReadOnly
            };
            mcp::serve(std::io::stdin().lock(), out, access)
        }
        Command::Rules { rules, output } => {
            output::print_rules(out, &rules.load()?, output.format())
        }
    }
}

fn watch(args: &WatchArgs, out: &mut impl Write) -> Result<()> {
    let path = absolute(&args.path)?;
    if args.install || args.uninstall {
        let program = std::env::current_exe().context("cannot find this program")?;
        let job = schedule::Job::new(&path, program, job_args(args, &path));
        let done = if args.install {
            schedule::install(&job, args.every)?
        } else {
            schedule::uninstall(&job)?
        };
        writeln!(out, "{done}")?;
        return Ok(());
    }
    let result = scan_path(&path)?;
    let snapshot = Snapshot::from_scan(&result, unix_now(), DEFAULT_DEPTH);
    // The history may live on the very drive that is full, so a failed save
    // must not stop the alerts; it is reported after them.
    let saved = store().and_then(|store| {
        store.save(&snapshot)?;
        Ok(store.list(&path)?)
    });
    let history = saved
        .as_deref()
        .unwrap_or_else(|_| std::slice::from_ref(&snapshot));
    let space = disk_space(&path).ok();
    let alerts = check(space, history, &args.thresholds.thresholds());
    if !args.no_notify {
        let title = format!("susuharai: {}", path.display());
        for alert in &alerts {
            // A missing notifier must not hide the alert: it is still
            // printed below.
            let _ = notify::send(&title, &alert.message());
        }
    }
    output::print_watch(out, &path, space, &alerts, args.output.format())?;
    saved
        .map(|_| ())
        .context("the alerts were reported, but the snapshot could not be saved")
}

fn agent_context(args: &AgentContextArgs, out: &mut impl Write) -> Result<()> {
    let path = absolute(&args.path)?;
    let (result, suggestions) = analyze(&path, &args.rules, args.min_size)?;
    // History is optional context: without a data folder there is no growth.
    let snapshots = store().and_then(|s| Ok(s.list(&path)?)).unwrap_or_default();
    let growth = snapshots.last().and_then(|newest| {
        let base = baseline(&snapshots, args.since.saturating_mul(SECS_PER_DAY))?;
        Some(output::Growth {
            from: base,
            to: newest,
            changes: diff(base, newest),
        })
    });
    let context = output::AgentContext {
        result: &result,
        suggestions: &suggestions,
        drive: disk_space(&path).ok(),
        growth,
        top: args.top,
    };
    output::print_agent_context(out, &context, args.output.format())
}

/// The command line a scheduled run uses: the same path, thresholds and
/// notification choice, without the install options.
fn job_args(args: &WatchArgs, path: &Path) -> Vec<String> {
    let mut job = vec!["watch".to_owned(), path.display().to_string()];
    job.extend(args.thresholds.to_args());
    if args.no_notify {
        job.push("--no-notify".to_owned());
    }
    job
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

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Command, job_args};

    #[test]
    fn installed_watch_keeps_the_notification_choice() {
        let cli =
            Cli::try_parse_from(["susuharai", "watch", "/p", "--install", "--no-notify"]).unwrap();
        let Command::Watch(args) = cli.command else {
            panic!("parsed as another command");
        };

        let job = job_args(&args, std::path::Path::new("/p"));

        assert_eq!(job[..2], ["watch", "/p"]);
        assert!(job.contains(&"--no-notify".to_owned()), "{job:?}");
        assert!(!job.contains(&"--install".to_owned()), "{job:?}");
    }
}
