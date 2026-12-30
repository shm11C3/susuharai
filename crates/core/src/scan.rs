//! Parallel directory scanner that builds a size tree.
//!
//! A file with several hard links (common in pnpm stores and package
//! caches) is counted once: its size goes to the link with the smallest
//! path, and the other links count 0 bytes. On Windows only files
//! of 64 KiB or more are checked, which keeps the scan as fast as before.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::progress::{Place, Progress, outline};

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

/// Identifies a file across its hard links: (device or volume, file number).
type FileId = (u64, u64);

/// What a directory walk gathers besides the tree.
#[derive(Default)]
struct Found {
    errors: Vec<PathBuf>,
    /// Files with more than one hard link.
    links: Vec<(PathBuf, FileId)>,
}

impl Found {
    fn extend(&mut self, other: Self) {
        self.errors.extend(other.errors);
        self.links.extend(other.links);
    }
}

/// Scans `root` recursively, walking subdirectories in parallel.
///
/// Symbolic links and Windows junctions are not followed, so a link cannot
/// make the scan loop or count the same data twice. Hard-linked files are
/// counted once. Entries that cannot be read are skipped and listed in
/// [`ScanResult::errors`].
///
/// # Errors
///
/// Returns an error only if `root` itself cannot be read.
pub fn scan(root: &Path) -> std::io::Result<ScanResult> {
    Walk {
        progress: &Progress::default(),
        weights: HashMap::new(),
        on_dir: &|_| {},
    }
    .run(root)
}

/// Like [`scan`], but keeps `progress` up to date and calls `on_dir` with
/// every directory as soon as everything below it is scanned.
///
/// `on_dir` runs on the scanning threads and sees sizes that count every
/// hard link of a file.
///
/// # Errors
///
/// Returns an error only if `root` itself cannot be read.
pub fn scan_with(
    root: &Path,
    progress: &Progress,
    on_dir: &(dyn Fn(&Node) + Sync),
) -> std::io::Result<ScanResult> {
    let weights = if progress.needs_outline() {
        outline(root)
    } else {
        HashMap::new()
    };
    Walk {
        progress,
        weights,
        on_dir,
    }
    .run(root)
}

/// What every directory of one scan shares.
struct Walk<'a> {
    progress: &'a Progress,
    /// How to split the progress between directories; see [`outline`].
    weights: HashMap<PathBuf, u64>,
    on_dir: &'a (dyn Fn(&Node) + Sync),
}

impl Walk<'_> {
    fn run(&self, root: &Path) -> std::io::Result<ScanResult> {
        let meta = std::fs::symlink_metadata(root)?;
        let mut found = Found::default();
        let mut node = if meta.is_dir() {
            let place = self.progress.start(root);
            self.dir(root.to_path_buf(), meta.modified().ok(), &place, &mut found)
        } else {
            leaf(root.to_path_buf(), &meta, &mut found)
        };
        if !found.links.is_empty() {
            let others = links_after_the_first(found.links);
            count_links_once(&mut node, &others);
        }
        Ok(ScanResult {
            root: node,
            errors: found.errors,
        })
    }

    fn dir(
        &self,
        path: PathBuf,
        modified: Option<SystemTime>,
        place: &Place,
        found: &mut Found,
    ) -> Node {
        use rayon::iter::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};

        let mut files = Vec::new();
        let mut dirs = Vec::new();
        match std::fs::read_dir(&path) {
            Ok(entries) => {
                for entry in entries {
                    let Ok(entry) = entry else {
                        found.errors.push(path.clone());
                        continue;
                    };
                    let child = entry.path();
                    match entry.metadata() {
                        Ok(m) if m.file_type().is_symlink() => {}
                        Ok(m) if m.is_dir() => dirs.push((child, m.modified().ok())),
                        Ok(m) => files.push(leaf(child, &m, found)),
                        Err(_) => found.errors.push(child),
                    }
                }
            }
            Err(_) => found.errors.push(path.clone()),
        }

        let places = self.progress.listed(
            place,
            &files,
            dirs.iter().map(|(p, _)| p.as_path()),
            &self.weights,
        );
        let sub: Vec<(Node, Found)> = dirs
            .into_par_iter()
            .zip(places)
            .map(|((p, m), place)| {
                let mut sub_found = Found::default();
                (self.dir(p, m, &place, &mut sub_found), sub_found)
            })
            .collect();

        let mut children = files;
        for (node, sub_found) in sub {
            children.push(node);
            found.extend(sub_found);
        }
        children.sort_by_key(|c| std::cmp::Reverse(c.size));

        let node = Node {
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
        };
        (self.on_dir)(&node);
        node
    }
}

fn leaf(path: PathBuf, meta: &std::fs::Metadata, found: &mut Found) -> Node {
    if let Some(id) = hard_link_id(&path, meta) {
        found.links.push((path.clone(), id));
    }
    Node {
        path,
        is_dir: false,
        size: meta.len(),
        file_count: 1,
        latest_modified: meta.modified().ok(),
        children: Vec::new(),
    }
}

/// The file's id if it has more than one hard link.
#[cfg(unix)]
fn hard_link_id(_path: &Path, meta: &std::fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

/// Files smaller than this are not checked for hard links on Windows:
/// opening every file would make a scan several times slower, and small
/// files hold little of the space that hard links share.
#[cfg(windows)]
const MIN_LINK_CHECK: u64 = 64 * 1024;

/// The file's id if it has more than one hard link. Windows reports the
/// link count only through an open handle, so this opens the file without
/// asking for read access, which works even for files in use.
#[cfg(windows)]
fn hard_link_id(path: &Path, meta: &std::fs::Metadata) -> Option<FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_ALL: u32 = 0x7;
    if meta.len() < MIN_LINK_CHECK {
        return None;
    }
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(SHARE_ALL)
        .open(path)
        .ok()?;
    let info = winapi_util::file::information(&file).ok()?;
    (info.number_of_links() > 1).then(|| (info.volume_serial_number(), info.file_index()))
}

#[cfg(not(any(unix, windows)))]
const fn hard_link_id(_path: &Path, _meta: &std::fs::Metadata) -> Option<FileId> {
    None
}

/// The links that should count 0 bytes: for each file, every link except
/// the one with the smallest path. Choosing by path, not by where the scan
/// met it, keeps the owner the same when unrelated files change.
fn links_after_the_first(links: Vec<(PathBuf, FileId)>) -> HashSet<PathBuf> {
    let mut owner: HashMap<FileId, PathBuf> = HashMap::new();
    for (path, id) in &links {
        owner
            .entry(*id)
            .and_modify(|o| {
                if path < o {
                    o.clone_from(path);
                }
            })
            .or_insert_with(|| path.clone());
    }
    links
        .into_iter()
        .filter(|(path, id)| owner.get(id) != Some(path))
        .map(|(path, _)| path)
        .collect()
}

/// Zeroes the links in `others`, then fixes the directory sizes and order
/// above them. Returns the node's new size.
fn count_links_once(node: &mut Node, others: &HashSet<PathBuf>) -> u64 {
    if !node.is_dir {
        if others.contains(&node.path) {
            node.size = 0;
        }
        return node.size;
    }
    node.size = node
        .children
        .iter_mut()
        .map(|c| count_links_once(c, others))
        .sum();
    node.children.sort_by_key(|c| std::cmp::Reverse(c.size));
    node.size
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
    fn hard_linked_files_are_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a/data.bin"), 100_000);
        fs::create_dir_all(dir.path().join("b")).unwrap();
        fs::hard_link(dir.path().join("a/data.bin"), dir.path().join("b/data.bin")).unwrap();
        write(&dir.path().join("b/own.bin"), 10);

        let result = scan(dir.path()).unwrap();

        assert_eq!(result.root.size, 100_010, "the shared file counts once");
        let sizes: Vec<u64> = result.root.children.iter().map(|c| c.size).collect();
        assert_eq!(sizes.iter().sum::<u64>(), 100_010, "{sizes:?}");
        assert_eq!(result.root.file_count, 3, "every link is still a file");
    }

    #[test]
    fn the_same_link_keeps_a_shared_file_when_other_files_change() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a/shared.bin"), 100_000);
        fs::create_dir_all(dir.path().join("b")).unwrap();
        fs::hard_link(
            dir.path().join("a/shared.bin"),
            dir.path().join("b/shared.bin"),
        )
        .unwrap();
        write(&dir.path().join("a/one.bin"), 1);
        let size_of = |result: &ScanResult, name: &str| {
            result
                .root
                .children
                .iter()
                .find(|c| c.path.ends_with(name))
                .map(|c| c.size)
                .unwrap()
        };

        let before = scan(dir.path()).unwrap();
        write(&dir.path().join("b/two.bin"), 2);
        let after = scan(dir.path()).unwrap();

        assert_eq!(size_of(&before, "a"), 100_001);
        assert_eq!(size_of(&after, "a"), 100_001, "a keeps the shared file");
        assert_eq!(size_of(&after, "b"), 2);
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
