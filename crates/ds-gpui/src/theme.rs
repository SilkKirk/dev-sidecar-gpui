//! Visual language for the native desktop UI.

use gpui::{Div, FontWeight, SharedString, Styled, div, px, rgb};

pub const BG: u32 = 0x080d14;
pub const SIDEBAR: u32 = 0x0c131d;
pub const TOPBAR: u32 = 0x0a111a;
pub const PANEL: u32 = 0x101a26;
pub const PANEL_ALT: u32 = 0x142131;
pub const PANEL_HOVER: u32 = 0x1c2d40;
pub const BORDER: u32 = 0x1f2e40;
pub const TEXT: u32 = 0xe8f0f8;
pub const TEXT_SOFT: u32 = 0xb6c7d8;
pub const MUTED: u32 = 0x8195aa;
pub const ACCENT: u32 = 0x36d399;
pub const ACCENT_SOFT: u32 = 0x0f332b;
pub const ACCENT_HOVER: u32 = 0x5be7b3;
pub const INK: u32 = 0x061b14;
pub const BLUE: u32 = 0x60a5fa;
pub const BLUE_SOFT: u32 = 0x142b47;
pub const PURPLE: u32 = 0xc4a1ff;
pub const PURPLE_SOFT: u32 = 0x2a2141;
pub const WARN: u32 = 0xfbbf65;
pub const WARN_SOFT: u32 = 0x3b2d17;
pub const DANGER: u32 = 0xf87171;
pub const DANGER_SOFT: u32 = 0x3d1f25;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Danger,
    Ghost,
}

pub fn hover_bg(kind: ButtonKind) -> u32 {
    match kind {
        ButtonKind::Primary => ACCENT_HOVER,
        ButtonKind::Secondary | ButtonKind::Ghost => PANEL_HOVER,
        ButtonKind::Danger => 0x552831,
    }
}

pub fn button(label: impl Into<SharedString>, kind: ButtonKind) -> Div {
    let (bg, fg, border) = match kind {
        ButtonKind::Primary => (ACCENT, INK, ACCENT),
        ButtonKind::Secondary => (PANEL_ALT, TEXT, BORDER),
        ButtonKind::Danger => (DANGER_SOFT, DANGER, 0x63303a),
        ButtonKind::Ghost => (PANEL, TEXT_SOFT, BORDER),
    };
    div()
        .px_4()
        .py_2()
        .rounded_lg()
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .border_1()
        .border_color(rgb(border))
        .cursor_pointer()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

pub fn pill(text: impl Into<SharedString>, fg: u32, bg: u32) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_full()
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

pub fn toggle(enabled: bool) -> Div {
    let track = div()
        .w(px(40.0))
        .h(px(22.0))
        .flex()
        .items_center()
        .p_1()
        .rounded_full()
        .bg(rgb(if enabled { ACCENT } else { 0x263649 }))
        .child(
            div()
                .size(px(14.0))
                .rounded_full()
                .bg(rgb(if enabled { INK } else { TEXT_SOFT })),
        );
    if enabled {
        track.justify_end()
    } else {
        track.justify_start()
    }
}

pub fn code_chip(text: impl Into<SharedString>) -> Div {
    div()
        .w_full()
        .overflow_hidden()
        .text_ellipsis()
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x0b131d))
        .border_1()
        .border_color(rgb(BORDER))
        .text_xs()
        .text_color(rgb(TEXT_SOFT))
        .font_family("Consolas")
        .child(text.into())
}

pub fn metric_card(
    label: &str,
    value: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    accent: u32,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        .flex_1()
        .min_w_0()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded_xl()
        .child(div().text_xs().text_color(rgb(MUTED)).child(label.to_string()))
        .child(
            div()
                .text_2xl()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(accent))
                .text_ellipsis()
                .child(value.into()),
        )
        .child(div().text_xs().text_color(rgb(MUTED)).child(hint.into()))
}

pub fn feature_row(
    marker: &str,
    marker_fg: u32,
    marker_bg: u32,
    title: &str,
    body: &str,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap_3()
        .child(
            div()
                .flex_none()
                .size(px(34.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_lg()
                .bg(rgb(marker_bg))
                .text_color(rgb(marker_fg))
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .child(marker.to_string()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(TEXT))
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(body.to_string()),
                ),
        )
}

pub fn page_header(title: &str, subtitle: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_2xl()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(TEXT))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(subtitle),
        )
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KIB {
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.1} KiB", value / KIB)
    } else if value < KIB * KIB * KIB {
        format!("{:.1} MiB", value / (KIB * KIB))
    } else {
        format!("{:.2} GiB", value / (KIB * KIB * KIB))
    }
}

pub fn format_uptime(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut shortened: String = text.chars().take(max_chars).collect();
        shortened.push('…');
        shortened
    }
}

