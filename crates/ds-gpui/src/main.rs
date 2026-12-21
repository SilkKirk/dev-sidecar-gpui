use gpui::{
    App, AppContext, Bounds, Context, IntoElement, ParentElement, QuitMode, Render, Styled, TaskExt,
    Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_platform::application;

struct Bootstrap;

impl Render for Bootstrap {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(rgb(0x0b1017))
            .text_color(rgb(0xe6edf3))
            .child(div().text_3xl().font_weight(gpui::FontWeight::BOLD).child("DevSidecar"))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x8b949e))
                    .child("Rust + GPUI · GitHub Actions 构建验证中"),
            )
    }
}

fn main() {
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("DevSidecar · Rust + GPUI".into()),
                        ..Default::default()
                    }),
                    app_id: Some("dev-sidecar-gpui".into()),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Bootstrap),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

