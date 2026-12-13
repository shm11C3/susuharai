//! susuharai desktop app. Usage: `susuharai-gui [PATH] [--rules FILE]...`
//! (default PATH: home directory). Rule files can also be added from the app.
//!
//! Release builds use the Windows GUI subsystem, so no console window opens
//! next to the app. Debug builds keep the console for logs and panics.
//!
//! Set `SUSUHARAI_DISPLAY` to open the window on another display: `secondary`
//! for the first display that is not the primary one, or an index into the
//! connected displays (`0`, `1`, ...). The window then opens in the background
//! without taking focus, which keeps development runs out of the way.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod layout;

use std::ffi::OsString;
use std::path::PathBuf;

use gpui::{
    App, Bounds, DisplayId, Pixels, Size, TitlebarOptions, WindowBounds, WindowOptions, prelude::*,
    px, size,
};
use gpui_platform::application;

/// Initial window size in logical pixels.
const WINDOW_W: f32 = 1280.0;
const WINDOW_H: f32 = 800.0;
/// The window never covers more than this share of its display.
const MAX_DISPLAY_SHARE: f32 = 0.9;
/// Environment variable that picks the display the window opens on.
const DISPLAY_ENV: &str = "SUSUHARAI_DISPLAY";

/// Which display to open the window on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayChoice {
    /// The first display that is not the primary one.
    Secondary,
    /// An index into the connected displays.
    Index(usize),
}

impl DisplayChoice {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("secondary") {
            Some(Self::Secondary)
        } else {
            value.parse().ok().map(Self::Index)
        }
    }

    fn resolve(self, cx: &App) -> Option<DisplayId> {
        let displays = cx.displays();
        match self {
            Self::Index(i) => displays.get(i).map(|d| d.id()),
            Self::Secondary => {
                let primary = cx.primary_display().map(|d| d.id());
                displays
                    .iter()
                    .map(|d| d.id())
                    .find(|id| Some(*id) != primary)
            }
        }
    }
}

/// The default window size, shrunk to fit `display` if it is smaller.
fn window_size(display: Option<DisplayId>, cx: &App) -> Size<Pixels> {
    let wanted = size(px(WINDOW_W), px(WINDOW_H));
    let Some(screen) = display
        .and_then(|id| cx.find_display(id))
        .map(|d| d.bounds().size)
    else {
        return wanted;
    };
    let fit = |want: Pixels, have: Pixels| {
        let limit = have * MAX_DISPLAY_SHARE;
        if want < limit { want } else { limit }
    };
    size(
        fit(wanted.width, screen.width),
        fit(wanted.height, screen.height),
    )
}

/// Command-line arguments: `[PATH] [--rules FILE]...`.
#[derive(Debug, Default)]
struct Args {
    root: Option<PathBuf>,
    rule_files: Vec<PathBuf>,
}

impl Args {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut parsed = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--rules" {
                let file = args.next().ok_or("--rules needs a file")?;
                parsed.rule_files.push(file.into());
            } else if arg.to_string_lossy().starts_with("--") {
                return Err(format!("unknown option {}", arg.display()));
            } else if parsed.root.replace(arg.into()).is_some() {
                return Err("give at most one folder to scan".to_owned());
            }
        }
        Ok(parsed)
    }
}

fn main() {
    let (args, args_error) = match Args::parse(std::env::args_os().skip(1)) {
        Ok(args) => (args, None),
        Err(e) => (Args::default(), Some(e)),
    };
    let rule_files = args.rule_files;
    let root = args
        .root
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    // Absolute paths read better in the window and compare correctly with
    // the running executable's path.
    let root = std::path::absolute(&root).unwrap_or(root);
    let choice = std::env::var(DISPLAY_ENV)
        .ok()
        .and_then(|v| DisplayChoice::parse(&v));

    application().run(move |cx: &mut App| {
        let display = choice.and_then(|c| c.resolve(cx));
        let bounds = Bounds::centered(display, window_size(display, cx), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id: display,
                focus: choice.is_none(),
                titlebar: Some(TitlebarOptions {
                    title: Some("susuharai".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| app::SusuharaiApp::new(root, rule_files, args_error, cx)),
        )
        .detach();
        if choice.is_none() {
            cx.activate(true);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{Args, DisplayChoice};

    fn parse(args: &[&str]) -> Result<Args, String> {
        Args::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn args_take_a_path_and_repeated_rule_files() {
        let args = parse(&["~/dev", "--rules", "a.toml", "--rules", "b.toml"]).unwrap();
        assert_eq!(args.root, Some(PathBuf::from("~/dev")));
        assert_eq!(
            args.rule_files,
            [PathBuf::from("a.toml"), PathBuf::from("b.toml")]
        );

        let args = parse(&["--rules", "a.toml"]).unwrap();
        assert_eq!(args.root, None);
    }

    #[test]
    fn args_reject_a_missing_rule_file_or_unknown_flags() {
        assert!(parse(&["--rules"]).is_err(), "--rules needs a file");
        assert!(parse(&["--colour"]).is_err(), "unknown flags are errors");
        assert!(parse(&["a", "b"]).is_err(), "only one path");
    }

    #[test]
    fn display_choice_accepts_secondary_or_an_index() {
        assert_eq!(
            DisplayChoice::parse("Secondary"),
            Some(DisplayChoice::Secondary)
        );
        assert_eq!(DisplayChoice::parse(" 1 "), Some(DisplayChoice::Index(1)));
        assert_eq!(DisplayChoice::parse("left"), None);
    }
}
