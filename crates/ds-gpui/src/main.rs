// The release executable is a desktop application. Building it for the
// Windows GUI subsystem prevents Windows from attaching a console window
// when the user launches the exe from Explorer or a terminal.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod theme;

use std::sync::{Arc, atomic::AtomicBool};

use app::DevSidecarApp;
use gpui::{
    App, AppContext, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use gpui_platform::application;

fn main() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let system_proxy_owned = Arc::new(AtomicBool::new(false));
            let flag_for_window = system_proxy_owned.clone();
            let bounds = Bounds::centered(None, size(px(1240.0), px(820.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(1040.0), px(700.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("DevSidecar · Rust + GPUI".into()),
                    ..Default::default()
                }),
                app_id: Some("dev-sidecar-gpui".into()),
                ..Default::default()
            };
            cx.open_window(options, move |_, cx| {
                let flag = flag_for_window.clone();
                cx.new(move |cx| DevSidecarApp::new(flag, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
