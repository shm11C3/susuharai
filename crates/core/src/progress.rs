//! What a running scan has found so far, for showing it while it grows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::scan::Node;

/// The whole scan, in the units of [`Progress::done`]. Every directory gets
/// a share of it; the shares are split without losing any to rounding.
const WHOLE: u64 = 1 << 36;
/// Levels below the root that [`Progress::tree`] shows.
const LIVE_DEPTH: usize = 4;
/// Files listed per directory in [`Progress::tree`], largest first.
const LIVE_FILES: usize = 100;
/// [`outline`] stops after the level that brings it to this many
/// directories. Listing them takes a small part of the time of a scan that
/// is long enough to watch.
const OUTLINE_DIRS: usize = 20_000;

/// Progress of one scan, written by [`scan_with`](crate::scan::scan_with)
/// and readable from any thread meanwhile.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    dirs: AtomicU64,
    /// Directories an earlier scan of the same folder met.
    expected_dirs: Option<u64>,
    root: OnceLock<Arc<LiveDir>>,
}

impl Progress {
    /// Progress for a folder that was scanned before, with that scan's
    /// [`Progress::dirs`]. The percentage is then more even than one
    /// estimated from the top of the tree.
    pub fn expecting(dirs: u64) -> Self {
        Self {
            expected_dirs: Some(dirs.max(1)),
            ..Self::default()
        }
    }

    /// How much of the scan is done, from 0 to 100. Never goes down.
    ///
    /// How long a scan takes is not known before it ends, so this is an
    /// estimate.
    pub fn percent(&self) -> u8 {
        let (done, whole) = self.expected_dirs.map_or_else(
            || (self.done.load(Ordering::Relaxed), WHOLE),
            |expected| (self.dirs(), expected),
        );
        u8::try_from(done.saturating_mul(100) / whole).map_or(100, |p| p.min(100))
    }

    /// Number of directories read so far.
    pub fn dirs(&self) -> u64 {
        self.dirs.load(Ordering::Relaxed)
    }

    /// The top levels of the tree with the sizes found so far, or `None`
    /// before anything was found.
    ///
    /// Sizes include everything read below a directory, but only its largest
    /// files are listed. A file with several hard links is counted once per
    /// link until the scan ends.
    pub fn tree(&self) -> Option<Node> {
        self.root
            .get()
            .map(|dir| dir.to_node())
            .filter(|node| node.size > 0)
    }

    /// Whether [`outline`] would improve [`Progress::percent`].
    pub(crate) const fn needs_outline(&self) -> bool {
        self.expected_dirs.is_none()
    }

    /// The scan root's place in the progress.
    pub(crate) fn start(&self, root: &Path) -> Place {
        let live = self.root.get_or_init(|| Arc::new(LiveDir::new(root)));
        Place {
            share: WHOLE,
            depth: 0,
            live: Arc::clone(live),
        }
    }

    /// Records that the directory at `place` was listed, and gives each of
    /// `subdirs` its place. `weights` comes from [`outline`]; directories
    /// missing from it weigh 1.
    pub(crate) fn listed<'a>(
        &self,
        place: &Place,
        files: &[Node],
        subdirs: impl Iterator<Item = &'a Path> + Clone,
        weights: &HashMap<PathBuf, u64>,
    ) -> Vec<Place> {
        let weight = |dir: &Path| weights.get(dir).copied().unwrap_or(1);
        let total = 1 + subdirs.clone().map(weight).sum::<u64>();
        let places: Vec<Place> = subdirs
            .map(|dir| Place {
                share: place.share * weight(dir) / total,
                depth: place.depth + 1,
                live: if place.depth < LIVE_DEPTH {
                    Arc::new(LiveDir::new(dir))
                } else {
                    Arc::clone(&place.live)
                },
            })
            .collect();

        place.live.add(files);
        if place.depth < LIVE_DEPTH {
            place.live.list(files, &places);
        } else if place.depth == LIVE_DEPTH {
            place.live.list(files, &[]);
        }
        let given: u64 = places.iter().map(|p| p.share).sum();
        self.done.fetch_add(place.share - given, Ordering::Relaxed);
        self.dirs.fetch_add(1, Ordering::Relaxed);
        places
    }
}

/// Where one directory belongs in the progress.
#[derive(Debug)]
pub(crate) struct Place {
    /// The part of [`WHOLE`] this directory and everything below it make up.
    share: u64,
    /// Levels below the scan root.
    depth: usize,
    /// The directory itself, or below [`LIVE_DEPTH`] the closest one above.
    live: Arc<LiveDir>,
}

/// A directory near the top of the tree while the scan runs.
#[derive(Debug)]
struct LiveDir {
    path: PathBuf,
    /// Bytes found here, without those in `entries.dirs`.
    size: AtomicU64,
    /// Files found here, without those in `entries.dirs`.
    file_count: AtomicU64,
    entries: Mutex<LiveEntries>,
}

#[derive(Debug, Default)]
struct LiveEntries {
    files: Vec<Node>,
    dirs: Vec<Arc<LiveDir>>,
}

impl LiveDir {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            size: AtomicU64::new(0),
            file_count: AtomicU64::new(0),
            entries: Mutex::default(),
        }
    }

    /// Counts `files`, found here or somewhere below.
    fn add(&self, files: &[Node]) {
        let size = files.iter().map(|f| f.size).sum();
        let count = files.iter().map(|f| f.file_count).sum();
        self.size.fetch_add(size, Ordering::Relaxed);
        self.file_count.fetch_add(count, Ordering::Relaxed);
    }

    /// Keeps the entries directly inside this directory for showing them.
    fn list(&self, files: &[Node], subdirs: &[Place]) {
        let mut largest: Vec<&Node> = files.iter().collect();
        largest.sort_by_key(|f| std::cmp::Reverse(f.size));
        let entries = LiveEntries {
            files: largest.into_iter().take(LIVE_FILES).cloned().collect(),
            dirs: subdirs.iter().map(|p| Arc::clone(&p.live)).collect(),
        };
        *self.entries.lock().unwrap_or_else(PoisonError::into_inner) = entries;
    }

    fn to_node(&self) -> Node {
        let (mut children, dirs) = {
            let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            (entries.files.clone(), entries.dirs.clone())
        };
        let mut size = self.size.load(Ordering::Relaxed);
        let mut file_count = self.file_count.load(Ordering::Relaxed);
        for node in dirs.iter().map(|d| d.to_node()).filter(|n| n.size > 0) {
            size += node.size;
            file_count += node.file_count;
            children.push(node);
        }
        children.sort_by_key(|c| std::cmp::Reverse(c.size));
        Node {
            path: self.path.clone(),
            is_dir: true,
            size,
            file_count,
            latest_modified: None,
            children,
        }
    }
}

/// Lists the top levels of `root` before a scan and returns, for each
/// directory met, how many directories were met in it (itself included).
///
/// A folder with many folders in it usually takes longer to scan, so these
/// numbers tell how to split the progress between folders.
pub(crate) fn outline(root: &Path) -> HashMap<PathBuf, u64> {
    use rayon::iter::{IntoParallelRefIterator, ParallelIterator};

    struct Dir {
        path: PathBuf,
        parent: usize,
        weight: u64,
    }
    let mut dirs = vec![Dir {
        path: root.to_path_buf(),
        parent: 0,
        weight: 1,
    }];
    let mut level = 0..1;
    while !level.is_empty() && dirs.len() < OUTLINE_DIRS {
        let below: Vec<Vec<PathBuf>> = dirs[level.clone()]
            .par_iter()
            .map(|dir| subdirs(&dir.path))
            .collect();
        let next = dirs.len();
        for (parent, paths) in level.zip(below) {
            dirs.extend(paths.into_iter().map(|path| Dir {
                path,
                parent,
                weight: 1,
            }));
        }
        level = next..dirs.len();
    }
    // Directories come after the one they are in, so going backwards adds
    // up a directory before it is added to its parent.
    for i in (1..dirs.len()).rev() {
        let Dir { parent, weight, .. } = dirs[i];
        dirs[parent].weight += weight;
    }
    dirs.into_iter().map(|d| (d.path, d.weight)).collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan_with;
    use std::fs;

    fn file(path: &str, size: u64) -> Node {
        Node {
            path: PathBuf::from(path),
            is_dir: false,
            size,
            file_count: 1,
            latest_modified: None,
            children: vec![],
        }
    }

    fn list(progress: &Progress, place: &Place, files: &[Node], dirs: &[&str]) -> Vec<Place> {
        let dirs = dirs.iter().map(|d| Path::new(*d));
        progress.listed(place, files, dirs, &HashMap::new())
    }

    #[test]
    fn percent_and_tree_grow_as_directories_are_listed() {
        let progress = Progress::default();
        assert_eq!(progress.percent(), 0);
        assert!(progress.tree().is_none(), "nothing was found yet");

        let root = progress.start(Path::new("/r"));
        let places = list(&progress, &root, &[file("/r/f", 10)], &["/r/a", "/r/b"]);
        let tree = progress.tree().unwrap();
        assert_eq!((tree.size, tree.children.len()), (10, 1));
        assert_eq!(progress.percent(), 33);

        list(&progress, &places[1], &[file("/r/b/f", 30)], &[]);
        let tree = progress.tree().unwrap();
        assert_eq!((tree.size, tree.file_count), (40, 2));
        assert_eq!(tree.children[0].path, Path::new("/r/b"));
        assert_eq!(progress.percent(), 66);

        list(&progress, &places[0], &[], &[]);
        assert_eq!(progress.percent(), 100);
    }

    #[test]
    fn files_below_the_shown_levels_count_for_the_directory_above() {
        let progress = Progress::default();
        let mut place = progress.start(Path::new("/r"));
        for _ in 0..LIVE_DEPTH + 2 {
            place = list(&progress, &place, &[], &["/r/x"]).remove(0);
        }
        list(&progress, &place, &[file("/r/x/deep", 7)], &[]);

        let mut node = progress.tree().unwrap();
        let mut depth = 0;
        while let Some(child) = node.children.pop() {
            node = child;
            depth += 1;
        }
        assert_eq!((depth, node.size), (LIVE_DEPTH, 7));
        assert_eq!(progress.percent(), 100);
    }

    #[test]
    fn an_expected_scan_goes_by_the_number_of_directories() {
        let progress = Progress::expecting(4);
        let root = progress.start(Path::new("/r"));
        let places = list(&progress, &root, &[], &["/r/a"]);
        assert_eq!(progress.percent(), 25);
        for _ in 0..5 {
            list(&progress, &places[0], &[], &[]);
        }
        assert_eq!(progress.percent(), 100, "more than expected is still 100");
    }

    #[test]
    fn outline_counts_the_directories_in_each_directory() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b/c")).unwrap();
        fs::create_dir_all(dir.path().join("d")).unwrap();

        let weights = outline(dir.path());

        assert_eq!(weights[dir.path()], 5);
        assert_eq!(weights[&dir.path().join("a")], 3);
        assert_eq!(weights[&dir.path().join("d")], 1);
    }

    #[test]
    fn a_finished_scan_is_at_100_percent_with_the_same_totals() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a/b/c/d/e/f/one", "a/two", "g/three", "four"] {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, [0; 10]).unwrap();
        }
        let progress = Progress::default();

        let result = scan_with(dir.path(), &progress, &|_| {}).unwrap();

        let tree = progress.tree().unwrap();
        assert_eq!(progress.percent(), 100);
        assert_eq!(progress.dirs(), 8);
        assert_eq!((tree.size, tree.file_count), (result.root.size, 4));
    }
}
