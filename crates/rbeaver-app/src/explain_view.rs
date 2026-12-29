//! Dedicated Explain Execution Plan sub-tab view rendered inside `SqlEditorPanel`.
//!
//! Displays a tree-indented execution plan table highlighting full table scans,
//! index accesses, joins, sorts, estimated rows, costs, and extra notes, alongside
//! a toggleable raw JSON / text view.

use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, TabSize};
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{ExplainPlan, ScanKind, format_number_with_separators};

use crate::state::engine_short_badge;
use crate::ui::theme::UiTokens;

pub struct ExplainPlanView {
    plan: Arc<ExplainPlan>,
    show_raw: bool,
    copied: bool,
    raw_editor: Entity<EditorState>,
}

impl ExplainPlanView {
    pub fn new(plan: Arc<ExplainPlan>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let raw_text = plan.raw_json.clone();
        let raw_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .default_value(raw_text)
        });

        Self {
            plan,
            show_raw: false,
            copied: false,
            raw_editor,
        }
    }

    pub fn plan(&self) -> &Arc<ExplainPlan> {
        &self.plan
    }

    fn copy_raw(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.plan.raw_json.clone()));
        self.copied = true;
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let warn = UiTokens::warn_amber(theme);
        let ok = UiTokens::ok_green(theme);

        let engine_badge = engine_short_badge(self.plan.engine);
        let node_count = self.plan.node_count();
        let cost_label = self
            .plan
            .total_cost
            .map(|c| format!("Cost: {c:.2}"))
            .unwrap_or_default();
        let plan_time_label = self
            .plan
            .planning_time_ms
            .map(|t| format!("Planning: {t:.2} ms"))
            .unwrap_or_default();

        h_flex()
            .h(px(34.0))
            .px(px(10.0))
            .gap(px(8.0))
            .items_center()
            .border_b_1()
            .border_color(border)
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(Icon::new(LucideIcon::Layers).xsmall().text_color(muted))
                    .child(
                        Label::new(format!("Explain Plan ({engine_badge})"))
                            .text_xs()
                            .font_semibold(),
                    ),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(border)
                    .child(
                        Label::new(format!("{node_count} node(s)"))
                            .text_xs()
                            .text_color(muted),
                    ),
            )
            .when(!cost_label.is_empty(), |row| {
                row.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(border)
                        .child(Label::new(cost_label).text_xs().text_color(muted)),
                )
            })
            .when(!plan_time_label.is_empty(), |row| {
                row.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(border)
                        .child(Label::new(plan_time_label).text_xs().text_color(muted)),
                )
            })
            .when(self.plan.has_full_table_scan, |row| {
                row.child(
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(7.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(warn.opacity(0.55))
                        .bg(warn.opacity(0.14))
                        .child(Icon::new(LucideIcon::TriangleAlert).xsmall().text_color(warn))
                        .child(
                            Label::new("Full Table Scan")
                                .text_xs()
                                .font_semibold()
                                .text_color(warn),
                        ),
                )
            })
            .when(!self.plan.has_full_table_scan, |row| {
                row.child(
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(7.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(ok.opacity(0.45))
                        .bg(ok.opacity(0.12))
                        .child(Icon::new(LucideIcon::Zap).xsmall().text_color(ok))
                        .child(Label::new("No Full Scans").text_xs().text_color(ok)),
                )
            })
            .child(
                h_flex()
                    .ml_auto()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("explain-mode-visual")
                            .xsmall()
                            .when(!self.show_raw, |b| b.primary())
                            .when(self.show_raw, |b| b.ghost())
                            .label("Visual Plan")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_raw = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("explain-mode-raw")
                            .xsmall()
                            .when(self.show_raw, |b| b.primary())
                            .when(!self.show_raw, |b| b.ghost())
                            .label("Raw JSON")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_raw = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("explain-copy-raw")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(if self.copied {
                                LucideIcon::Check
                            } else {
                                LucideIcon::Copy
                            }).xsmall())
                            .label(if self.copied { "Copied" } else { "Copy JSON" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_raw(cx);
                            })),
                    ),
            )
    }

    fn render_visual_plan(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let hover_bg = theme.list_hover;
        let warn = UiTokens::warn_amber(theme);
        let ok = UiTokens::ok_green(theme);
        let info = UiTokens::db_cyan(theme);
        let mono = theme.mono_font_family.clone();

        let rows = self.plan.flatten();

        let header_row = h_flex()
            .w_full()
            .h(px(28.0))
            .px(px(10.0))
            .gap(px(8.0))
            .items_center()
            .border_b_1()
            .border_color(border)
            .bg(theme.sidebar)
            .text_xs()
            .text_color(muted)
            .child(div().w(px(260.0)).flex_shrink_0().child(Label::new("Operation").text_xs().font_semibold()))
            .child(div().w(px(140.0)).flex_shrink_0().child(Label::new("Table").text_xs().font_semibold()))
            .child(div().w(px(160.0)).flex_shrink_0().child(Label::new("Key / Index").text_xs().font_semibold()))
            .child(div().w(px(90.0)).flex_shrink_0().child(Label::new("Est. Rows").text_xs().font_semibold()))
            .child(div().w(px(80.0)).flex_shrink_0().child(Label::new("Cost").text_xs().font_semibold()))
            .child(div().flex_1().min_w_0().child(Label::new("Extra").text_xs().font_semibold()));

        let body_rows: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(ix, flat)| {
                let node = flat.node;
                let (icon, accent) = match node.scan_kind {
                    ScanKind::FullTableScan => (LucideIcon::TriangleAlert, warn),
                    ScanKind::IndexScan => (LucideIcon::Zap, ok),
                    ScanKind::Join | ScanKind::Sort | ScanKind::Aggregate => {
                        (LucideIcon::Layers, info)
                    }
                    _ => (LucideIcon::CircleCheck, muted),
                };

                let indent_px = (flat.depth as f32) * 18.0;
                let branch = if flat.depth == 0 {
                    ""
                } else if flat.is_last_sibling {
                    "└─ "
                } else {
                    "├─ "
                };

                let table_str = node.relation.as_deref().unwrap_or("—").to_string();
                let key_str = match (&node.index_name, &node.access_type) {
                    (Some(idx), Some(at)) => format!("{idx} ({at})"),
                    (Some(idx), None) => idx.clone(),
                    (None, Some(at)) => at.clone(),
                    (None, None) => "—".to_string(),
                };
                let rows_str = node
                    .estimated_rows
                    .map(|r| format_number_with_separators(&format!("{r:.0}")))
                    .unwrap_or_else(|| "—".to_string());
                let cost_str = node
                    .total_cost
                    .map(|c| format!("{c:.2}"))
                    .unwrap_or_else(|| "—".to_string());
                let extra_str = if node.extra.is_empty() {
                    "—".to_string()
                } else {
                    node.extra.join(" • ")
                };

                h_flex()
                    .id(("explain-row", ix))
                    .w_full()
                    .min_h(px(30.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .gap(px(8.0))
                    .items_center()
                    .border_b_1()
                    .border_color(border.opacity(0.6))
                    .when(node.scan_kind.is_warning(), |r| r.bg(warn.opacity(0.06)))
                    .hover(move |s| s.bg(hover_bg))
                    .child(
                        h_flex()
                            .w(px(260.0))
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(5.0))
                            .pl(px(indent_px))
                            .when(!branch.is_empty(), |r| {
                                r.child(
                                    Label::new(branch)
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(muted),
                                )
                            })
                            .child(Icon::new(icon).xsmall().text_color(accent))
                            .child(
                                Label::new(node.operation.clone())
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(if node.scan_kind.is_warning() {
                                        warn
                                    } else if node.scan_kind == ScanKind::IndexScan {
                                        ok
                                    } else {
                                        theme.foreground
                                    })
                                    .truncate(),
                            ),
                    )
                    .child(
                        div()
                            .w(px(140.0))
                            .flex_shrink_0()
                            .child(Label::new(table_str).text_xs().font_family(mono.clone()).truncate()),
                    )
                    .child(
                        div()
                            .w(px(160.0))
                            .flex_shrink_0()
                            .child(
                                Label::new(key_str)
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(if node.index_name.is_some() {
                                        ok
                                    } else {
                                        muted
                                    })
                                    .truncate(),
                            ),
                    )
                    .child(
                        div()
                            .w(px(90.0))
                            .flex_shrink_0()
                            .child(Label::new(rows_str).text_xs().font_family(mono.clone()).truncate()),
                    )
                    .child(
                        div()
                            .w(px(80.0))
                            .flex_shrink_0()
                            .child(Label::new(cost_str).text_xs().font_family(mono.clone()).truncate()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(extra_str)
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate(),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        v_flex()
            .id("explain-visual-scroll")
            .size_full()
            .min_h_0()
            .child(header_row)
            .child(
                div()
                    .id("explain-rows-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .overflow_x_scroll()
                    .child(v_flex().w_full().min_w(px(860.0)).children(body_rows)),
            )
    }
}

impl Render for ExplainPlanView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        v_flex()
            .size_full()
            .min_h_0()
            .bg(bg)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().size_full().child(if self.show_raw {
                Editor::new(&self.raw_editor)
                    .bordered(false)
                    .size_full()
                    .into_any_element()
            } else {
                self.render_visual_plan(cx).into_any_element()
            }))
    }
}
