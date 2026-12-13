//! susuharai desktop app. Usage: `susuharai-gui [PATH]` (default: home directory).

mod app;
mod layout;

use std::path::PathBuf;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

/// Initial window size in logical pixels.
const WINDOW_W: f32 = 1280.0;
const WINDOW_H: f32 = 800.0;

fn main() {
    let root = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("."));

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(WINDOW_W), px(WINDOW_H)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("susuharai".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| app::SusuharaiApp::new(root, cx)),
        )
        .detach();
        cx.activate(true);
    });
}
