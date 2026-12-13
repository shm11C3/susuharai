use std::path::PathBuf;

use serde::Serialize;

use crate::rules::Safety;
use crate::suggest::Suggestion;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
    /// Move to the OS trash / Recycle Bin, so the user can restore it.
    Trash,
    /// Delete immediately. Cannot be undone.
    Permanent,
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub path: PathBuf,
    pub size: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Picks the suggestions that may be cleaned at `max_safety`.
/// `Danger` items are never selected, whatever `max_safety` says.
pub fn select(suggestions: &[Suggestion], max_safety: Safety) -> Vec<&Suggestion> {
    let limit = max_safety.min(Safety::Review);
    suggestions.iter().filter(|s| s.safety <= limit).collect()
}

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

fn remove(path: &std::path::Path) -> std::io::Result<()> {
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

        assert!(!target.exists());
        assert!(outcomes[0].ok);
        assert!(!outcomes[1].ok && outcomes[1].error.is_some());
    }
}
