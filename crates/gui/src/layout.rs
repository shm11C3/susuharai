//! Turns a scanned tree into the cells the treemap draws. Pure logic, no
//! GPUI, so it is unit-tested on its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use susuharai_core::rules::Safety;
use susuharai_core::scan::Node;
use susuharai_core::suggest::Suggestion;
use susuharai_core::treemap::{Rect, squarify};

/// Height of the label strip at the top of a directory cell.
pub(crate) const HEADER: f64 = 16.0;
/// Gap between a directory cell and its children.
pub(crate) const PADDING: f64 = 2.0;
/// Directory cells smaller than this are not subdivided.
const MIN_NESTED: f64 = 40.0;
/// Cells smaller than this in either direction are not drawn.
const MIN_CELL: f64 = 2.0;

/// What the treemap needs to know about suggestions: which paths are
/// suggested, and how much can be reclaimed below every directory.
#[derive(Debug, Default)]
pub(crate) struct Marks {
    pub(crate) safety: HashMap<PathBuf, Safety>,
    pub(crate) reclaimable: HashMap<PathBuf, u64>,
}

impl Marks {
    /// `root` bounds the walk up from each suggestion; ancestors above it are
    /// not recorded.
    pub(crate) fn new(suggestions: &[Suggestion], root: &Path) -> Self {
        let mut marks = Self::default();
        for s in suggestions {
            marks.safety.insert(s.path.clone(), s.safety);
            for dir in s.path.ancestors() {
                *marks.reclaimable.entry(dir.to_path_buf()).or_default() += s.size;
                if dir == root {
                    break;
                }
            }
        }
        marks
    }

    fn reclaimable(&self, path: &Path) -> u64 {
        self.reclaimable.get(path).copied().unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Cell {
    /// Child indices from the focused node down to this cell.
    pub(crate) chain: Vec<usize>,
    pub(crate) rect: Rect,
    pub(crate) depth: u8,
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) is_dir: bool,
    /// Safety of the suggestion this cell is (or lies inside), if any.
    pub(crate) safety: Option<Safety>,
    /// Bytes below this cell that suggestions say can be deleted.
    pub(crate) reclaimable: u64,
}

/// Lays out two levels of `focus` inside `area`, largest first.
/// A cell inside a suggested directory inherits that suggestion's safety.
pub(crate) fn build_cells(
    focus: &Node,
    area: Rect,
    marks: &Marks,
    inherited: Option<Safety>,
) -> Vec<Cell> {
    let mut cells = Vec::new();
    let sizes: Vec<u64> = focus.children.iter().map(|c| c.size).collect();
    for (i, (child, rect)) in focus
        .children
        .iter()
        .zip(squarify(&sizes, area))
        .enumerate()
    {
        if rect.w < MIN_CELL || rect.h < MIN_CELL {
            continue;
        }
        let safety = marks.safety.get(&child.path).copied().or(inherited);
        cells.push(cell(vec![i], rect, 1, child, safety, marks));

        if !child.is_dir || rect.w < MIN_NESTED || rect.h < MIN_NESTED {
            continue;
        }
        let inner = Rect::new(
            rect.x + PADDING,
            rect.y + HEADER,
            rect.w - PADDING - PADDING,
            rect.h - HEADER - PADDING,
        );
        let sizes: Vec<u64> = child.children.iter().map(|c| c.size).collect();
        for (j, (grand, r)) in child
            .children
            .iter()
            .zip(squarify(&sizes, inner))
            .enumerate()
        {
            if r.w < MIN_CELL || r.h < MIN_CELL {
                continue;
            }
            let s = marks.safety.get(&grand.path).copied().or(safety);
            cells.push(cell(vec![i, j], r, 2, grand, s, marks));
        }
    }
    cells
}

fn cell(
    chain: Vec<usize>,
    rect: Rect,
    depth: u8,
    node: &Node,
    safety: Option<Safety>,
    marks: &Marks,
) -> Cell {
    Cell {
        chain,
        rect,
        depth,
        name: node.path.file_name().map_or_else(
            || node.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        size: node.size,
        is_dir: node.is_dir,
        safety,
        reclaimable: if safety.is_some() {
            node.size
        } else {
            marks.reclaimable(&node.path)
        },
    }
}

/// Follows child indices from `root`.
pub(crate) fn node_at<'a>(root: &'a Node, chain: &[usize]) -> Option<&'a Node> {
    chain.iter().try_fold(root, |n, &i| n.children.get(i))
}

/// Child indices from `root` towards `path`, ending at the deepest folder on
/// the way that has anything to show. That is `path` itself unless it is
/// missing or empty, which happens while a scan is still filling the tree.
pub(crate) fn chain_towards(root: &Node, path: &Path) -> Vec<usize> {
    let mut chain = Vec::new();
    let mut node = root;
    while let Some((i, next)) = node
        .children
        .iter()
        .enumerate()
        .find(|(_, c)| path.starts_with(&c.path) && !c.children.is_empty())
    {
        chain.push(i);
        node = next;
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;
    use susuharai_core::rules::Category;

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

    fn tree() -> Node {
        node(
            "/r",
            1000,
            vec![
                node(
                    "/r/big",
                    600,
                    vec![node("/r/big/a", 400, vec![]), node("/r/big/b", 200, vec![])],
                ),
                node("/r/small", 400, vec![]),
            ],
        )
    }

    fn suggestion(path: &str, size: u64) -> Suggestion {
        Suggestion {
            path: PathBuf::from(path),
            size,
            file_count: 1,
            idle_days: None,
            rule_id: "t".into(),
            rule_name: "t".into(),
            category: Category::Other,
            safety: Safety::Safe,
            regenerable: true,
            reason: String::new(),
            how_to_clean: None,
        }
    }

    const AREA: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 400.0,
        h: 300.0,
    };

    #[test]
    fn two_levels_are_laid_out_and_children_stay_inside_parents() {
        let cells = build_cells(&tree(), AREA, &Marks::default(), None);
        let chains: Vec<_> = cells.iter().map(|c| c.chain.clone()).collect();

        assert_eq!(chains, [vec![0], vec![0, 0], vec![0, 1], vec![1]]);
        let parent = cells[0].rect;
        for child in &cells[1..3] {
            assert!(
                child.rect.x >= parent.x
                    && child.rect.x + child.rect.w <= parent.x + parent.w + 1e-6
            );
            assert!(child.rect.y >= parent.y + HEADER - 1e-6);
        }
    }

    #[test]
    fn suggestion_safety_is_inherited_by_children() {
        let marks = Marks::new(&[suggestion("/r/big", 600)], Path::new("/r"));
        let cells = build_cells(&tree(), AREA, &marks, None);

        assert!(cells[..3].iter().all(|c| c.safety == Some(Safety::Safe)));
        assert_eq!(cells[3].safety, None);
    }

    #[test]
    fn reclaimable_bytes_add_up_on_every_ancestor_within_root() {
        let marks = Marks::new(
            &[suggestion("/r/big/a", 400), suggestion("/r/big/b", 200)],
            Path::new("/r"),
        );

        assert_eq!(marks.reclaimable(Path::new("/r/big")), 600);
        assert_eq!(marks.reclaimable(Path::new("/r")), 600);
        assert_eq!(marks.reclaimable(Path::new("/")), 0);

        let cells = build_cells(&tree(), AREA, &marks, None);
        assert_eq!(cells[0].reclaimable, 600);
        assert_eq!(cells[3].reclaimable, 0);
    }

    #[test]
    fn tiny_area_draws_no_nested_cells() {
        let cells = build_cells(
            &tree(),
            Rect::new(0.0, 0.0, 30.0, 30.0),
            &Marks::default(),
            None,
        );
        assert!(cells.iter().all(|c| c.depth == 1));
    }

    #[test]
    fn chain_towards_stops_at_the_last_folder_with_contents() {
        let t = tree();
        let chain = chain_towards(&t, Path::new("/r/big"));
        assert_eq!(chain, [0]);
        assert_eq!(node_at(&t, &chain).unwrap().size, 600);

        assert_eq!(chain_towards(&t, Path::new("/r/big/new/deep")), [0]);
        assert_eq!(
            chain_towards(&t, Path::new("/r/small")),
            Vec::<usize>::new()
        );
        assert_eq!(
            chain_towards(&t, Path::new("/elsewhere")),
            Vec::<usize>::new()
        );
    }
}
