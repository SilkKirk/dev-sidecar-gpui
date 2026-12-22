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
                    title: Some(
                        format!("DevSidecar v{} · Rust + GPUI", env!("CARGO_PKG_VERSION")).into(),
                    ),
                    ..Default::default()
                }),
                app_id: Some("dev-sidecar-gpui".into()),
                ..Default::default()
            };
            cx.open_window(options, move |window, cx| {
                let flag = flag_for_window.clone();
                let app = cx.new(move |cx| DevSidecarApp::new(flag, cx));
                // Intercept the window close request. When owned proxy state
                // cannot be restored, keep the window open and show the
                // blocking recovery panel instead of exiting silently.
                window.on_window_should_close(cx, {
                    let app = app.downgrade();
                    move |_window, cx| {
                        app.update(cx, |this, cx| {
                            if this.is_exit_blocked() {
                                // A recovery failure is already pending; do
                                // not close until the user resolves it.
                                false
                            } else {
                                this.begin_guarded_exit(cx)
                            }
                        })
                        .unwrap_or(false)
                    }
                });
                app
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
