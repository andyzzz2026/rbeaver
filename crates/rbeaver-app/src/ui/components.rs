//! Stateless reusable UI primitives shared across RBeaver panels.
//!
//! All helpers construct lightweight GPUI elements without allocating extra
//! `Entity` handles or retaining state, keeping memory overhead near zero.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::*;

use crate::ui::theme::UiTokens;

/// Subtle tinted pill badge (e.g. `MySQL`, `PG`, `NOT NULL`, `Yes`, `PRIMARY`).
pub fn badge_pill(label: impl Into<SharedString>, color: Hsla) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(4.0))
        .border_1()
        .border_color(color.opacity(0.35))
        .bg(color.opacity(0.14))
        .child(
            Label::new(label)
                .text_xs()
                .font_semibold()
                .text_color(color),
        )
}

/// Tinted pill badge with a leading small Lucide icon (e.g. `[🔑 PK]`, `Read-Only`).
pub fn badge_pill_with_icon(
    icon: LucideIcon,
    label: impl Into<SharedString>,
    color: Hsla,
) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(4.0))
        .px(px(6.0))
        .py(px(1.5))
        .rounded(px(4.0))
        .border_1()
        .border_color(color.opacity(0.38))
        .bg(color.opacity(0.16))
        .child(Icon::new(icon).xsmall().text_color(color))
        .child(
            Label::new(label)
                .text_xs()
                .font_semibold()
                .text_color(color),
        )
}

/// Muted italic `NULL` cell pill for schemas and data displays.
pub fn null_pill(theme: &Theme) -> Div {
    let muted = UiTokens::muted_dim(theme);
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(muted.opacity(0.14))
        .child(Label::new("NULL").text_xs().italic().text_color(muted))
}

/// Recessed container wrapping a row of `segmented_tab` items (e.g. `Data | Properties`).
pub fn segmented_tab_group(theme: &Theme) -> Div {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .p(px(2.0))
        .gap(px(2.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
}

/// Single interactive tab inside a `segmented_tab_group`.
pub fn segmented_tab(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    label: impl Into<SharedString>,
    active: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let accent = UiTokens::accent_blue(theme);
    let active_fg = UiTokens::accent_blue_text(theme);
    let fg = if active {
        active_fg
    } else {
        theme.muted_foreground
    };

    h_flex()
        .id(id)
        .h(px(24.0))
        .px(px(10.0))
        .gap(px(6.0))
        .items_center()
        .rounded(px(4.0))
        .cursor_pointer()
        .border_1()
        .border_color(if active {
            accent.opacity(0.45)
        } else {
            transparent_black()
        })
        .bg(if active {
            accent.opacity(0.16)
        } else {
            transparent_black()
        })
        .hover(|s| {
            if active {
                s
            } else {
                s.bg(theme.accent).text_color(theme.foreground)
            }
        })
        .child(Icon::new(icon).xsmall().text_color(fg))
        .child(Label::new(label).text_xs().font_medium().text_color(fg))
}

/// Vertical left-rail navigation tab used inside `TableDesignerPanel` and
/// `DatabaseObjectViewerPanel`, with optional right-aligned count badge.
pub fn vertical_nav_item(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    label: impl Into<SharedString>,
    count: Option<usize>,
    active: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let accent = UiTokens::accent_blue(theme);
    let icon_color = if active {
        UiTokens::accent_blue_text(theme)
    } else {
        theme.muted_foreground
    };
    let text_color = if active {
        theme.foreground
    } else {
        theme.muted_foreground
    };

    h_flex()
        .id(id)
        .h(px(29.0))
        .px(px(9.0))
        .gap(px(8.0))
        .items_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .border_1()
        .border_color(if active {
            accent.opacity(0.32)
        } else {
            transparent_black()
        })
        .bg(if active {
            accent.opacity(0.16)
        } else {
            transparent_black()
        })
        .hover(|s| {
            if active {
                s
            } else {
                s.bg(theme.accent)
            }
        })
        .child(Icon::new(icon).xsmall().text_color(icon_color))
        .child(
            Label::new(label)
                .text_xs()
                .font_medium()
                .text_color(text_color)
                .truncate(),
        )
        .children(count.map(|n| {
            Label::new(n.to_string())
                .ml_auto()
                .text_xs()
                .text_color(UiTokens::muted_dim(theme))
        }))
}

/// Compact metadata table header cell.
pub fn hdr_cell(title: &'static str, width: Option<Pixels>, muted: Hsla) -> AnyElement {
    let mut d = div().overflow_hidden();
    if let Some(w) = width {
        d = d.w(w).flex_shrink_0();
    } else {
        d = d.flex_1().min_w_0();
    }
    d.child(
        Label::new(title)
            .text_xs()
            .font_semibold()
            .text_color(muted)
            .truncate(),
    )
    .into_any_element()
}

/// Fixed-width truncated metadata table cell.
pub fn val_fixed(text: impl Into<SharedString>, width: Pixels, color: Hsla) -> AnyElement {
    div()
        .w(width)
        .flex_shrink_0()
        .overflow_hidden()
        .child(Label::new(text).text_xs().text_color(color).truncate())
        .into_any_element()
}

/// Flexible remaining-width truncated metadata table cell.
pub fn val_flex(text: impl Into<SharedString>, color: Hsla) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(Label::new(text).text_xs().text_color(color).truncate())
        .into_any_element()
}

/// Compact schema diff indicator pill (`+1 col`, `~2 col`, `-1 idx`).
pub fn diff_badge(text: String, color: Hsla) -> AnyElement {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(color.opacity(0.18))
        .child(Label::new(text).text_xs().font_semibold().text_color(color))
        .into_any_element()
}
