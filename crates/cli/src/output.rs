//! Human and JSON output. JSON shapes are versioned through `schema` so that
//! scripts and AI agents can rely on them.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;
use susuharai_core::clean::{Method, Outcome};
use susuharai_core::format::human_size;
use susuharai_core::rules::{Rule, Safety};
use susuharai_core::scan::{Node, ScanResult};
use susuharai_core::suggest::Suggestion;

const SCAN_SCHEMA: &str = "susuharai/scan/v1";
const SUGGEST_SCHEMA: &str = "susuharai/suggest/v1";
const CLEAN_SCHEMA: &str = "susuharai/clean/v1";
const RULES_SCHEMA: &str = "susuharai/rules/v1";

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn safety_label(s: Safety) -> &'static str {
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

#[derive(Serialize)]
struct ScanReport<'a> {
    schema: &'static str,
    root: &'a Path,
    size: u64,
    file_count: u64,
    unreadable: usize,
    children: Vec<ScanEntry<'a>>,
}

pub fn print_scan(result: &ScanResult, top: usize, json: bool) -> Result<()> {
    let root = &result.root;
    fn entry(n: &Node) -> ScanEntry<'_> {
        ScanEntry {
            path: &n.path,
            is_dir: n.is_dir,
            size: n.size,
            file_count: n.file_count,
        }
    }
    let report = ScanReport {
        schema: SCAN_SCHEMA,
        root: &root.path,
        size: root.size,
        file_count: root.file_count,
        unreadable: result.errors.len(),
        children: root.children.iter().take(top).map(entry).collect(),
    };
    if json {
        return print_json(&report);
    }
    println!(
        "{}  {} ({} files)",
        human_size(root.size),
        root.path.display(),
        root.file_count
    );
    for c in &report.children {
        let pct = if root.size == 0 {
            0.0
        } else {
            c.size as f64 * 100.0 / root.size as f64
        };
        println!(
            "{:>11}  {pct:5.1}%  {}",
            human_size(c.size),
            c.path.display()
        );
    }
    if report.unreadable > 0 {
        println!("({} entries could not be read)", report.unreadable);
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

pub fn print_suggest(result: &ScanResult, suggestions: &[Suggestion], json: bool) -> Result<()> {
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
    if json {
        return print_json(&report);
    }
    for s in suggestions {
        let idle = s
            .idle_days
            .map(|d| format!("idle {d}d"))
            .unwrap_or_default();
        println!(
            "{:>11}  {:<6}  {:>10}  {}  {}",
            human_size(s.size),
            safety_label(s.safety),
            idle,
            s.rule_name,
            s.path.display()
        );
    }
    println!(
        "\nsafe to delete: {}   needs review: {}",
        human_size(report.reclaimable.safe),
        human_size(report.reclaimable.review)
    );
    if !suggestions.is_empty() {
        println!("Run `susuharai clean <path>` to preview, then add --apply to delete.");
    }
    Ok(())
}

#[derive(Serialize)]
struct CleanReport<'a> {
    schema: &'static str,
    dry_run: bool,
    method: Method,
    selected: Vec<&'a Suggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcomes: Option<&'a [Outcome]>,
    freed: u64,
}

pub fn print_clean(
    selected: &[&Suggestion],
    outcomes: Option<&[Outcome]>,
    method: Method,
    json: bool,
) -> Result<()> {
    let freed = outcomes.map_or(0, |o| o.iter().filter(|x| x.ok).map(|x| x.size).sum());
    let report = CleanReport {
        schema: CLEAN_SCHEMA,
        dry_run: outcomes.is_none(),
        method,
        selected: selected.to_vec(),
        outcomes,
        freed,
    };
    if json {
        return print_json(&report);
    }
    match outcomes {
        None => {
            for s in selected {
                println!(
                    "would delete {:>11}  {}",
                    human_size(s.size),
                    s.path.display()
                );
            }
            let sum: u64 = selected.iter().map(|s| s.size).sum();
            println!(
                "\n{} in {} items. Add --apply to delete.",
                human_size(sum),
                selected.len()
            );
        }
        Some(outcomes) => {
            for o in outcomes {
                match &o.error {
                    None => println!("deleted {:>11}  {}", human_size(o.size), o.path.display()),
                    Some(e) => println!(
                        "FAILED  {:>11}  {}: {e}",
                        human_size(o.size),
                        o.path.display()
                    ),
                }
            }
            println!("\nfreed {}", human_size(freed));
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct RulesReport<'a> {
    schema: &'static str,
    rules: &'a [Rule],
}

pub fn print_rules(rules: &[Rule], json: bool) -> Result<()> {
    if json {
        return print_json(&RulesReport {
            schema: RULES_SCHEMA,
            rules,
        });
    }
    for r in rules {
        println!("{:<22} {:<6}  {}", r.id, safety_label(r.safety), r.name);
    }
    Ok(())
}
