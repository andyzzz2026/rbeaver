//! About RBeaver modal dialog — displays app icon, dynamic version, build date,
//! repository link, and a "Check new version" button.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use crate::ui::assets::APP_ICON_PATH;

pub const REPO_URL: &str = "https://github.com/andyzzz2026/rbeaver";

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| AboutDialogView);
    window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
        dialog
            .title(format!("About {}", rbeaver_storage::APP_NAME))
            .w(px(420.0))
            .overlay(true)
            .overlay_closable(true)
            .child(view.clone())
    });
}

struct AboutDialogView;

impl Render for AboutDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let primary = theme.primary;
        let version = format!("v{}", env!("CARGO_PKG_VERSION"));
        let build_date = env!("RBEAVER_BUILD_DATE");

        v_flex()
            .w_full()
            .gap(px(14.0))
            .pt(px(4.0))
            // Header: App icon + name + tagline
            .child(
                h_flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        img(SharedString::from(APP_ICON_PATH))
                            .size(px(64.0))
                            .flex_shrink_0(),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(3.0))
                            .child(
                                Label::new(rbeaver_storage::APP_NAME)
                                    .text_lg()
                                    .font_bold(),
                            )
                            .child(
                                Label::new("Lightweight, native Database IDE")
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    ),
            )
            // Metadata card
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .bg(theme.sidebar)
                    .child(info_row("Version", version, muted, theme.foreground))
                    .child(info_row(
                        "Build Date",
                        build_date.to_string(),
                        muted,
                        theme.foreground,
                    ))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                Label::new("Website")
                                    .w(px(76.0))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(muted),
                            )
                            .child(
                                div()
                                    .id("about-website-link")
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .text_color(primary)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .whitespace_normal()
                                    .child(REPO_URL)
                                    .on_click(|_, _, cx| {
                                        cx.open_url(REPO_URL);
                                    }),
                            ),
                    ),
            )
            // Footer actions
            .child(
                h_flex()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(border)
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("about-check-version")
                            .small()
                            .primary()
                            .icon(Icon::new(LucideIcon::RefreshCw).xsmall())
                            .label("Check new version")
                            .on_click(|_, _, cx| {
                                cx.open_url(REPO_URL);
                            }),
                    ),
            )
    }
}

fn info_row(label: &str, value: String, muted: Hsla, fg: Hsla) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .gap(px(10.0))
        .child(
            Label::new(label.to_string())
                .w(px(76.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(muted),
        )
        .child(
            Label::new(value)
                .text_xs()
                .font_medium()
                .text_color(fg),
        )
}
