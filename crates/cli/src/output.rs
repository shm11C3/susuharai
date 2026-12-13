//! Human and JSON output. JSON shapes are versioned through `schema` so that
//! scripts and AI agents can rely on them.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use serde::Serialize;
use susuharai_core::clean::{Method, Outcome};
use susuharai_core::format::{human_size, ratio};
use susuharai_core::rules::{Rule, Safety};
use susuharai_core::scan::{Node, ScanResult};
use susuharai_core::suggest::Suggestion;

const SCAN_SCHEMA: &str = "susuharai/scan/v1";
const SUGGEST_SCHEMA: &str = "susuharai/suggest/v1";
const CLEAN_SCHEMA: &str = "susuharai/clean/v1";
const RULES_SCHEMA: &str = "susuharai/rules/v1";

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
    match outcomes {
        None => {
            for s in selected {
                writeln!(
                    out,
                    "would delete {:>11}  {}",
                    human_size(s.size),
                    s.path.display()
                )?;
            }
            let sum: u64 = selected.iter().map(|s| s.size).sum();
            writeln!(
                out,
                "\n{} in {} items. Add --apply to delete.",
                human_size(sum),
                selected.len()
            )?;
        }
        Some(outcomes) => {
            for o in outcomes {
                match &o.error {
                    None => writeln!(
                        out,
                        "deleted {:>11}  {}",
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
            writeln!(out, "\nfreed {}", human_size(freed))?;
        }
    }
    Ok(())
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
