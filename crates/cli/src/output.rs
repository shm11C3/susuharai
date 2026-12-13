//! Human and JSON output. JSON shapes are versioned through `schema` so that
//! scripts and AI agents can rely on them.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;
use susuharai_core::alerts::{Alert, DiskSpace};
use susuharai_core::clean::{Method, Outcome};
use susuharai_core::format::{human_size, ratio, signed_size, utc_datetime};
use susuharai_core::history::{Change, Snapshot};
use susuharai_core::rules::{Rule, Safety};
use susuharai_core::scan::{Node, ScanResult};
use susuharai_core::suggest::Suggestion;

const SCAN_SCHEMA: &str = "susuharai/scan/v1";
const SUGGEST_SCHEMA: &str = "susuharai/suggest/v1";
const CLEAN_SCHEMA: &str = "susuharai/clean/v1";
const RULES_SCHEMA: &str = "susuharai/rules/v1";
const SNAPSHOT_SAVED_SCHEMA: &str = "susuharai/snapshot-saved/v1";
const HISTORY_SCHEMA: &str = "susuharai/history/v1";
const DIFF_SCHEMA: &str = "susuharai/diff/v1";
const WATCH_SCHEMA: &str = "susuharai/watch/v1";
const AGENT_CONTEXT_SCHEMA: &str = "susuharai/agent-context/v1";

/// How a command prints its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// Aligned text for people.
    Human,
    /// Pretty-printed JSON with a `schema` field.
    Json,
}

fn write_json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

const fn safety_label(s: Safety) -> &'static str {
    match s {
        Safety::Safe => "safe",
        Safety::Review => "review",
        Safety::Danger => "danger",
    }
}

#[derive(Serialize)]
struct ScanEntry<'a> {
    path: &'a Path,
    is_dir: bool,
    size: u64,
    file_count: u64,
}

impl<'a> From<&'a Node> for ScanEntry<'a> {
    fn from(n: &'a Node) -> Self {
        Self {
            path: &n.path,
            is_dir: n.is_dir,
            size: n.size,
            file_count: n.file_count,
        }
    }
}

#[derive(Serialize)]
struct ScanReport<'a> {
    schema: &'static str,
    root: &'a Path,
    size: u64,
    file_count: u64,
    unreadable: usize,
    children: Vec<ScanEntry<'a>>,
}

pub(crate) fn print_scan(
    out: &mut impl Write,
    result: &ScanResult,
    top: usize,
    format: Format,
) -> Result<()> {
    let root = &result.root;
    let report = ScanReport {
        schema: SCAN_SCHEMA,
        root: &root.path,
        size: root.size,
        file_count: root.file_count,
        unreadable: result.errors.len(),
        children: root
            .children
            .iter()
            .take(top)
            .map(ScanEntry::from)
            .collect(),
    };
    if format == Format::Json {
        return write_json(out, &report);
    }
    writeln!(
        out,
        "{}  {} ({} files)",
        human_size(root.size),
        root.path.display(),
        root.file_count
    )?;
    for c in &report.children {
        let pct = ratio(c.size, root.size) * 100.0;
        writeln!(
            out,
            "{:>11}  {pct:5.1}%  {}",
            human_size(c.size),
            c.path.display()
        )?;
    }
    if report.unreadable > 0 {
        writeln!(out, "({} entries could not be read)", report.unreadable)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Reclaimable {
    safe: u64,
    review: u64,
}

#[derive(Serialize)]
struct SuggestReport<'a> {
    schema: &'static str,
    root: &'a Path,
    total_size: u64,
    file_count: u64,
    unreadable: usize,
    reclaimable: Reclaimable,
    suggestions: &'a [Suggestion],
}

fn total(items: &[Suggestion], safety: Safety) -> u64 {
    items
        .iter()
        .filter(|s| s.safety == safety)
        .map(|s| s.size)
        .sum()
}

pub(crate) fn print_suggest(
    out: &mut impl Write,
    result: &ScanResult,
    suggestions: &[Suggestion],
    format: Format,
) -> Result<()> {
    let report = SuggestReport {
        schema: SUGGEST_SCHEMA,
        root: &result.root.path,
        total_size: result.root.size,
        file_count: result.root.file_count,
        unreadable: result.errors.len(),
        reclaimable: Reclaimable {
            safe: total(suggestions, Safety::Safe),
            review: total(suggestions, Safety::Review),
        },
        suggestions,
    };
    if format == Format::Json {
        return write_json(out, &report);
    }
    for s in suggestions {
        let idle = s
            .idle_days
            .map_or_else(String::new, |d| format!("idle {d}d"));
        writeln!(
            out,
            "{:>11}  {:<6}  {:>10}  {}  {}",
            human_size(s.size),
            safety_label(s.safety),
            idle,
            s.rule_name,
            s.path.display()
        )?;
    }
    writeln!(
        out,
        "\nsafe to delete: {}   needs review: {}",
        human_size(report.reclaimable.safe),
        human_size(report.reclaimable.review)
    )?;
    if !suggestions.is_empty() {
        writeln!(
            out,
            "Run `susuharai clean <path>` to preview, then add --apply to delete."
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
struct CleanReport<'a> {
    schema: &'static str,
    dry_run: bool,
    method: Method,
    selected: &'a [&'a Suggestion],
    #[serde(skip_serializing_if = "Option::is_none")]
    outcomes: Option<&'a [Outcome]>,
    freed: u64,
}

pub(crate) fn print_clean(
    out: &mut impl Write,
    selected: &[&Suggestion],
    outcomes: Option<&[Outcome]>,
    method: Method,
    format: Format,
) -> Result<()> {
    let freed = outcomes.map_or(0, |o| o.iter().filter(|x| x.ok).map(|x| x.size).sum());
    let report = CleanReport {
        schema: CLEAN_SCHEMA,
        dry_run: outcomes.is_none(),
        method,
        selected,
        outcomes,
        freed,
    };
    if format == Format::Json {
        return write_json(out, &report);
    }
    let words = Words::of(method);
    match outcomes {
        None => {
            for s in selected {
                writeln!(
                    out,
                    "would {:<6} {:>11}  {}",
                    words.verb,
                    human_size(s.size),
                    s.path.display()
                )?;
            }
            let sum: u64 = selected.iter().map(|s| s.size).sum();
            writeln!(
                out,
                "\n{} in {} items. Add --apply to {}.",
                human_size(sum),
                selected.len(),
                words.apply_hint
            )?;
        }
        Some(outcomes) => {
            for o in outcomes {
                match &o.error {
                    None => writeln!(
                        out,
                        "{} {:>11}  {}",
                        words.done,
                        human_size(o.size),
                        o.path.display()
                    )?,
                    Some(e) => writeln!(
                        out,
                        "FAILED  {:>11}  {}: {e}",
                        human_size(o.size),
                        o.path.display()
                    )?,
                }
            }
            let total = human_size(freed);
            match method {
                Method::Permanent => writeln!(out, "\nfreed {total}")?,
                Method::Trash => writeln!(
                    out,
                    "\n{total} moved to the trash. Empty the trash to free the space."
                )?,
            }
        }
    }
    Ok(())
}

/// How `clean` describes what it does with each method.
struct Words {
    /// Follows "would" in a dry run.
    verb: &'static str,
    /// Follows "Add --apply to".
    apply_hint: &'static str,
    /// Marks an item that was cleaned.
    done: &'static str,
}

impl Words {
    const fn of(method: Method) -> Self {
        match method {
            Method::Permanent => Self {
                verb: "delete",
                apply_hint: "delete them permanently",
                done: "deleted",
            },
            Method::Trash => Self {
                verb: "trash",
                apply_hint: "move them to the trash",
                done: "trashed",
            },
        }
    }
}

#[derive(Serialize)]
struct RulesReport<'a> {
    schema: &'static str,
    rules: &'a [Rule],
}

pub(crate) fn print_rules(out: &mut impl Write, rules: &[Rule], format: Format) -> Result<()> {
    if format == Format::Json {
        return write_json(
            out,
            &RulesReport {
                schema: RULES_SCHEMA,
                rules,
            },
        );
    }
    for r in rules {
        writeln!(
            out,
            "{:<22} {:<6}  {}",
            r.id,
            safety_label(r.safety),
            r.name
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
struct SnapshotSaved<'a> {
    schema: &'static str,
    file: &'a Path,
    root: &'a Path,
    taken_at: u64,
    total: u64,
    entries: usize,
    unreadable: usize,
}

pub(crate) fn print_snapshot_saved(
    out: &mut impl Write,
    snapshot: &Snapshot,
    file: &Path,
    format: Format,
) -> Result<()> {
    let report = SnapshotSaved {
        schema: SNAPSHOT_SAVED_SCHEMA,
        file,
        root: &snapshot.root,
        taken_at: snapshot.taken_at,
        total: snapshot.total,
        entries: snapshot.entries.len(),
        unreadable: snapshot.unreadable,
    };
    if format == Format::Json {
        return write_json(out, &report);
    }
    writeln!(
        out,
        "Saved a snapshot of {} ({}, {} entries of 1 MiB or more).",
        snapshot.root.display(),
        human_size(snapshot.total),
        snapshot.entries.len()
    )?;
    if snapshot.unreadable > 0 {
        writeln!(
            out,
            "Warning: {} entries could not be read and are missing from it.",
            snapshot.unreadable
        )?;
    }
    writeln!(out, "Compare snapshots with `susuharai diff <path>`.")?;
    Ok(())
}

#[derive(Serialize)]
struct HistoryItem {
    taken_at: u64,
    total: u64,
}

#[derive(Serialize)]
struct HistoryReport<'a> {
    schema: &'static str,
    root: &'a Path,
    snapshots: Vec<HistoryItem>,
}

pub(crate) fn print_history(
    out: &mut impl Write,
    root: &Path,
    snapshots: &[Snapshot],
    format: Format,
) -> Result<()> {
    if format == Format::Json {
        let snapshots = snapshots
            .iter()
            .map(|s| HistoryItem {
                taken_at: s.taken_at,
                total: s.total,
            })
            .collect();
        return write_json(
            out,
            &HistoryReport {
                schema: HISTORY_SCHEMA,
                root,
                snapshots,
            },
        );
    }
    if snapshots.is_empty() {
        writeln!(
            out,
            "No snapshots of {}. Take one with `susuharai snapshot <path>`.",
            root.display()
        )?;
    }
    for s in snapshots {
        writeln!(
            out,
            "{}  {:>11}",
            utc_datetime(s.taken_at),
            human_size(s.total)
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
struct DiffItem<'a> {
    path: &'a Path,
    before: u64,
    after: u64,
    delta: i128,
}

#[derive(Serialize)]
struct DiffReport<'a> {
    schema: &'static str,
    root: &'a Path,
    from: u64,
    to: u64,
    total_before: u64,
    total_after: u64,
    unreadable_before: usize,
    unreadable_after: usize,
    changes: Vec<DiffItem<'a>>,
}

pub(crate) fn print_diff(
    out: &mut impl Write,
    from: &Snapshot,
    to: &Snapshot,
    changes: &[Change],
    top: usize,
    format: Format,
) -> Result<()> {
    let shown = &changes[..changes.len().min(top)];
    if format == Format::Json {
        let changes = shown
            .iter()
            .map(|c| DiffItem {
                path: &c.path,
                before: c.before,
                after: c.after,
                delta: c.delta(),
            })
            .collect();
        return write_json(
            out,
            &DiffReport {
                schema: DIFF_SCHEMA,
                root: &to.root,
                from: from.taken_at,
                to: to.taken_at,
                total_before: from.total,
                total_after: to.total,
                unreadable_before: from.unreadable,
                unreadable_after: to.unreadable,
                changes,
            },
        );
    }
    writeln!(
        out,
        "{} → {}: {} ({} → {})\n",
        utc_datetime(from.taken_at),
        utc_datetime(to.taken_at),
        signed_size(i128::from(to.total) - i128::from(from.total)),
        human_size(from.total),
        human_size(to.total)
    )?;
    if from.unreadable > 0 || to.unreadable > 0 {
        writeln!(
            out,
            "Warning: some entries could not be read ({} then, {} now), so a change may \
             only mean they became readable or unreadable.\n",
            from.unreadable, to.unreadable
        )?;
    }
    if shown.is_empty() {
        writeln!(out, "No folder changed by 1 MiB or more.")?;
    }
    for c in shown {
        writeln!(out, "{:>12}  {}", signed_size(c.delta()), c.path.display())?;
    }
    Ok(())
}

#[derive(Serialize)]
struct WatchAlert<'a> {
    #[serde(flatten)]
    alert: &'a Alert,
    message: String,
}

#[derive(Serialize)]
struct WatchReport<'a> {
    schema: &'static str,
    root: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<DiskSpace>,
    alerts: Vec<WatchAlert<'a>>,
}

pub(crate) fn print_watch(
    out: &mut impl Write,
    root: &Path,
    space: Option<DiskSpace>,
    alerts: &[Alert],
    format: Format,
) -> Result<()> {
    if format == Format::Json {
        let alerts = alerts
            .iter()
            .map(|alert| WatchAlert {
                alert,
                message: alert.message(),
            })
            .collect();
        return write_json(
            out,
            &WatchReport {
                schema: WATCH_SCHEMA,
                root,
                space,
                alerts,
            },
        );
    }
    if let Some(s) = space {
        writeln!(
            out,
            "{}: {} free of {}.",
            root.display(),
            human_size(s.available),
            human_size(s.total)
        )?;
    }
    if alerts.is_empty() {
        writeln!(out, "No alerts.")?;
    }
    for alert in alerts {
        writeln!(out, "ALERT  {}", alert.message())?;
    }
    Ok(())
}

/// Growth between two snapshots, for the agent context.
pub(crate) struct Growth<'a> {
    pub(crate) from: &'a Snapshot,
    pub(crate) to: &'a Snapshot,
    pub(crate) changes: Vec<Change>,
}

/// Everything `agent-context` summarizes.
pub(crate) struct AgentContext<'a> {
    pub(crate) result: &'a ScanResult,
    pub(crate) suggestions: &'a [Suggestion],
    pub(crate) drive: Option<DiskSpace>,
    pub(crate) growth: Option<Growth<'a>>,
    pub(crate) top: usize,
}

#[derive(Serialize)]
struct SizedPath<'a> {
    path: &'a Path,
    size: u64,
}

#[derive(Serialize)]
struct ContextSuggestion<'a> {
    path: &'a Path,
    size: u64,
    safety: &'static str,
    rule_id: &'a str,
    idle_days: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    how_to_clean: Option<&'a str>,
}

#[derive(Serialize)]
struct ContextGrowth<'a> {
    from: u64,
    to: u64,
    delta: i128,
    top_changes: Vec<DiffItem<'a>>,
}

#[derive(Serialize)]
struct AgentContextReport<'a> {
    schema: &'static str,
    root: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    drive: Option<DiskSpace>,
    total: u64,
    unreadable: usize,
    largest: Vec<SizedPath<'a>>,
    reclaimable: Reclaimable,
    suggestions: Vec<ContextSuggestion<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    growth: Option<ContextGrowth<'a>>,
}

/// Changes listed in the agent context's growth section.
const CONTEXT_CHANGES: usize = 5;

impl<'a> AgentContextReport<'a> {
    fn new(c: &'a AgentContext<'a>) -> Self {
        let root = &c.result.root;
        Self {
            schema: AGENT_CONTEXT_SCHEMA,
            root: &root.path,
            drive: c.drive,
            total: root.size,
            unreadable: c.result.errors.len(),
            largest: root
                .children
                .iter()
                .take(c.top)
                .map(|n| SizedPath {
                    path: &n.path,
                    size: n.size,
                })
                .collect(),
            reclaimable: Reclaimable {
                safe: total(c.suggestions, Safety::Safe),
                review: total(c.suggestions, Safety::Review),
            },
            suggestions: c
                .suggestions
                .iter()
                .take(c.top)
                .map(|s| ContextSuggestion {
                    path: &s.path,
                    size: s.size,
                    safety: safety_label(s.safety),
                    rule_id: &s.rule_id,
                    idle_days: s.idle_days,
                    how_to_clean: s.how_to_clean.as_deref(),
                })
                .collect(),
            growth: c.growth.as_ref().map(|g| ContextGrowth {
                from: g.from.taken_at,
                to: g.to.taken_at,
                delta: i128::from(g.to.total) - i128::from(g.from.total),
                top_changes: g
                    .changes
                    .iter()
                    .take(CONTEXT_CHANGES)
                    .map(|ch| DiffItem {
                        path: &ch.path,
                        before: ch.before,
                        after: ch.after,
                        delta: ch.delta(),
                    })
                    .collect(),
            }),
        }
    }
}

pub(crate) fn print_agent_context(
    out: &mut impl Write,
    context: &AgentContext<'_>,
    format: Format,
) -> Result<()> {
    let r = AgentContextReport::new(context);
    if format == Format::Json {
        return write_json(out, &r);
    }
    writeln!(out, "# susuharai: {}", r.root.display())?;
    if let Some(d) = r.drive {
        writeln!(
            out,
            "drive: {} free of {} ({:.0}%)",
            human_size(d.available),
            human_size(d.total),
            ratio(d.available, d.total) * 100.0
        )?;
    }
    writeln!(
        out,
        "total: {}; reclaimable: {} safe, {} review",
        human_size(r.total),
        human_size(r.reclaimable.safe),
        human_size(r.reclaimable.review)
    )?;
    writeln!(out, "\n## largest")?;
    for e in &r.largest {
        writeln!(out, "{:>10}  {}", human_size(e.size), e.path.display())?;
    }
    writeln!(
        out,
        "\n## suggestions (size, safety, rule, path; how to clean)"
    )?;
    for s in &r.suggestions {
        writeln!(
            out,
            "{:>10}  {:<6}  {}  {}{}",
            human_size(s.size),
            s.safety,
            s.rule_id,
            s.path.display(),
            s.how_to_clean
                .map_or_else(String::new, |h| format!("; {h}"))
        )?;
    }
    if let Some(g) = &r.growth {
        writeln!(
            out,
            "\n## growth since {}: {}",
            utc_datetime(g.from),
            signed_size(g.delta)
        )?;
        for c in &g.top_changes {
            writeln!(out, "{:>11}  {}", signed_size(c.delta), c.path.display())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use susuharai_core::history::{SNAPSHOT_SCHEMA, Snapshot};

    use super::{Format, Method, Outcome, print_clean, print_diff};

    fn applied(method: Method) -> String {
        let outcome = Outcome {
            path: PathBuf::from("target"),
            size: 1024,
            ok: true,
            error: None,
        };
        let mut out = Vec::new();
        print_clean(&mut out, &[], Some(&[outcome]), method, Format::Human).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn trashing_says_the_space_returns_only_after_emptying_the_trash() {
        let text = applied(Method::Trash);

        assert!(text.contains("trashed"), "{text}");
        assert!(
            text.contains("1.0 KiB moved to the trash. Empty the trash to free the space."),
            "{text}"
        );
        assert!(!text.contains("freed"), "{text}");
    }

    #[test]
    fn deleting_permanently_reports_the_freed_space() {
        let text = applied(Method::Permanent);

        assert!(text.contains("deleted"), "{text}");
        assert!(text.contains("freed 1.0 KiB"), "{text}");
    }

    fn snapshot(taken_at: u64, unreadable: usize) -> Snapshot {
        Snapshot {
            schema: SNAPSHOT_SCHEMA.to_owned(),
            root: PathBuf::from("/r"),
            taken_at,
            total: 0,
            entries: Vec::new(),
            unreadable,
        }
    }

    #[test]
    fn diff_warns_when_a_snapshot_missed_entries() {
        let diff = |unreadable| {
            let mut out = Vec::new();
            let (from, to) = (snapshot(1, 0), snapshot(2, unreadable));
            print_diff(&mut out, &from, &to, &[], 10, Format::Human).unwrap();
            String::from_utf8(out).unwrap()
        };

        assert!(
            diff(3).contains("could not be read (0 then, 3 now)"),
            "{}",
            diff(3)
        );
        assert!(!diff(0).contains("could not be read"), "{}", diff(0));
    }
}
