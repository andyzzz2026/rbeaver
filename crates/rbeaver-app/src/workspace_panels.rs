//! Center Dock panels: Welcome empty state panel.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::*;

use crate::state::{AppState, ConnectionDialogMode};

/// Default welcome / empty-state panel in the Center Dock.
pub struct WelcomePanel {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
}

impl EventEmitter<PanelEvent> for WelcomePanel {}

impl Focusable for WelcomePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for WelcomePanel {
    fn panel_name(&self) -> &'static str {
        "rbeaver-welcome"
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for WelcomePanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some("Welcome".into())
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .items_center()
            .gap(px(6.0))
            .child(Icon::new(LucideIcon::Database).small())
            .child(Label::new("Welcome").text_sm())
    }
}

impl WelcomePanel {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        Self {
            app_state,
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Render for WelcomePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let card_bg = theme.sidebar;

        let conn_count = self.app_state.read(cx).connections.len();
        let active_sessions = self.app_state.read(cx).sessions.len();

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .gap(px(16.0))
            .child(
                v_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(Icon::new(LucideIcon::Database).large())
                    .child(Label::new("RBeaver").text_xl().font_bold())
                    .child(
                        Label::new(
                            "Lightweight, memory-optimized native Database IDE built in Rust + GPUI",
                        )
                        .text_sm()
                        .text_color(muted),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(10.0))
                    .child(
                        Button::new("welcome-new-conn")
                            .primary()
                            .icon(Icon::new(LucideIcon::Plus).small())
                            .label("New Connection")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app_state.update(cx, |s, cx| {
                                    s.request_open_connection_dialog(
                                        ConnectionDialogMode::Create,
                                        cx,
                                    );
                                });
                            })),
                    )
                    .child(
                        Button::new("welcome-new-sql")
                            .icon(Icon::new(LucideIcon::Terminal).small())
                            .label("New SQL Editor")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.app_state.update(cx, |s, cx| {
                                    s.request_open_sql_editor(None, None, cx);
                                });
                            })),
                    ),
            )
            .child(
                v_flex()
                    .w(px(460.0))
                    .p(px(14.0))
                    .gap(px(6.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(
                        Label::new("Workspace Summary")
                            .text_sm()
                            .font_semibold(),
                    )
                    .child(
                        Label::new(format!(
                            "Saved profiles: {conn_count}  •  Active sessions: {active_sessions}  •  Default fetch limit: {} rows",
                            rbeaver_core::DEFAULT_FETCH_LIMIT
                        ))
                        .text_xs()
                        .text_color(muted),
                    )
                    .child(
                        Label::new(
                            "Built-in Pure-Rust drivers: MySQL / MariaDB (3306), PostgreSQL (5432), SSH Tunnel (russh), OS Keyring secrets.",
                        )
                        .text_xs()
                        .text_color(muted),
                    )
                    .child(
                        Label::new(
                            "Expand any connection in the left Connections navigator to connect lazily without freezing the UI.",
                        )
                        .text_xs()
                        .text_color(muted),
                    ),
            )
    }
}
