//! Scan history: snapshots of a tree saved over time, and what changed
//! between two of them ("what grew this week").
//!
//! A snapshot keeps the sizes of the folders near the top of the tree, not
//! the whole tree, so it stays small enough to keep hundreds of them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::rules::{Env, path_key};
use crate::scan::{Node, ScanResult};

/// `schema` of a saved snapshot.
pub const SNAPSHOT_SCHEMA: &str = "susuharai/snapshot/v1";
/// How many levels below the root a snapshot records.
pub const DEFAULT_DEPTH: usize = 3;
/// Entries smaller than this are left out of a snapshot.
pub const MIN_ENTRY: u64 = 1024 * 1024;
/// Snapshots kept per root; older ones are deleted when a new one is saved.
pub const MAX_SNAPSHOTS: usize = 400;
/// Overrides where history is stored.
pub const DATA_DIR_ENV: &str = "SUSUHARAI_DATA_DIR";
const APP_DIR: &str = "susuharai";

/// The sizes of a tree's top folders at one point in time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Always [`SNAPSHOT_SCHEMA`].
    pub schema: String,
    /// The scanned folder.
    pub root: PathBuf,
    /// When the scan finished, in seconds since the Unix epoch.
    pub taken_at: u64,
    /// Size of the whole tree in bytes.
    pub total: u64,
    /// Folders and files up to the recorded depth, largest first.
    pub entries: Vec<Entry>,
    /// Entries the scan could not read. Their sizes are missing, so a
    /// change against another snapshot may only mean they became readable
    /// or unreadable. Absent (0) in files written before it was recorded.
    #[serde(default)]
    pub unreadable: usize,
}

/// One recorded path and its size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Full path.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
}

impl Snapshot {
    /// Records `root` down to `depth` levels, skipping entries smaller than
    /// [`MIN_ENTRY`].
    pub fn from_tree(root: &Node, taken_at: u64, depth: usize) -> Self {
        let mut entries = Vec::new();
        collect(root, depth, &mut entries);
        entries.sort_by_key(|e| std::cmp::Reverse(e.size));
        Self {
            schema: SNAPSHOT_SCHEMA.to_owned(),
            root: root.path.clone(),
            taken_at,
            total: root.size,
            entries,
            unreadable: 0,
        }
    }

    /// Records a scan like [`Snapshot::from_tree`], keeping how many entries
    /// could not be read.
    pub fn from_scan(result: &ScanResult, taken_at: u64, depth: usize) -> Self {
        Self {
            unreadable: result.errors.len(),
            ..Self::from_tree(&result.root, taken_at, depth)
        }
    }
}

fn collect(node: &Node, depth: usize, out: &mut Vec<Entry>) {
    if depth == 0 {
        return;
    }
    for child in node.children.iter().filter(|c| c.size >= MIN_ENTRY) {
        out.push(Entry {
            path: child.path.clone(),
            size: child.size,
        });
        collect(child, depth - 1, out);
    }
}

/// How one path changed between two snapshots. A path missing from a
/// snapshot counts as 0 bytes there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Full path.
    pub path: PathBuf,
    /// Size in the older snapshot.
    pub before: u64,
    /// Size in the newer snapshot.
    pub after: u64,
}

impl Change {
    /// Bytes added (positive) or removed (negative).
    pub fn delta(&self) -> i128 {
        i128::from(self.after) - i128::from(self.before)
    }
}

/// Paths whose size changed from `old` to `new`, biggest change first.
///
/// Paths are compared the way the file system does: `C:\Data` and
/// `C:\data` are the same folder on Windows.
pub fn diff(old: &Snapshot, new: &Snapshot) -> Vec<Change> {
    let before: HashMap<String, u64> = old
        .entries
        .iter()
        .map(|e| (path_key(&e.path), e.size))
        .collect();
    let mut changes: Vec<Change> = new
        .entries
        .iter()
        .map(|e| Change {
            path: e.path.clone(),
            before: before.get(&path_key(&e.path)).copied().unwrap_or(0),
            after: e.size,
        })
        .collect();
    let in_new: HashSet<String> = new.entries.iter().map(|e| path_key(&e.path)).collect();
    changes.extend(
        old.entries
            .iter()
            .filter(|e| !in_new.contains(&path_key(&e.path)))
            .map(|e| Change {
                path: e.path.clone(),
                before: e.size,
                after: 0,
            }),
    );
    changes.retain(|c| c.before != c.after);
    changes.sort_by_key(|c| std::cmp::Reverse(c.delta().unsigned_abs()));
    changes
}

/// The snapshot to compare the newest of `snapshots` against.
///
/// It is the newest one taken at least `since_secs` before it, or else the
/// oldest. `snapshots` must be sorted oldest first. `None` when there are
/// fewer than two.
pub fn baseline(snapshots: &[Snapshot], since_secs: u64) -> Option<&Snapshot> {
    let (newest, older) = snapshots.split_last()?;
    let cutoff = newest.taken_at.saturating_sub(since_secs);
    older
        .iter()
        .rev()
        .find(|s| s.taken_at <= cutoff)
        .or_else(|| older.first())
}

/// A short, stable identifier of a scanned root, used to name its history
/// folder and its scheduled watch.
pub fn root_id(root: &Path) -> String {
    format!("{:016x}", fnv1a(path_key(root).as_bytes()))
}

/// Where susuharai keeps its data: `$SUSUHARAI_DATA_DIR`, or the platform's
/// per-user data folder.
pub fn data_dir(env: &Env) -> Option<PathBuf> {
    let var = |name: &str| {
        env.vars
            .get(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var(DATA_DIR_ENV) {
        return Some(dir);
    }
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        env.home.as_ref()?.join("Library/Application Support")
    } else {
        var("XDG_DATA_HOME").or_else(|| env.home.as_ref().map(|h| h.join(".local/share")))?
    };
    Some(base.join(APP_DIR))
}

/// Something went wrong reading or writing history.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    /// A file or folder could not be read or written.
    #[error("cannot access {}", path.display())]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What failed.
        #[source]
        source: std::io::Error,
    },
    /// A snapshot file is not valid.
    #[error("invalid snapshot {}", path.display())]
    Invalid {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        #[source]
        source: serde_json::Error,
    },
}

/// Snapshots on disk, one folder per scanned root.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// A store under `data_dir` (see [`data_dir`]).
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("history"),
        }
    }

    /// The folder holding `root`'s snapshots.
    pub fn root_dir(&self, root: &Path) -> PathBuf {
        self.dir.join(root_id(root))
    }

    /// Saves `snapshot` and deletes the oldest ones beyond [`MAX_SNAPSHOTS`].
    ///
    /// # Errors
    ///
    /// Returns [`HistoryError::Io`] if the folder or file cannot be written.
    pub fn save(&self, snapshot: &Snapshot) -> Result<PathBuf, HistoryError> {
        let dir = self.root_dir(&snapshot.root);
        std::fs::create_dir_all(&dir).map_err(|source| HistoryError::Io {
            path: dir.clone(),
            source,
        })?;
        let path = dir.join(format!("{}.json", snapshot.taken_at));
        let json = serde_json::to_vec(snapshot).map_err(|source| HistoryError::Invalid {
            path: path.clone(),
            source,
        })?;
        std::fs::write(&path, json).map_err(|source| HistoryError::Io {
            path: path.clone(),
            source,
        })?;
        Self::prune(&dir)?;
        Ok(path)
    }

    /// `root`'s snapshots, oldest first. Empty when none were saved.
    ///
    /// # Errors
    ///
    /// Returns [`HistoryError::Io`] if the folder cannot be read and
    /// [`HistoryError::Invalid`] for a snapshot that is not valid JSON.
    pub fn list(&self, root: &Path) -> Result<Vec<Snapshot>, HistoryError> {
        let mut snapshots = Vec::new();
        for path in snapshot_files(&self.root_dir(root))? {
            let bytes = std::fs::read(&path).map_err(|source| HistoryError::Io {
                path: path.clone(),
                source,
            })?;
            let snapshot = serde_json::from_slice(&bytes)
                .map_err(|source| HistoryError::Invalid { path, source })?;
            snapshots.push(snapshot);
        }
        snapshots.sort_by_key(|s: &Snapshot| s.taken_at);
        Ok(snapshots)
    }

    fn prune(dir: &Path) -> Result<(), HistoryError> {
        let files = snapshot_files(dir)?;
        let excess = files.len().saturating_sub(MAX_SNAPSHOTS);
        for path in files.into_iter().take(excess) {
            std::fs::remove_file(&path).map_err(|source| HistoryError::Io { path, source })?;
        }
        Ok(())
    }
}

/// Snapshot files in `dir`, oldest first (their names are timestamps).
fn snapshot_files(dir: &Path) -> Result<Vec<PathBuf>, HistoryError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(HistoryError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter_map(|p| {
            let stamp = p.file_stem()?.to_str()?.parse().ok()?;
            (p.extension()? == "json").then_some((stamp, p))
        })
        .collect();
    files.sort();
    Ok(files.into_iter().map(|(_, p)| p).collect())
}

/// 64-bit FNV-1a: a hash that stays the same across Rust versions, so
/// folder names on disk do not change after an upgrade.
fn fnv1a(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    bytes
        .iter()
        .fold(OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(PRIME))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn node(path: &str, size: u64, children: Vec<Node>) -> Node {
        Node {
            path: PathBuf::from(path),
            is_dir: !children.is_empty(),
            size,
            file_count: 1,
            latest_modified: None,
            children,
        }
    }

    fn snapshot(taken_at: u64, entries: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            schema: SNAPSHOT_SCHEMA.to_owned(),
            root: PathBuf::from("/r"),
            taken_at,
            total: entries.iter().map(|(_, s)| s).sum(),
            entries: entries
                .iter()
                .map(|(p, s)| Entry {
                    path: PathBuf::from(p),
                    size: *s,
                })
                .collect(),
            unreadable: 0,
        }
    }

    #[test]
    fn snapshot_records_large_entries_down_to_the_depth() {
        let tree = node(
            "/r",
            10 * MIB,
            vec![
                node(
                    "/r/a",
                    8 * MIB,
                    vec![node(
                        "/r/a/b",
                        8 * MIB,
                        vec![node("/r/a/b/c", 8 * MIB, vec![])],
                    )],
                ),
                node("/r/tiny", 10, vec![]),
            ],
        );

        let s = Snapshot::from_tree(&tree, 7, 2);

        let paths: Vec<_> = s.entries.iter().map(|e| e.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["/r/a", "/r/a/b"]);
        assert_eq!((s.total, s.taken_at), (10 * MIB, 7));
    }

    #[test]
    fn diff_lists_growth_shrinkage_and_new_or_gone_paths() {
        let old = snapshot(1, &[("/r/a", 5), ("/r/b", 9), ("/r/gone", 4)]);
        let new = snapshot(2, &[("/r/a", 25), ("/r/b", 9), ("/r/new", 2)]);

        let changes = diff(&old, &new);

        let summary: Vec<_> = changes
            .iter()
            .map(|c| (c.path.to_str().unwrap(), c.delta()))
            .collect();
        assert_eq!(summary, [("/r/a", 20), ("/r/gone", -4), ("/r/new", 2)]);
    }

    #[test]
    fn baseline_is_the_newest_snapshot_old_enough() {
        let snaps = [
            snapshot(10, &[]),
            snapshot(50, &[]),
            snapshot(90, &[]),
            snapshot(100, &[]),
        ];

        assert_eq!(baseline(&snaps, 40).map(|s| s.taken_at), Some(50));
        assert_eq!(baseline(&snaps, 1000).map(|s| s.taken_at), Some(10));
        assert_eq!(baseline(&snaps[..1], 0), None);
    }

    #[test]
    fn data_dir_prefers_the_override() {
        let env = Env {
            home: Some(PathBuf::from("/home/me")),
            vars: [
                (DATA_DIR_ENV.to_owned(), "/data".to_owned()),
                ("LOCALAPPDATA".to_owned(), "/local".to_owned()),
                ("XDG_DATA_HOME".to_owned(), "/xdg".to_owned()),
            ]
            .into(),
        };
        assert_eq!(data_dir(&env), Some(PathBuf::from("/data")));

        let mut env = env;
        env.vars.remove(DATA_DIR_ENV);
        let expected = if cfg!(windows) {
            "/local/susuharai"
        } else if cfg!(target_os = "macos") {
            "/home/me/Library/Application Support/susuharai"
        } else {
            "/xdg/susuharai"
        };
        assert_eq!(data_dir(&env), Some(PathBuf::from(expected)));
    }

    #[test]
    fn store_saves_lists_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert!(
            store.list(Path::new("/r")).unwrap().is_empty(),
            "no history yet"
        );

        for t in [30, 10, 20] {
            store.save(&snapshot(t, &[("/r/a", t)])).unwrap();
        }
        let listed: Vec<_> = store
            .list(Path::new("/r"))
            .unwrap()
            .iter()
            .map(|s| s.taken_at)
            .collect();
        assert_eq!(listed, [10, 20, 30]);

        for t in 0..=u64::try_from(MAX_SNAPSHOTS).unwrap() {
            store.save(&snapshot(100 + t, &[])).unwrap();
        }
        let listed = store.list(Path::new("/r")).unwrap();
        assert_eq!(listed.len(), MAX_SNAPSHOTS);
        assert_eq!(listed[0].taken_at, 101, "the oldest are pruned");
    }

    #[test]
    fn diff_matches_paths_like_the_file_system_does() {
        let old = snapshot(1, &[("/r/Data", 5)]);
        let new = snapshot(2, &[("/r/data", 5)]);

        let changes = diff(&old, &new);

        if cfg!(any(windows, target_os = "macos")) {
            assert!(changes.is_empty(), "same folder: {changes:?}");
        } else {
            assert_eq!(changes.len(), 2, "different folders: {changes:?}");
        }
    }

    #[test]
    fn snapshots_record_unreadable_entries_and_read_older_files() {
        let result = ScanResult {
            root: node("/r", 0, vec![]),
            errors: vec![PathBuf::from("/r/locked")],
        };
        assert_eq!(Snapshot::from_scan(&result, 1, 1).unreadable, 1);

        let old_format =
            r#"{"schema":"susuharai/snapshot/v1","root":"/r","taken_at":1,"total":0,"entries":[]}"#;
        let parsed: Snapshot = serde_json::from_str(old_format).unwrap();
        assert_eq!(parsed.unreadable, 0);
    }

    #[test]
    fn folder_names_are_stable() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
