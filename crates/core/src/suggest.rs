//! Turns a scanned tree and a rule set into explained suggestions.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use serde::Serialize;

use crate::rules::{Category, Rule, RuleSet, Safety};
use crate::scan::Node;

const SECS_PER_DAY: u64 = 24 * 60 * 60;

/// One thing that could be deleted, with the reason it is considered safe or
/// not. This is the unit both people and AI agents act on.
#[derive(Debug, Clone, Serialize)]
pub struct Suggestion {
    /// The file or directory to delete.
    pub path: PathBuf,
    /// Bytes freed by deleting it.
    pub size: u64,
    /// Number of files it contains.
    pub file_count: u64,
    /// Days since anything below `path` was last modified.
    pub idle_days: Option<u64>,
    /// Id of the rule that matched.
    pub rule_id: String,
    /// Name of the rule that matched.
    pub rule_name: String,
    /// What kind of data it is.
    pub category: Category,
    /// How safe deleting it is.
    pub safety: Safety,
    /// Whether a tool recreates it on demand.
    pub regenerable: bool,
    /// Why it can go, in plain language.
    pub reason: String,
    /// The recommended way to clean, if better than deleting the files.
    pub how_to_clean: Option<String>,
}

/// Walks the tree and returns every match, largest first.
///
/// Once a rule matches a directory its contents are not examined again, so
/// nested matches (a `node_modules` inside a `node_modules`) are never
/// counted twice.
pub fn suggest(root: &Node, rules: &RuleSet, now: SystemTime) -> Vec<Suggestion> {
    let mut out = Vec::new();
    collect(root, rules, now, &mut out);
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out
}

fn collect(node: &Node, rules: &RuleSet, now: SystemTime, out: &mut Vec<Suggestion>) {
    if let Some(rule) = rules.match_node(node) {
        out.push(suggestion(node, rule, now));
        return;
    }
    for child in &node.children {
        collect(child, rules, now, out);
    }
}

fn suggestion(node: &Node, rule: &Rule, now: SystemTime) -> Suggestion {
    Suggestion {
        path: node.path.clone(),
        size: node.size,
        file_count: node.file_count,
        idle_days: node
            .latest_modified
            .and_then(|t| now.duration_since(t).ok())
            .map(|d| d.as_secs() / SECS_PER_DAY),
        rule_id: rule.id.clone(),
        rule_name: rule.name.clone(),
        category: rule.category,
        safety: rule.safety,
        regenerable: rule.regenerable,
        reason: rule.reason.clone(),
        how_to_clean: rule.how_to_clean.clone(),
    }
}

/// Suggestions gathered while a scan runs, for showing them early.
/// [`suggest`] on the finished tree gives the final list.
#[derive(Debug, Default)]
pub struct LiveSuggestions {
    found: Mutex<Vec<Suggestion>>,
}

impl LiveSuggestions {
    /// Checks a directory that was just scanned, and the files in it. Call
    /// it for every directory, from
    /// [`scan_with`](crate::scan::scan_with)'s `on_dir`.
    pub fn offer(&self, dir: &Node, rules: &RuleSet, now: SystemTime) {
        if let Some(rule) = rules.match_node(dir) {
            let new = suggestion(dir, rule, now);
            let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
            // Matches inside a match are not counted twice.
            found.retain(|s| !s.path.starts_with(&dir.path));
            found.push(new);
            drop(found);
            return;
        }
        for file in dir.children.iter().filter(|c| !c.is_dir) {
            if let Some(rule) = rules.match_node(file) {
                let new = suggestion(file, rule, now);
                self.found
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(new);
            }
        }
    }

    /// What was found so far, largest first.
    pub fn list(&self) -> Vec<Suggestion> {
        let mut found = self
            .found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        found.sort_by_key(|s| std::cmp::Reverse(s.size));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::Progress;
    use crate::rules::{Env, builtin_rules};
    use crate::scan::{scan, scan_with};
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; bytes]).unwrap();
    }

    fn project_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let rs = dir.path().join("rs");
        write(&rs.join("Cargo.toml"), 1);
        write(&rs.join("src/main.rs"), 1);
        write(&rs.join("target/debug/app.exe"), 500);
        write(&rs.join("target/release/app.exe"), 300);
        let js = dir.path().join("js");
        write(&js.join("package.json"), 1);
        write(&js.join("package-lock.json"), 1);
        write(&js.join("node_modules/a/index.js"), 200);
        write(&js.join("node_modules/a/package.json"), 1);
        write(&js.join("node_modules/a/node_modules/b/index.js"), 100);
        dir
    }

    #[test]
    fn finds_build_artifacts_largest_first() {
        let dir = project_tree();
        let tree = scan(dir.path()).unwrap().root;
        let rules = RuleSet::new(builtin_rules(), &Env::default());

        let found = suggest(&tree, &rules, SystemTime::now());
        let summary: Vec<_> = found
            .iter()
            .map(|s| (s.rule_id.as_str(), s.size, s.safety))
            .collect();

        assert_eq!(
            summary,
            [
                ("rust-target-profile", 500, Safety::Safe),
                // A project stops working without its dependencies, so they
                // are never cleaned by default.
                ("node-modules", 301, Safety::Review),
                ("rust-target-profile", 300, Safety::Safe)
            ]
        );
        assert!(found.iter().all(|s| s.regenerable), "{found:?}");
    }

    #[test]
    fn suggestions_gathered_during_a_scan_match_the_final_ones() {
        let dir = project_tree();
        let rules = RuleSet::new(builtin_rules(), &Env::default());
        let now = SystemTime::now();
        let live = LiveSuggestions::default();

        let tree = scan_with(dir.path(), &Progress::default(), &|d| {
            live.offer(d, &rules, now);
        })
        .unwrap()
        .root;

        let paths = |list: Vec<Suggestion>| -> Vec<_> {
            list.into_iter().map(|s| (s.path, s.size)).collect()
        };
        assert_eq!(paths(live.list()), paths(suggest(&tree, &rules, now)));
    }

    #[test]
    fn idle_days_counts_from_latest_modification() {
        let dir = project_tree();
        let tree = scan(dir.path()).unwrap().root;
        let rules = RuleSet::new(builtin_rules(), &Env::default());
        let later = SystemTime::now() + Duration::from_hours(3 * 24) + Duration::from_mins(1);

        let found = suggest(&tree, &rules, later);

        assert!(found.iter().all(|s| s.idle_days == Some(3)), "{found:?}");
    }

    #[test]
    fn source_files_are_never_suggested() {
        let dir = project_tree();
        let tree = scan(dir.path()).unwrap().root;
        let rules = RuleSet::new(builtin_rules(), &Env::default());

        let found = suggest(&tree, &rules, SystemTime::now());

        assert!(
            found
                .iter()
                .all(|s| !s.path.ends_with("src") && !s.path.ends_with("Cargo.toml")),
            "{found:?}"
        );
    }
}
