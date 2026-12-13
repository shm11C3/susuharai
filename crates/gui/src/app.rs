use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{AnyElement, Context, Hsla, Rgba, SharedString, Window, div, prelude::*, px, rgb};
use susuharai_core::format::human_size;
use susuharai_core::rules::{Env, RuleSet, Safety, builtin_rules};
use susuharai_core::scan::{Node, scan};
use susuharai_core::suggest::{Suggestion, suggest};
use susuharai_core::treemap::Rect;

use crate::layout::{Cell, HEADER, Marks, build_cells, chain_to, node_at};

const TOP_H: f32 = 44.0;
const STATUS_H: f32 = 28.0;
const SIDEBAR_W: f32 = 400.0;
/// Height of the green bar showing how much of a folder can be deleted.
const STRIP_H: f32 = 3.0;
/// Suggestions smaller than this are not listed.
const MIN_SUGGESTION: u64 = 1 << 20;
/// How often the "Scanning…" timer refreshes.
const TICK: Duration = Duration::from_millis(500);

mod color {
    pub const BG: u32 = 0x11131a;
    pub const PANEL: u32 = 0x181b24;
    pub const BORDER: u32 = 0x2a2f3c;
    pub const FG: u32 = 0xe6e8ee;
    pub const MUTED: u32 = 0x8a90a0;
    pub const SAFE: u32 = 0x2f9e64;
    pub const REVIEW: u32 = 0xd99a1e;
    pub const DANGER: u32 = 0xd0453a;
    pub const DIR: [u32; 2] = [0x34415f, 0x45577d];
    pub const FILE: [u32; 2] = [0x262c3b, 0x2f3749];
    pub const SAFE_CELL: [u32; 2] = [0x23704a, 0x2f8c5c];
    pub const REVIEW_CELL: [u32; 2] = [0x8a6416, 0xa3781c];
    pub const DANGER_CELL: [u32; 2] = [0x8a2f28, 0xa53a31];
}

struct Analysis {
    root: Arc<Node>,
    suggestions: Vec<Suggestion>,
    marks: Marks,
    unreadable: usize,
    elapsed: Duration,
}

enum State {
    Scanning(Instant),
    Ready(Analysis),
    Failed(String),
}

struct Hover {
    path: String,
    size: u64,
    safety: Option<Safety>,
    reclaimable: u64,
}

pub struct SusuharaiApp {
    root_path: PathBuf,
    state: State,
    /// Child indices from the scan root to the node shown in the treemap.
    focus: Vec<usize>,
    hover: Option<Hover>,
}

impl SusuharaiApp {
    pub fn new(root_path: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            root_path,
            state: State::Scanning(Instant::now()),
            focus: Vec::new(),
            hover: None,
        };
        app.start_scan(cx);
        app
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        let started = Instant::now();
        self.state = State::Scanning(started);
        self.focus.clear();
        self.hover = None;

        let path = self.root_path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { analyze(&path) })
                .await;
            this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(mut a) => {
                        a.elapsed = started.elapsed();
                        State::Ready(a)
                    }
                    Err(e) => State::Failed(e),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let scanning = this.update(cx, |this, cx| {
                    cx.notify();
                    matches!(this.state, State::Scanning(_))
                });
                if !scanning.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn zoom_to(&mut self, chain: Vec<usize>, cx: &mut Context<Self>) {
        self.focus = chain;
        self.hover = None;
        cx.notify();
    }
}

fn analyze(path: &Path) -> Result<Analysis, String> {
    let result = scan(path).map_err(|e| format!("cannot scan {}: {e}", path.display()))?;
    let rules = RuleSet::new(builtin_rules(), &Env::from_system());
    let mut suggestions = suggest(&result.root, &rules, SystemTime::now());
    suggestions.retain(|s| s.size >= MIN_SUGGESTION);
    let marks = Marks::new(&suggestions, &result.root.path);
    Ok(Analysis {
        root: Arc::new(result.root),
        suggestions,
        marks,
        unreadable: result.errors.len(),
        elapsed: Duration::ZERO,
    })
}

fn safety_color(s: Safety) -> u32 {
    match s {
        Safety::Safe => color::SAFE,
        Safety::Review => color::REVIEW,
        Safety::Danger => color::DANGER,
    }
}

fn safety_label(s: Safety) -> &'static str {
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = match &self.state {
            State::Scanning(started) => centered(format!(
                "Scanning {} … {:.0}s",
                self.root_path.display(),
                started.elapsed().as_secs_f32()
            )),
            State::Failed(e) => centered(e.clone()),
            State::Ready(a) => {
                let viewport = window.viewport_size();
                let w = f32::from(viewport.width) - SIDEBAR_W;
                let h = f32::from(viewport.height) - TOP_H - STATUS_H;
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.treemap(a, w.max(100.0), h.max(100.0), cx))
                    .child(self.sidebar(a, cx))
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
            .child(self.top_bar(cx))
            .child(body)
            .child(self.status_bar())
    }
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
    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut crumbs = div().flex().items_center().gap_1().overflow_hidden();
        if let State::Ready(a) = &self.state {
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
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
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

    fn treemap(&self, a: &Analysis, w: f32, h: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = node_at(&a.root, &self.focus).unwrap_or(&a.root);
        let inherited = (0..=self.focus.len())
            .filter_map(|d| node_at(&a.root, &self.focus[..d]))
            .find_map(|n| a.marks.safety.get(&n.path).copied());
        let cells = build_cells(
            focus,
            Rect::new(0.0, 0.0, w as f64, h as f64),
            &a.marks,
            inherited,
        );

        let base = self.focus.clone();
        let elements = cells.into_iter().enumerate().map(|(n, c)| {
            let (x, y, cw, ch) = (
                c.rect.x as f32,
                c.rect.y as f32,
                c.rect.w as f32,
                c.rect.h as f32,
            );
            let show_label = cw > 56.0 && ch as f64 > HEADER - 2.0;
            let reclaim = (c.safety.is_none() && c.reclaimable > 0).then_some(c.reclaimable);
            let label = match reclaim {
                Some(r) => format!(
                    "{}  {}  ({} deletable)",
                    c.name,
                    human_size(c.size),
                    human_size(r)
                ),
                None => format!("{}  {}", c.name, human_size(c.size)),
            };
            let strip_w = reclaim.map(|r| cw * (r as f64 / c.size.max(1) as f64).min(1.0) as f32);
            let mut chain = base.clone();
            chain.extend(&c.chain);
            let path = node_at(&a.root, &chain)
                .map(|n| n.path.display().to_string())
                .unwrap_or_default();
            let (size, safety, is_dir, reclaimable) = (c.size, c.safety, c.is_dir, c.reclaimable);

            div()
                .id(("cell", n))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(cw))
                .h(px(ch))
                .bg(cell_color(&c))
                .border_1()
                .border_color(rgb(color::BG))
                .overflow_hidden()
                .text_xs()
                .px_1()
                .when(is_dir, |d| d.cursor_pointer())
                .hover(|s| s.border_color(rgb(color::FG)))
                .when(show_label, |d| d.child(div().truncate().child(label)))
                .when_some(strip_w, |d, sw| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .bottom(px(0.))
                            .w(px(sw))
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
                    if is_dir {
                        this.zoom_to(chain.clone(), cx);
                    }
                }))
        });

        div()
            .relative()
            .w(px(w))
            .h(px(h))
            .flex_none()
            .overflow_hidden()
            .children(elements)
    }

    fn sidebar(&self, a: &Analysis, cx: &mut Context<Self>) -> impl IntoElement {
        let total = |s: Safety| -> u64 {
            a.suggestions
                .iter()
                .filter(|x| x.safety == s)
                .map(|x| x.size)
                .sum()
        };
        let rows = a.suggestions.iter().enumerate().map(|(i, s)| {
            let target = s.path.clone();
            let idle = s
                .idle_days
                .map(|d| format!("idle {d}d"))
                .unwrap_or_default();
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
                    let State::Ready(a) = &this.state else { return };
                    let parent = target.parent().unwrap_or(&target);
                    if let Some(chain) = chain_to(&a.root, parent) {
                        this.zoom_to(chain, cx);
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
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
        });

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
            .child(div().truncate().child(text))
    }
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
