//! Alerts: low free space on a drive, and sudden growth of a scanned tree.

use std::path::Path;

use serde::Serialize;

use crate::format::{human_size, ratio, signed_size};
use crate::history::{Snapshot, baseline};

/// Free and total bytes of the drive holding a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiskSpace {
    /// Bytes the current user can still write.
    pub available: u64,
    /// Size of the drive.
    pub total: u64,
}

/// Reads the free space of the drive holding `path`.
///
/// # Errors
///
/// Returns the I/O error if the drive cannot be queried.
pub fn disk_space(path: &Path) -> std::io::Result<DiskSpace> {
    let stats = fs4::statvfs(path)?;
    Ok(DiskSpace {
        available: stats.available_space(),
        total: stats.total_space(),
    })
}

/// When to raise an alert. A `None` threshold is not checked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Alert when fewer bytes than this are free.
    pub min_free_bytes: Option<u64>,
    /// Alert when less than this share of the drive (0.0 to 1.0) is free.
    pub min_free_ratio: Option<f64>,
    /// Alert when the tree grew by at least this many bytes...
    pub growth_bytes: Option<u64>,
    /// ...compared with the snapshot taken this many seconds earlier.
    pub growth_window_secs: u64,
}

/// Something worth telling the user about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Alert {
    /// The drive is running out of space.
    LowSpace {
        /// Bytes still free.
        available: u64,
        /// Size of the drive.
        total: u64,
    },
    /// The tree grew quickly.
    Growth {
        /// When the earlier snapshot was taken (Unix seconds).
        from: u64,
        /// When the newer snapshot was taken (Unix seconds).
        to: u64,
        /// Size in the earlier snapshot.
        before: u64,
        /// Size in the newer snapshot.
        after: u64,
    },
}

impl Alert {
    /// A one-line message for a notification.
    pub fn message(&self) -> String {
        match self {
            Self::LowSpace { available, total } => format!(
                "Only {} free of {} ({:.0}%).",
                human_size(*available),
                human_size(*total),
                ratio(*available, *total) * 100.0
            ),
            Self::Growth { before, after, .. } => format!(
                "Grew {} to {}.",
                signed_size(i128::from(*after) - i128::from(*before)),
                human_size(*after)
            ),
        }
    }
}

/// Checks `space` and the newest of `snapshots` (oldest first) against
/// `thresholds`.
pub fn check(
    space: Option<DiskSpace>,
    snapshots: &[Snapshot],
    thresholds: &Thresholds,
) -> Vec<Alert> {
    let mut alerts = Vec::new();
    if let Some(DiskSpace { available, total }) = space {
        let too_few_bytes = thresholds.min_free_bytes.is_some_and(|min| available < min);
        let too_small_share = thresholds
            .min_free_ratio
            .is_some_and(|min| ratio(available, total) < min);
        if too_few_bytes || too_small_share {
            alerts.push(Alert::LowSpace { available, total });
        }
    }
    if let (Some(min_growth), Some(newest), Some(base)) = (
        thresholds.growth_bytes,
        snapshots.last(),
        baseline(snapshots, thresholds.growth_window_secs),
    ) && newest.total.saturating_sub(base.total) >= min_growth
    {
        alerts.push(Alert::Growth {
            from: base.taken_at,
            to: newest.taken_at,
            before: base.total,
            after: newest.total,
        });
    }
    alerts
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::history::SNAPSHOT_SCHEMA;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn snap(taken_at: u64, total: u64) -> Snapshot {
        Snapshot {
            schema: SNAPSHOT_SCHEMA.to_owned(),
            root: PathBuf::from("/r"),
            taken_at,
            total,
            entries: Vec::new(),
            unreadable: 0,
        }
    }

    const NONE: Thresholds = Thresholds {
        min_free_bytes: None,
        min_free_ratio: None,
        growth_bytes: None,
        growth_window_secs: 86_400,
    };

    #[test]
    fn low_space_by_bytes_or_by_share() {
        let space = DiskSpace {
            available: 5 * GIB,
            total: 100 * GIB,
        };
        let by_bytes = Thresholds {
            min_free_bytes: Some(10 * GIB),
            ..NONE
        };
        let by_share = Thresholds {
            min_free_ratio: Some(0.10),
            ..NONE
        };
        let roomy = Thresholds {
            min_free_bytes: Some(GIB),
            min_free_ratio: Some(0.01),
            ..NONE
        };

        for t in [by_bytes, by_share] {
            assert_eq!(
                check(Some(space), &[], &t),
                [Alert::LowSpace {
                    available: 5 * GIB,
                    total: 100 * GIB
                }]
            );
        }
        assert!(check(Some(space), &[], &roomy).is_empty(), "enough space");
    }

    #[test]
    fn growth_compares_with_the_snapshot_a_window_earlier() {
        let snaps = [
            snap(0, 10 * GIB),
            snap(90_000, 14 * GIB),
            snap(100_000, 25 * GIB),
        ];
        let t = Thresholds {
            growth_bytes: Some(10 * GIB),
            ..NONE
        };

        let alerts = check(None, &snaps, &t);

        assert_eq!(
            alerts,
            [Alert::Growth {
                from: 0,
                to: 100_000,
                before: 10 * GIB,
                after: 25 * GIB
            }]
        );
        assert_eq!(alerts[0].message(), "Grew +15.0 GiB to 25.0 GiB.");
        assert!(
            check(None, &snaps[..1], &t).is_empty(),
            "one snapshot cannot show growth"
        );
    }

    #[test]
    fn low_space_message_shows_the_share() {
        let alert = Alert::LowSpace {
            available: 5 * GIB,
            total: 100 * GIB,
        };
        assert_eq!(alert.message(), "Only 5.0 GiB free of 100.0 GiB (5%).");
    }

    #[test]
    fn disk_space_reads_the_current_drive() {
        let space = disk_space(Path::new(".")).unwrap();
        assert!(space.total > 0, "a drive has a size");
        assert!(space.available <= space.total, "{space:?}");
    }
}
