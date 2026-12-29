//! The main window: treemap, suggestion list and status bar.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    AnyElement, Context, Hsla, PathPromptOptions, Pixels, Rgba, SharedString, Window, div,
    prelude::*, px, relative, rgb, rgba,
};
use susuharai_core::clean::{self, Method, Outcome, Plan};
use susuharai_core::format::{human_size, ratio};
use susuharai_core::progress::Progress;
use susuharai_core::rules::{Env, RuleSet, Safety, load_rules};
use susuharai_core::scan::{Node, scan_with};
use susuharai_core::suggest::{LiveSuggestions, Suggestion, suggest};
use susuharai_core::treemap::Rect;

use crate::layout::{Cell, HEADER, Marks, build_cells, chain_towards, node_at};

const TOP_H: f32 = 44.0;
const STATUS_H: f32 = 28.0;
const SIDEBAR_W: f32 = 400.0;
/// The treemap never shrinks below this, even in a tiny window.
const MIN_TREEMAP: f32 = 100.0;
/// Cells narrower than this get no label; it would be cut to a few letters.
const MIN_LABEL_W: f64 = 56.0;
/// Height of the green bar showing how much of a folder can be deleted.
const STRIP_H: f32 = 3.0;
/// Suggestions smaller than this are not listed.
const MIN_SUGGESTION: u64 = 1 << 20;
/// How often the window shows what a running scan has found.
const TICK: Duration = Duration::from_millis(300);
/// Height of the scan progress bar.
const PROGRESS_H: f32 = 3.0;
/// Width of the confirmation dialog.
const DIALOG_W: f32 = 560.0;
/// Height of the item list inside the confirmation dialog.
const DIALOG_LIST_H: f32 = 240.0;
/// Side of the selection check box in the suggestion list.
const CHECK_SIZE: f32 = 14.0;
/// Opacity of a button that does nothing in the current state.
const DISABLED_OPACITY: f32 = 0.5;

#[expect(
    clippy::unreadable_literal,
    reason = "colors read best as 0xRRGGBB, as in design tools"
)]
mod color {
    pub(super) const BG: u32 = 0x11131a;
    pub(super) const PANEL: u32 = 0x181b24;
    pub(super) const BORDER: u32 = 0x2a2f3c;
    pub(super) const FG: u32 = 0xe6e8ee;
    pub(super) const MUTED: u32 = 0x8a90a0;
    pub(super) const SAFE: u32 = 0x2f9e64;
    pub(super) const REVIEW: u32 = 0xd99a1e;
    pub(super) const DANGER: u32 = 0xd0453a;
    pub(super) const DIR: [u32; 2] = [0x34415f, 0x45577d];
    pub(super) const FILE: [u32; 2] = [0x262c3b, 0x2f3749];
    pub(super) const SAFE_CELL: [u32; 2] = [0x23704a, 0x2f8c5c];
    pub(super) const REVIEW_CELL: [u32; 2] = [0x8a6416, 0xa3781c];
    pub(super) const DANGER_CELL: [u32; 2] = [0x8a2f28, 0xa53a31];
    /// Dims the window behind a dialog (RGBA).
    pub(super) const SCRIM: u32 = 0x000000b0;
}

/// What the window shows: a finished scan, or the part of a running one
/// that is known so far.
struct Analysis {
    root: Arc<Node>,
    suggestions: Vec<Suggestion>,
    marks: Marks,
    /// What the user has chosen to delete. Empty while scanning: sizes and
    /// suggestions can still change, so nothing can be selected yet.
    plan: Plan,
    unreadable: usize,
    elapsed: Duration,
}

/// The cleanup dialog drawn over the window.
enum Dialog {
    Closed,
    /// Lists the selected items and asks before deleting them.
    Confirm,
    /// The items are being deleted.
    Running,
    /// What happened to each item.
    Done(Vec<Outcome>),
}

/// A running scan's results so far, shared with the scanning threads.
#[derive(Debug, Default)]
struct Live {
    progress: Progress,
    suggestions: LiveSuggestions,
}

impl Live {
    /// What was found so far, or `None` if that is nothing.
    fn preview(&self) -> Option<Analysis> {
        let root = self.progress.tree()?;
        let mut suggestions = self.suggestions.list();
        suggestions.retain(|s| s.size >= MIN_SUGGESTION);
        Some(Analysis {
            marks: Marks::new(&suggestions, &root.path),
            root: Arc::new(root),
            suggestions,
            plan: Plan::default(),
            unreadable: 0,
            elapsed: Duration::ZERO,
        })
    }

    /// Stays below 100 because the suggestions are finished after the scan.
    fn percent(&self) -> u8 {
        self.progress.percent().min(99)
    }
}

enum State {
    Scanning {
        live: Arc<Live>,
        /// `None` until something was found.
        preview: Option<Analysis>,
    },
    Ready(Analysis),
    Failed(String),
}

struct Hover {
    path: String,
    size: u64,
    safety: Option<Safety>,
    reclaimable: u64,
}

/// Numbers scans so that a result arriving after a newer scan has started
/// is dropped instead of replacing the newer one.
#[derive(Debug, Default)]
struct Scans {
    latest: u64,
}

impl Scans {
    /// Registers a new scan and returns its id. Earlier ids stop being
    /// current.
    const fn start(&mut self) -> u64 {
        self.latest += 1;
        self.latest
    }

    const fn is_current(&self, id: u64) -> bool {
        id == self.latest
    }
}

pub(crate) struct SusuharaiApp {
    root_path: PathBuf,
    state: State,
    scans: Scans,
    /// Directories the last finished scan met, to tell how far the next is.
    known_dirs: Option<u64>,
    dialog: Dialog,
    /// Child indices from the scan root to the node shown in the treemap.
    focus: Vec<usize>,
    hover: Option<Hover>,
    /// Extra rule files, used before the built-in rules.
    rule_files: Vec<PathBuf>,
}

impl SusuharaiApp {
    /// Opens the window and starts scanning `root_path`, unless the command
    /// line could not be parsed (`args_error`), which is shown instead.
    pub(crate) fn new(
        root_path: PathBuf,
        rule_files: Vec<PathBuf>,
        args_error: Option<String>,
        cx: &Context<'_, Self>,
    ) -> Self {
        let mut app = Self {
            root_path,
            state: State::Scanning {
                live: Arc::default(),
                preview: None,
            },
            scans: Scans::default(),
            known_dirs: None,
            dialog: Dialog::Closed,
            focus: Vec::new(),
            hover: None,
            rule_files,
        };
        match args_error {
            Some(e) => app.state = State::Failed(e),
            None => app.start_scan(cx),
        }
        app
    }

    /// Lets the user pick rule files, adds them and rescans.
    fn pick_rule_files(cx: &Context<'_, Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add rules".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            this.update(cx, |this, cx| {
                add_paths(&mut this.rule_files, paths);
                this.start_scan(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn clear_rule_files(&mut self, cx: &Context<'_, Self>) {
        self.rule_files.clear();
        self.start_scan(cx);
    }

    fn start_scan(&mut self, cx: &Context<'_, Self>) {
        let started = Instant::now();
        let id = self.scans.start();
        let live = Arc::new(Live {
            progress: self
                .known_dirs
                .map_or_else(Progress::default, Progress::expecting),
            ..Live::default()
        });
        self.state = State::Scanning {
            live: Arc::clone(&live),
            preview: None,
        };
        self.dialog = Dialog::Closed;
        self.focus.clear();
        self.hover = None;

        let path = self.root_path.clone();
        let rule_files = self.rule_files.clone();
        let scanning = Arc::clone(&live);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let result = analyze(&path, &rule_files, &scanning);
                    result.map(|a| (a, scanning.progress.dirs()))
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.scans.is_current(id) {
                    return;
                }
                match result {
                    Ok((mut a, dirs)) => {
                        a.elapsed = started.elapsed();
                        this.known_dirs = Some(dirs);
                        this.keep_focus_in(&a.root);
                        this.state = State::Ready(a);
                    }
                    Err(e) => this.state = State::Failed(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let live = Arc::clone(&live);
                let found = cx
                    .background_executor()
                    .spawn(async move { live.preview() })
                    .await;
                let scanning = this.update(cx, |this, cx| {
                    this.scans.is_current(id) && this.show_preview(found, cx)
                });
                if !scanning.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Shows what a running scan has found, and returns whether the scan is
    /// still running.
    fn show_preview(&mut self, found: Option<Analysis>, cx: &mut Context<'_, Self>) -> bool {
        if !matches!(self.state, State::Scanning { .. }) {
            return false;
        }
        if let Some(a) = &found {
            self.keep_focus_in(&a.root);
        }
        if let State::Scanning { preview, .. } = &mut self.state {
            *preview = found;
        }
        cx.notify();
        true
    }

    /// Points the focus at the same folder in `new`, the tree about to
    /// replace the shown one. Entries change places as their sizes grow.
    fn keep_focus_in(&mut self, new: &Node) {
        self.focus = self
            .analysis()
            .and_then(|a| node_at(&a.root, &self.focus))
            .map_or_else(Vec::new, |node| chain_towards(new, &node.path));
    }

    /// What the window shows, if there is anything to show yet.
    const fn analysis(&self) -> Option<&Analysis> {
        match &self.state {
            State::Scanning { preview, .. } => preview.as_ref(),
            State::Ready(a) => Some(a),
            State::Failed(_) => None,
        }
    }

    /// How much of the running scan is done; `None` when none is running.
    fn scan_percent(&self) -> Option<u8> {
        match &self.state {
            State::Scanning { live, .. } => Some(live.percent()),
            State::Ready(_) | State::Failed(_) => None,
        }
    }

    fn zoom_to(&mut self, chain: Vec<usize>, cx: &mut Context<'_, Self>) {
        self.focus = chain;
        self.hover = None;
        cx.notify();
    }

    /// Zooms to a folder by path, which stays right when a newer preview has
    /// replaced the tree that was drawn.
    fn zoom_to_path(&mut self, path: &Path, cx: &mut Context<'_, Self>) {
        if let Some(a) = self.analysis() {
            let chain = chain_towards(&a.root, path);
            self.zoom_to(chain, cx);
        }
    }

    fn toggle(&mut self, path: &Path, cx: &mut Context<'_, Self>) {
        if let State::Ready(a) = &mut self.state {
            a.plan.toggle(path);
            cx.notify();
        }
    }

    fn open_confirm(&mut self, cx: &mut Context<'_, Self>) {
        if let State::Ready(a) = &self.state
            && a.plan.selected_count() > 0
        {
            self.dialog = Dialog::Confirm;
            cx.notify();
        }
    }

    /// Closes the dialog; after a cleanup, rescans so the window shows the
    /// disk as it is now.
    fn close_dialog(&mut self, cx: &mut Context<'_, Self>) {
        let cleaned = matches!(self.dialog, Dialog::Done(_));
        self.dialog = Dialog::Closed;
        if cleaned {
            self.start_scan(cx);
        }
        cx.notify();
    }

    fn delete_selected(&mut self, cx: &mut Context<'_, Self>) {
        let State::Ready(a) = &self.state else { return };
        let items: Vec<Suggestion> = a.plan.selected().cloned().collect();
        self.dialog = Dialog::Running;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcomes = cx
                .background_executor()
                .spawn(async move {
                    let refs: Vec<&Suggestion> = items.iter().collect();
                    clean::apply(&refs, Method::Permanent)
                })
                .await;
            this.update(cx, |this, cx| {
                if matches!(this.dialog, Dialog::Running) {
                    this.dialog = Dialog::Done(outcomes);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

fn analyze(path: &Path, rule_files: &[PathBuf], live: &Live) -> Result<Analysis, String> {
    // Rule files are checked first: a typo in one should not cost a scan.
    let rules = load_rules(rule_files).map_err(|e| error_chain(&e))?;
    let rules = RuleSet::new(rules, &Env::from_system());
    let now = SystemTime::now();
    let result = scan_with(path, &live.progress, &|dir| {
        live.suggestions.offer(dir, &rules, now);
    })
    .map_err(|e| format!("cannot scan {}: {e}", path.display()))?;
    let mut suggestions = suggest(&result.root, &rules, now);
    suggestions.retain(|s| s.size >= MIN_SUGGESTION);
    let marks = Marks::new(&suggestions, &result.root.path);
    let mut plan = Plan::new(&suggestions, Safety::Safe);
    // Windows will not move a folder whose program is running, so the
    // folder holding this app cannot be cleaned while it is open.
    if let Ok(exe) = std::env::current_exe() {
        plan.lock_containing(&exe);
    }
    Ok(Analysis {
        root: Arc::new(result.root),
        suggestions,
        marks,
        plan,
        unreadable: result.errors.len(),
        elapsed: Duration::ZERO,
    })
}

/// Converts a layout coordinate to GPUI pixels.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "layout coordinates are window-sized, far inside f32's range"
)]
const fn to_px(v: f64) -> Pixels {
    px(v as f32)
}

const fn safety_color(s: Safety) -> u32 {
    match s {
        Safety::Safe => color::SAFE,
        Safety::Review => color::REVIEW,
        Safety::Danger => color::DANGER,
    }
}

const fn safety_label(s: Safety) -> &'static str {
    match s {
        Safety::Safe => "safe",
        Safety::Review => "review",
        Safety::Danger => "danger",
    }
}

fn cell_color(c: &Cell) -> Rgba {
    let level = usize::from(c.depth >= 2);
    let palette = match (c.safety, c.is_dir) {
        (Some(Safety::Safe), _) => color::SAFE_CELL,
        (Some(Safety::Review), _) => color::REVIEW_CELL,
        (Some(Safety::Danger), _) => color::DANGER_CELL,
        (None, true) => color::DIR,
        (None, false) => color::FILE,
    };
    rgb(palette[level])
}

impl Render for SusuharaiApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let percent = self.scan_percent();
        let body: AnyElement = match &self.state {
            State::Failed(e) => centered(e.clone()),
            State::Scanning {
                live,
                preview: None,
            } => centered(format!(
                "Scanning {} … {}%",
                self.root_path.display(),
                live.percent()
            )),
            State::Scanning {
                preview: Some(a), ..
            }
            | State::Ready(a) => {
                let viewport = window.viewport_size();
                let width = f32::from(viewport.width) - SIDEBAR_W;
                let height = f32::from(viewport.height) - TOP_H - STATUS_H;
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.treemap(a, width.max(MIN_TREEMAP), height.max(MIN_TREEMAP), cx))
                    .child(Self::sidebar(a, percent, cx))
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(color::BG))
            .text_color(rgb(color::FG))
            .text_sm()
            .relative()
            .child(self.top_bar(cx))
            .when_some(percent, |d, percent| d.child(progress_bar(percent)))
            .child(body)
            .child(self.status_bar())
            .when_some(self.dialog_view(cx), ParentElement::child)
    }
}

/// A thin line over the content that fills up as the scan advances. It
/// lies on top so that nothing moves when it goes away.
fn progress_bar(percent: u8) -> impl IntoElement {
    div()
        .absolute()
        .left(px(0.))
        .top(px(TOP_H - PROGRESS_H))
        .h(px(PROGRESS_H))
        .w(relative(f32::from(percent) / 100.0))
        .bg(rgb(color::SAFE))
}

fn centered(text: String) -> AnyElement {
    div()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .text_color(rgb(color::MUTED))
        .child(text)
        .into_any_element()
}

impl SusuharaiApp {
    fn top_bar(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let mut crumbs = div().flex().items_center().gap_1().overflow_hidden();
        if let Some(a) = self.analysis() {
            for depth in 0..=self.focus.len() {
                let chain = self.focus[..depth].to_vec();
                let Some(node) = node_at(&a.root, &chain) else {
                    break;
                };
                let name = if depth == 0 {
                    node.path.display().to_string()
                } else {
                    node.path
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
                };
                if depth > 0 {
                    crumbs = crumbs.child(div().text_color(rgb(color::MUTED)).child("›"));
                }
                crumbs = crumbs.child(
                    div()
                        .id(("crumb", depth))
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(color::BORDER)))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.zoom_to(chain.clone(), cx)),
                        )
                        .child(name),
                );
            }
        }

        div()
            .h(px(TOP_H))
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .bg(rgb(color::PANEL))
            .border_b_1()
            .border_color(rgb(color::BORDER))
            .child(div().font_weight(gpui::FontWeight::BOLD).child("susuharai"))
            .child(crumbs.flex_1())
            .when(!self.rule_files.is_empty(), |bar| {
                bar.child(muted(rules_label(self.rule_files.len()))).child(
                    button("clear-rules", "Clear").on_click(cx.listener(|this, _, _, cx| {
                        this.clear_rule_files(cx);
                        cx.notify();
                    })),
                )
            })
            .child(
                button("add-rules", "Rules…")
                    .on_click(cx.listener(|_, _, _, cx| Self::pick_rule_files(cx))),
            )
            .child(button("up", "Up").on_click(cx.listener(|this, _, _, cx| {
                let mut chain = this.focus.clone();
                chain.pop();
                this.zoom_to(chain, cx);
            })))
            .child(
                button("rescan", "Rescan").on_click(cx.listener(|this, _, _, cx| {
                    this.start_scan(cx);
                    cx.notify();
                })),
            )
    }

    fn treemap(
        &self,
        analysis: &Analysis,
        width: f32,
        height: f32,
        cx: &Context<'_, Self>,
    ) -> impl IntoElement {
        let root = &analysis.root;
        let focus = node_at(root, &self.focus).unwrap_or(root);
        let inherited = (0..=self.focus.len())
            .filter_map(|depth| node_at(root, &self.focus[..depth]))
            .find_map(|node| analysis.marks.safety.get(&node.path).copied());
        let cells = build_cells(
            focus,
            Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
            &analysis.marks,
            inherited,
        );

        let base = self.focus.clone();
        let elements = cells.into_iter().enumerate().map(|(index, cell)| {
            let rect = cell.rect;
            let show_label = rect.w > MIN_LABEL_W && rect.h > HEADER - 2.0;
            let reclaim =
                (cell.safety.is_none() && cell.reclaimable > 0).then_some(cell.reclaimable);
            let label = match reclaim {
                Some(bytes) => format!(
                    "{}  {}  ({} deletable)",
                    cell.name,
                    human_size(cell.size),
                    human_size(bytes)
                ),
                None => format!("{}  {}", cell.name, human_size(cell.size)),
            };
            let strip_w = reclaim.map(|bytes| to_px(rect.w * ratio(bytes, cell.size).min(1.0)));
            let mut chain = base.clone();
            chain.extend(&cell.chain);
            let node = node_at(root, &chain);
            let path = node.map_or_else(String::new, |n| n.path.display().to_string());
            // While scanning, the contents of deep folders are not known yet.
            let can_open = node.is_some_and(|n| !n.children.is_empty());
            let target = node.map(|n| n.path.clone()).filter(|_| can_open);
            let (size, safety, reclaimable) = (cell.size, cell.safety, cell.reclaimable);

            div()
                .id(("cell", index))
                .absolute()
                .left(to_px(rect.x))
                .top(to_px(rect.y))
                .w(to_px(rect.w))
                .h(to_px(rect.h))
                .bg(cell_color(&cell))
                .border_1()
                .border_color(rgb(color::BG))
                .overflow_hidden()
                .text_xs()
                .px_1()
                .when(can_open, Styled::cursor_pointer)
                .hover(|style| style.border_color(rgb(color::FG)))
                .when(show_label, |d| d.child(div().truncate().child(label)))
                .when_some(strip_w, |d, strip| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .bottom(px(0.))
                            .w(strip)
                            .h(px(STRIP_H))
                            .bg(rgb(color::SAFE)),
                    )
                })
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.hover = Some(Hover {
                            path: path.clone(),
                            size,
                            safety,
                            reclaimable,
                        });
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(path) = &target {
                        this.zoom_to_path(path, cx);
                    }
                }))
        });

        div()
            .relative()
            .w(px(width))
            .h(px(height))
            .flex_none()
            .overflow_hidden()
            .children(elements)
    }

    fn suggestion_row(
        i: usize,
        s: &Suggestion,
        plan: &Plan,
        scanning: Option<u8>,
        cx: &Context<'_, Self>,
    ) -> impl IntoElement {
        let target = s.path.clone();
        let toggle_path = s.path.clone();
        let locked = plan.is_locked(&s.path);
        let check = match (s.safety, plan.is_selected(&s.path)) {
            (Safety::Danger, _) => Check::Disabled,
            _ if locked || scanning.is_some() => Check::Disabled,
            (_, true) => Check::On,
            (_, false) => Check::Off,
        };
        let idle = s
            .idle_days
            .map_or_else(String::new, |d| format!("idle {d}d"));
        div()
            .id(("suggestion", i))
            .flex()
            .flex_col()
            .gap_0p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(color::BORDER))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(color::BORDER)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.zoom_to_path(target.parent().unwrap_or(&target), cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        check_box(("check", i), check).when(check != Check::Disabled, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle(&toggle_path, cx);
                            }))
                        }),
                    )
                    .child(badge(s.safety))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(human_size(s.size)),
                    )
                    .child(div().flex_1().truncate().child(s.rule_name.clone()))
                    .child(div().text_xs().text_color(rgb(color::MUTED)).child(idle)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(color::MUTED))
                    .text_ellipsis_start()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(s.path.display().to_string()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(color::MUTED))
                    .line_clamp(2)
                    .child(s.reason.clone()),
            )
            .when(locked, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(color::REVIEW))
                        .child("Contains this running app. Close it to clean this folder."),
                )
            })
    }

    /// `scanning` is how much of the running scan is done, if there is one.
    fn sidebar(a: &Analysis, scanning: Option<u8>, cx: &Context<'_, Self>) -> impl IntoElement {
        let total = |s: Safety| -> u64 {
            a.suggestions
                .iter()
                .filter(|x| x.safety == s)
                .map(|x| x.size)
                .sum()
        };
        let rows = a
            .suggestions
            .iter()
            .enumerate()
            .map(|(i, s)| Self::suggestion_row(i, s, &a.plan, scanning, cx));

        div()
            .w(px(SIDEBAR_W))
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(color::PANEL))
            .border_l_1()
            .border_color(rgb(color::BORDER))
            .child(
                div()
                    .p_3()
                    .border_b_1()
                    .border_color(rgb(color::BORDER))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("What you can delete"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .pt_1()
                            .child(summary(Safety::Safe, total(Safety::Safe)))
                            .child(summary(Safety::Review, total(Safety::Review))),
                    ),
            )
            .child(
                div()
                    .id("suggestions")
                    .flex_1()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                div()
                    .p_3()
                    .border_t_1()
                    .border_color(rgb(color::BORDER))
                    .child(
                        primary_button(
                            "open-clean",
                            scanning.map_or_else(
                                || delete_label(a.plan.selected_count(), a.plan.selected_size()),
                                scanning_label,
                            ),
                        )
                        .when(a.plan.selected_count() == 0, |b| {
                            b.opacity(DISABLED_OPACITY)
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.open_confirm(cx))),
                    ),
            )
    }

    fn dialog_view(&self, cx: &Context<'_, Self>) -> Option<AnyElement> {
        let State::Ready(a) = &self.state else {
            return None;
        };
        let panel = match &self.dialog {
            Dialog::Closed => return None,
            Dialog::Confirm => Self::confirm_panel(&a.plan, cx),
            Dialog::Running => dialog_panel()
                .child(dialog_title("Deleting…"))
                .child(muted(delete_label(
                    a.plan.selected_count(),
                    a.plan.selected_size(),
                )))
                .into_any_element(),
            Dialog::Done(outcomes) => Self::done_panel(outcomes, cx),
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(color::SCRIM))
                .child(panel)
                .into_any_element(),
        )
    }

    fn confirm_panel(plan: &Plan, cx: &Context<'_, Self>) -> AnyElement {
        let rows = plan.selected().map(|s| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .child(badge(s.safety))
                .child(div().flex_none().child(human_size(s.size)))
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(color::MUTED))
                        .text_ellipsis_start()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .child(s.path.display().to_string()),
                )
        });
        dialog_panel()
            .child(dialog_title(format!(
                "Delete {} permanently?",
                items(plan.selected_count())
            )))
            .child(muted(confirm_note(plan.selected_size())))
            .child(
                div()
                    .id("plan-items")
                    .h(px(DIALOG_LIST_H))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(rgb(color::BORDER))
                    .rounded_md()
                    .px_2()
                    .children(rows),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("cancel", "Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        filled_button("confirm-clean", "Delete".into(), color::DANGER)
                            .on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx))),
                    ),
            )
            .into_any_element()
    }

    fn done_panel(outcomes: &[Outcome], cx: &Context<'_, Self>) -> AnyElement {
        let deleted: Vec<&Outcome> = outcomes.iter().filter(|o| o.ok).collect();
        let failed: Vec<&Outcome> = outcomes.iter().filter(|o| !o.ok).collect();
        let freed: u64 = deleted.iter().map(|o| o.size).sum();
        let failures = failed.iter().map(|o| {
            div().text_xs().child(format!(
                "{}: {}",
                o.path.display(),
                o.error.as_deref().unwrap_or("unknown error")
            ))
        });
        dialog_panel()
            .child(dialog_title(format!("Deleted {}", items(deleted.len()))))
            .child(muted(format!("Freed {}.", human_size(freed))))
            .when(!failed.is_empty(), |d| {
                d.child(
                    div()
                        .text_color(rgb(color::DANGER))
                        .child(format!("{} could not be deleted:", items(failed.len()))),
                )
                .child(
                    div()
                        .id("failures")
                        .max_h(px(DIALOG_LIST_H))
                        .overflow_y_scroll()
                        .children(failures),
                )
            })
            .child(
                div().flex().justify_end().child(
                    primary_button("close-clean", "Close and rescan".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                ),
            )
            .into_any_element()
    }

    fn status_bar(&self) -> impl IntoElement {
        let text: SharedString = match (&self.hover, &self.state) {
            (Some(h), _) => {
                let tag = match h.safety {
                    Some(s) => format!("  [{}]", safety_label(s)),
                    None if h.reclaimable > 0 => {
                        format!("  ({} deletable inside)", human_size(h.reclaimable))
                    }
                    None => String::new(),
                };
                format!("{}  {}{tag}", human_size(h.size), h.path).into()
            }
            (None, State::Ready(a)) => format!(
                "{} in {} files · scanned in {:.1}s{}",
                human_size(a.root.size),
                a.root.file_count,
                a.elapsed.as_secs_f32(),
                if a.unreadable > 0 {
                    format!(" · {} unreadable", a.unreadable)
                } else {
                    String::new()
                }
            )
            .into(),
            (
                None,
                State::Scanning {
                    preview: Some(a), ..
                },
            ) => format!(
                "{} in {} files so far",
                human_size(a.root.size),
                a.root.file_count
            )
            .into(),
            (None, _) => "".into(),
        };
        div()
            .h(px(STATUS_H))
            .flex_none()
            .flex()
            .items_center()
            .px_3()
            .bg(rgb(color::PANEL))
            .border_t_1()
            .border_color(rgb(color::BORDER))
            .text_xs()
            .text_color(rgb(color::MUTED))
            .child(div().flex_1().truncate().child(text))
            .when_some(self.scan_percent(), |d, percent| {
                d.child(div().flex_none().child(scanning_label(percent)))
            })
    }
}

/// State of a selection check box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    On,
    Off,
    /// Shown for items that can never be cleaned.
    Disabled,
}

fn check_box(id: impl Into<gpui::ElementId>, check: Check) -> gpui::Stateful<gpui::Div> {
    let base = div()
        .id(id)
        .size(px(CHECK_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .text_xs();
    match check {
        Check::On => base
            .cursor_pointer()
            .border_color(rgb(color::SAFE))
            .bg(rgb(color::SAFE))
            .text_color(Hsla::black())
            .child("✓"),
        Check::Off => base.cursor_pointer().border_color(rgb(color::MUTED)),
        Check::Disabled => base.border_color(rgb(color::BORDER)),
    }
}

/// "1 item", "3 items".
fn items(count: usize) -> String {
    if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    }
}

/// Label of the button that opens the cleanup dialog.
/// Appends the paths that are not in `files` yet, keeping their order.
fn add_paths(files: &mut Vec<PathBuf>, new: Vec<PathBuf>) {
    for path in new {
        if !files.contains(&path) {
            files.push(path);
        }
    }
}

fn rules_label(count: usize) -> String {
    if count == 1 {
        "1 rule file".to_owned()
    } else {
        format!("{count} rule files")
    }
}

/// An error and all its causes on one line, for showing in the window.
fn error_chain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        text.push_str(": ");
        text.push_str(&e.to_string());
        cause = e.source();
    }
    text
}

fn scanning_label(percent: u8) -> SharedString {
    format!("Scanning… {percent}%").into()
}

fn delete_label(count: usize, bytes: u64) -> SharedString {
    if count == 0 {
        "Select items to clean".into()
    } else {
        format!("Delete {} ({})", items(count), human_size(bytes)).into()
    }
}

/// Tells the user, before they confirm, that deleting cannot be undone.
fn confirm_note(bytes: u64) -> String {
    format!(
        "This frees {}. The items are deleted permanently and cannot be restored.",
        human_size(bytes)
    )
}

fn dialog_panel() -> gpui::Div {
    div()
        .w(px(DIALOG_W))
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .bg(rgb(color::PANEL))
        .border_1()
        .border_color(rgb(color::BORDER))
        .rounded_lg()
}

fn dialog_title(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .font_weight(gpui::FontWeight::BOLD)
        .text_base()
        .child(text.into())
}

fn muted(text: impl Into<SharedString>) -> impl IntoElement {
    div().text_color(rgb(color::MUTED)).child(text.into())
}

/// The main action of a panel, filled with the "safe" color.
fn primary_button(id: &'static str, label: SharedString) -> gpui::Stateful<gpui::Div> {
    filled_button(id, label, color::SAFE)
}

/// A button filled with `bg`; the danger color marks an action that cannot
/// be undone.
fn filled_button(id: &'static str, label: SharedString, bg: u32) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .justify_center()
        .px_3()
        .py_1()
        .rounded_md()
        .bg(rgb(bg))
        .text_color(Hsla::black())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .child(label)
}

fn button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(color::BORDER))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(color::BORDER)))
        .child(label)
}

fn badge(s: Safety) -> impl IntoElement {
    div()
        .px_1p5()
        .rounded_sm()
        .text_xs()
        .bg(rgb(safety_color(s)))
        .text_color(Hsla::black())
        .child(safety_label(s))
}

fn summary(s: Safety, bytes: u64) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(badge(s))
        .child(human_size(bytes))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{
        Live, Scans, add_paths, analyze, confirm_note, delete_label, error_chain, items,
        rules_label, scanning_label,
    };

    #[test]
    fn added_rule_files_keep_their_order_without_duplicates() {
        let mut files = vec![PathBuf::from("a.toml")];
        add_paths(
            &mut files,
            vec![PathBuf::from("b.toml"), PathBuf::from("a.toml")],
        );
        assert_eq!(files, [PathBuf::from("a.toml"), PathBuf::from("b.toml")]);
    }

    #[test]
    fn rules_label_counts_files() {
        assert_eq!(rules_label(1), "1 rule file");
        assert_eq!(rules_label(2), "2 rule files");
    }

    #[test]
    fn error_chain_joins_every_cause() {
        let inner = std::io::Error::other("disk on fire");
        let outer = susuharai_core::rules::RuleError::Read {
            path: PathBuf::from("x.toml"),
            source: inner,
        };
        assert_eq!(
            error_chain(&outer),
            "cannot read rule file x.toml: disk on fire"
        );
    }

    #[test]
    fn confirm_note_warns_that_deleting_cannot_be_undone() {
        assert_eq!(
            confirm_note(1024),
            "This frees 1.0 KiB. The items are deleted permanently and cannot be restored."
        );
    }

    #[test]
    fn delete_label_counts_items_and_bytes() {
        assert_eq!(delete_label(0, 0).as_ref(), "Select items to clean");
        assert_eq!(
            delete_label(1, 2 * 1024 * 1024).as_ref(),
            "Delete 1 item (2.0 MiB)"
        );
        assert_eq!(items(3), "3 items");
    }

    #[test]
    fn scanning_label_shows_the_percentage() {
        assert_eq!(scanning_label(42).as_ref(), "Scanning… 42%");
    }

    #[test]
    fn the_last_preview_shows_what_the_finished_scan_does() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("js/node_modules");
        fs::create_dir_all(&modules).unwrap();
        fs::write(dir.path().join("js/package.json"), "{}").unwrap();
        fs::write(modules.join("big.js"), vec![0; 2 << 20]).unwrap();
        let live = Live::default();
        assert!(live.preview().is_none(), "nothing was found yet");

        let done = analyze(dir.path(), &[], &live).unwrap();

        let preview = live.preview().unwrap();
        assert_eq!(preview.root.size, done.root.size);
        assert_eq!(preview.suggestions.len(), 1);
        assert_eq!(preview.suggestions[0].path, done.suggestions[0].path);
        assert_eq!(preview.plan.selected_count(), 0, "not selectable yet");
        assert_eq!(done.plan.selected_count(), 1);
        assert_eq!(live.percent(), 99, "100 is for the finished window");
    }

    #[test]
    fn only_the_latest_scan_is_current() {
        let mut scans = Scans::default();
        let first = scans.start();
        let second = scans.start();

        assert!(
            !scans.is_current(first),
            "a superseded scan must be ignored"
        );
        assert!(scans.is_current(second), "the latest scan is shown");
    }
}
