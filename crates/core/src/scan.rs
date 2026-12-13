//! Parallel directory scanner that builds a size tree.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One file or directory in a scanned tree. Directory sizes are the sum of
/// everything below them.
#[derive(Debug, Clone)]
pub struct Node {
    /// Full path of the entry.
    pub path: PathBuf,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Size in bytes; for a directory, the total of everything below it.
    pub size: u64,
    /// Number of files at or below this entry.
    pub file_count: u64,
    /// Most recent modification time of this entry or anything below it.
    pub latest_modified: Option<SystemTime>,
    /// Entries directly inside a directory, largest first. Empty for files.
    pub children: Vec<Self>,
}

/// Result of a scan: the tree plus the paths that could not be read.
#[derive(Debug, Clone)]
pub struct ScanResult {
    /// The scanned tree.
    pub root: Node,
    /// Entries that could not be read and are missing from the tree.
    pub errors: Vec<PathBuf>,
}

/// Scans `root` recursively, walking subdirectories in parallel.
///
/// Symbolic links and Windows junctions are not followed, so a link cannot
/// make the scan loop or count the same data twice. Entries that cannot be
/// read are skipped and listed in [`ScanResult::errors`].
///
/// # Errors
///
/// Returns the I/O error when `root` itself cannot be read.
pub fn scan(root: &Path) -> std::io::Result<ScanResult> {
    let meta = std::fs::symlink_metadata(root)?;
    let mut errors = Vec::new();
    let node = if meta.is_dir() {
        scan_dir(root.to_path_buf(), meta.modified().ok(), &mut errors)
    } else {
        leaf(root.to_path_buf(), &meta)
    };
    Ok(ScanResult { root: node, errors })
}

fn leaf(path: PathBuf, meta: &std::fs::Metadata) -> Node {
    Node {
        path,
        is_dir: false,
        size: meta.len(),
        file_count: 1,
        latest_modified: meta.modified().ok(),
        children: Vec::new(),
    }
}

fn scan_dir(path: PathBuf, modified: Option<SystemTime>, errors: &mut Vec<PathBuf>) -> Node {
    use rayon::iter::{IntoParallelIterator, ParallelIterator};

    let mut files = Vec::new();
    let mut dirs = Vec::new();
    match std::fs::read_dir(&path) {
        Ok(entries) => {
            for entry in entries {
                let Ok(entry) = entry else {
                    errors.push(path.clone());
                    continue;
                };
                let child = entry.path();
                match entry.metadata() {
                    Ok(m) if m.file_type().is_symlink() => {}
                    Ok(m) if m.is_dir() => dirs.push((child, m.modified().ok())),
                    Ok(m) => files.push(leaf(child, &m)),
                    Err(_) => errors.push(child),
                }
            }
        }
        Err(_) => errors.push(path.clone()),
    }

    let sub: Vec<(Node, Vec<PathBuf>)> = dirs
        .into_par_iter()
        .map(|(p, m)| {
            let mut errs = Vec::new();
            (scan_dir(p, m, &mut errs), errs)
        })
        .collect();

    let mut children = files;
    for (node, errs) in sub {
        children.push(node);
        errors.extend(errs);
    }
    children.sort_by_key(|c| std::cmp::Reverse(c.size));

    Node {
        size: children.iter().map(|c| c.size).sum(),
        file_count: children.iter().map(|c| c.file_count).sum(),
        latest_modified: children
            .iter()
            .filter_map(|c| c.latest_modified)
            .chain(modified)
            .max(),
        path,
        is_dir: true,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn directory_size_is_sum_of_all_files_below_it() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a.bin"), 100);
        write(&dir.path().join("sub/b.bin"), 50);
        write(&dir.path().join("sub/deeper/c.bin"), 25);

        let result = scan(dir.path()).unwrap();

        assert_eq!(result.root.size, 175);
        assert_eq!(result.root.file_count, 3);
        assert_eq!(result.errors, Vec::<PathBuf>::new());
    }

    #[test]
    fn children_are_sorted_largest_first() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("small.bin"), 10);
        write(&dir.path().join("big/x.bin"), 1000);

        let result = scan(dir.path()).unwrap();
        let names: Vec<_> = result
            .root
            .children
            .iter()
            .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();

        assert_eq!(names, ["big", "small.bin"]);
        assert!(result.root.children[0].is_dir, "big should be a directory");
    }

    #[test]
    fn scanning_a_file_returns_a_single_leaf() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("only.bin");
        write(&file, 42);

        let result = scan(&file).unwrap();

        assert!(!result.root.is_dir, "a file is not a directory");
        assert_eq!(result.root.size, 42);
        assert_eq!(result.root.children.len(), 0);
    }

    #[test]
    fn missing_root_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            scan(&dir.path().join("nope")).is_err(),
            "scanning a missing path must fail"
        );
    }

    #[test]
    fn latest_modified_is_propagated_to_parents() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("sub/file.bin"), 1);

        let result = scan(dir.path()).unwrap();
        let file_time = result.root.children[0].children[0].latest_modified;

        assert!(file_time.is_some(), "the file has a modification time");
        assert!(
            result.root.latest_modified >= file_time,
            "root {:?} < file {file_time:?}",
            result.root.latest_modified
        );
    }
}
