//! Deleting suggested items, permanently or to the trash.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::rules::{Safety, path_starts_with};
use crate::suggest::Suggestion;

/// How to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
    /// Move to the OS trash / Recycle Bin, so the user can restore it. The
    /// space is freed only once the trash is emptied.
    Trash,
    /// Delete immediately. Cannot be undone.
    Permanent,
}

/// What happened to one item.
#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    /// The item that was deleted, or that failed to delete.
    pub path: PathBuf,
    /// Its size in bytes, as scanned.
    pub size: u64,
    /// Whether it was deleted.
    pub ok: bool,
    /// Why it was not deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Picks the suggestions that may be cleaned at `max_safety`.
/// `Danger` items are never selected, whatever `max_safety` says.
pub fn select(suggestions: &[Suggestion], max_safety: Safety) -> Vec<&Suggestion> {
    let limit = max_safety.min(Safety::Review);
    suggestions.iter().filter(|s| s.safety <= limit).collect()
}

/// The items a user has chosen to delete, out of a list of suggestions.
///
/// `Danger` suggestions are left out, so they can never be selected, and
/// items can be locked when they cannot be deleted right now. The selection
/// keeps the order of the suggestions (largest first).
#[derive(Debug, Clone, Default)]
pub struct Plan {
    entries: Vec<PlanEntry>,
}

#[derive(Debug, Clone)]
struct PlanEntry {
    item: Suggestion,
    mark: Mark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Selected,
    Unselected,
    /// Cannot be selected, for example because a running program uses it.
    Locked,
}

impl Plan {
    /// A plan over `suggestions` with every item up to `preselect` already
    /// selected.
    pub fn new(suggestions: &[Suggestion], preselect: Safety) -> Self {
        let entries = suggestions
            .iter()
            .filter(|s| s.safety < Safety::Danger)
            .map(|s| PlanEntry {
                item: s.clone(),
                mark: if s.safety <= preselect {
                    Mark::Selected
                } else {
                    Mark::Unselected
                },
            })
            .collect();
        Self { entries }
    }

    /// Selects or deselects the item at `path` and returns whether it is now
    /// selected. Paths that are not selectable stay unselected.
    pub fn toggle(&mut self, path: &Path) -> bool {
        self.entries
            .iter_mut()
            .find(|e| e.item.path == path)
            .is_some_and(|e| {
                e.mark = match e.mark {
                    Mark::Selected => Mark::Unselected,
                    Mark::Unselected => Mark::Selected,
                    Mark::Locked => Mark::Locked,
                };
                e.mark == Mark::Selected
            })
    }

    /// Deselects and locks every item that contains `inner`, such as the
    /// folder holding the running program, which the OS will not let go of.
    pub fn lock_containing(&mut self, inner: &Path) {
        for e in &mut self.entries {
            if path_starts_with(inner, &e.item.path) {
                e.mark = Mark::Locked;
            }
        }
    }

    /// Whether the item at `path` is selected.
    pub fn is_selected(&self, path: &Path) -> bool {
        self.has_mark(path, Mark::Selected)
    }

    /// Whether the item at `path` is locked by [`Plan::lock_containing`].
    pub fn is_locked(&self, path: &Path) -> bool {
        self.has_mark(path, Mark::Locked)
    }

    fn has_mark(&self, path: &Path, mark: Mark) -> bool {
        self.entries
            .iter()
            .any(|e| e.mark == mark && e.item.path == path)
    }

    /// The selected items, largest first.
    pub fn selected(&self) -> impl Iterator<Item = &Suggestion> {
        self.entries
            .iter()
            .filter(|e| e.mark == Mark::Selected)
            .map(|e| &e.item)
    }

    /// Number of selected items.
    pub fn selected_count(&self) -> usize {
        self.selected().count()
    }

    /// Bytes freed by deleting every selected item.
    pub fn selected_size(&self) -> u64 {
        self.selected().map(|s| s.size).sum()
    }
}

/// Deletes every item with `method` and reports each result. A failure
/// does not stop the remaining items.
pub fn apply(items: &[&Suggestion], method: Method) -> Vec<Outcome> {
    items
        .iter()
        .map(|s| {
            let result = match method {
                Method::Trash => trash::delete(&s.path).map_err(|e| e.to_string()),
                Method::Permanent => remove(&s.path).map_err(|e| e.to_string()),
            };
            Outcome {
                path: s.path.clone(),
                size: s.size,
                ok: result.is_ok(),
                error: result.err(),
            }
        })
        .collect()
}

fn remove(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Category;

    fn suggestion(path: PathBuf, safety: Safety) -> Suggestion {
        Suggestion {
            path,
            size: 10,
            file_count: 1,
            idle_days: None,
            rule_id: "t".into(),
            rule_name: "t".into(),
            category: Category::Other,
            safety,
            regenerable: true,
            reason: String::new(),
            how_to_clean: None,
        }
    }

    #[test]
    fn select_respects_safety_and_never_picks_danger() {
        let all = [
            suggestion("a".into(), Safety::Safe),
            suggestion("b".into(), Safety::Review),
            suggestion("c".into(), Safety::Danger),
        ];
        let names = |v: Vec<&Suggestion>| v.iter().map(|s| s.path.clone()).collect::<Vec<_>>();

        assert_eq!(names(select(&all, Safety::Safe)), [PathBuf::from("a")]);
        assert_eq!(
            names(select(&all, Safety::Danger)),
            [PathBuf::from("a"), PathBuf::from("b")]
        );
    }

    fn candidates() -> [Suggestion; 3] {
        [
            suggestion("a".into(), Safety::Safe),
            suggestion("b".into(), Safety::Review),
            suggestion("c".into(), Safety::Danger),
        ]
    }

    fn selected_paths(plan: &Plan) -> Vec<PathBuf> {
        plan.selected().map(|s| s.path.clone()).collect()
    }

    #[test]
    fn plan_preselects_up_to_the_given_safety() {
        let plan = Plan::new(&candidates(), Safety::Safe);

        assert_eq!(selected_paths(&plan), [PathBuf::from("a")]);
        assert_eq!(plan.selected_size(), 10);
        assert_eq!(plan.selected_count(), 1);
    }

    #[test]
    fn plan_toggles_review_items_but_never_danger() {
        let mut plan = Plan::new(&candidates(), Safety::Safe);

        assert!(plan.toggle(Path::new("b")), "review items can be added");
        assert!(plan.is_selected(Path::new("b")), "b is now selected");
        assert!(!plan.toggle(Path::new("a")), "a second toggle removes");
        assert!(!plan.toggle(Path::new("c")), "danger items cannot be added");
        assert!(!plan.toggle(Path::new("zzz")), "unknown paths are ignored");

        assert_eq!(selected_paths(&plan), [PathBuf::from("b")]);
    }

    #[test]
    fn locking_deselects_items_that_contain_the_path_and_keeps_them_off() {
        let items = [
            suggestion(PathBuf::from("/p/target/release"), Safety::Safe),
            suggestion(PathBuf::from("/p/target/debug"), Safety::Safe),
        ];
        let mut plan = Plan::new(&items, Safety::Safe);

        plan.lock_containing(Path::new("/p/target/release/app.exe"));

        assert!(
            plan.is_locked(Path::new("/p/target/release")),
            "release holds the exe"
        );
        assert!(
            !plan.is_locked(Path::new("/p/target/debug")),
            "debug does not"
        );
        assert!(
            !plan.toggle(Path::new("/p/target/release")),
            "a locked item cannot be selected"
        );
        assert_eq!(selected_paths(&plan), [PathBuf::from("/p/target/debug")]);
    }

    #[test]
    fn plan_keeps_the_order_of_the_suggestions() {
        let mut plan = Plan::new(&candidates(), Safety::Danger);
        plan.toggle(Path::new("a"));
        plan.toggle(Path::new("a"));

        assert_eq!(
            selected_paths(&plan),
            [PathBuf::from("a"), PathBuf::from("b")]
        );
    }

    #[test]
    fn permanent_delete_removes_directory_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target/debug");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("x.bin"), [0u8; 4]).unwrap();
        let items = [
            suggestion(target.clone(), Safety::Safe),
            suggestion(dir.path().join("missing"), Safety::Safe),
        ];
        let refs: Vec<_> = items.iter().collect();

        let outcomes = apply(&refs, Method::Permanent);

        assert!(!target.exists(), "the directory should be gone");
        assert!(outcomes[0].ok, "{:?}", outcomes[0]);
        assert!(
            !outcomes[1].ok && outcomes[1].error.is_some(),
            "{:?}",
            outcomes[1]
        );
    }
}
