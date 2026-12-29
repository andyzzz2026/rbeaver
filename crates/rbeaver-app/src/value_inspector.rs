//! Collapsible right-side Value Inspector panel for the Result Data Grid.
//!
//! Tracks the currently selected cell and provides `Auto`, `Text`, `JSON` (pretty-printed
//! with syntax highlighting & valid/invalid badge), and `Hex` dump viewers, plus
//! `Copy Value`, `Set NULL`, and direct editing synced back into the grid's `EditBuffer`.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, TabSize};
use gpui_kit::component::label::Label;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{
    CellValue, ColumnMeta, ColumnType, MAX_INLINE_BINARY_EDIT_BYTES, format_hex_dump,
    looks_like_json, parse_cell_input, try_pretty_json,
};
use uuid::Uuid;

use crate::ui::theme::UiTokens;

fn uuid_key(id: Uuid) -> u64 {
    id.as_u128() as u64
}

/// Formatter/viewer mode for the Value Inspector panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueViewMode {
    Auto,
    Text,
    Json,
    Hex,
}

/// Resolved concrete rendering mode when `ValueViewMode::Auto` is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedValueMode {
    Text,
    Json,
    Hex,
}

/// Events emitted by [`ValueInspectorView`] back to its parent [`DataGridView`].
#[derive(Debug, Clone)]
pub enum ValueInspectorEvent {
    ApplyCellEdit {
        row: usize,
        col: usize,
        value: CellValue,
    },
    SetNull {
        row: usize,
        col: usize,
    },
    ClosePanel,
}

/// Snapshot of the currently selected cell pushed from `DataGridView` into `ValueInspectorView`.
#[derive(Debug, Clone)]
pub struct InspectedCell {
    pub row: usize,
    pub col: usize,
    pub column: ColumnMeta,
    pub value: CellValue,
    pub is_dirty: bool,
    pub editable: bool,
    pub read_only_reason: Option<String>,
}

/// Resolves the concrete viewer mode (`Text` / `Json` / `Hex`) for a cell.
pub fn resolve_value_mode(
    requested: ValueViewMode,
    col_type: ColumnType,
    value: &CellValue,
) -> ResolvedValueMode {
    match requested {
        ValueViewMode::Text => ResolvedValueMode::Text,
        ValueViewMode::Json => ResolvedValueMode::Json,
        ValueViewMode::Hex => ResolvedValueMode::Hex,
        ValueViewMode::Auto => {
            if matches!(value, CellValue::Bytes(_)) || col_type == ColumnType::Binary {
                ResolvedValueMode::Hex
            } else if col_type == ColumnType::Json {
                ResolvedValueMode::Json
            } else if let CellValue::Text(s) = value
                && looks_like_json(s)
            {
                ResolvedValueMode::Json
            } else {
                ResolvedValueMode::Text
            }
        }
    }
}

/// Collapsible right-docked Value Inspector panel.
pub struct ValueInspectorView {
    panel_id: Uuid,
    mode: ValueViewMode,
    inspected: Option<InspectedCell>,

    // Editors for Text, JSON (syntax-highlighted), and Hex dump
    text_editor: Entity<EditorState>,
    json_editor: Entity<EditorState>,
    hex_dump_text: SharedString,

    // Validation / status state
    json_valid: Option<bool>,
    parse_error: Option<SharedString>,
    suppress_sync: bool,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ValueInspectorEvent> for ValueInspectorView {}

impl ValueInspectorView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(false)
                .soft_wrap(true)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .placeholder("Select a cell to inspect or edit its value...")
        });
        let json_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .line_number(true)
                .soft_wrap(true)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
                .placeholder("{}")
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &text_editor,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) && !this.suppress_sync {
                    this.on_editor_text_changed(false, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &json_editor,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) && !this.suppress_sync {
                    this.on_editor_text_changed(true, cx);
                }
            },
        ));

        Self {
            panel_id: Uuid::new_v4(),
            mode: ValueViewMode::Auto,
            inspected: None,
            text_editor,
            json_editor,
            hex_dump_text: "".into(),
            json_valid: None,
            parse_error: None,
            suppress_sync: false,
            _subscriptions: subscriptions,
        }
    }

    /// Updates the inspected cell snapshot from `DataGridView`.
    pub fn set_cell(
        &mut self,
        cell: Option<InspectedCell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inspected = cell;
        self.parse_error = None;
        self.refresh_editors_from_inspected(window, cx);
        cx.notify();
    }

    fn resolved_mode(&self) -> ResolvedValueMode {
        match &self.inspected {
            Some(c) => resolve_value_mode(self.mode, c.column.data_type, &c.value),
            None => ResolvedValueMode::Text,
        }
    }

    fn set_mode(&mut self, mode: ValueViewMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.parse_error = None;
            self.refresh_editors_from_inspected(window, cx);
            cx.notify();
        }
    }

    fn refresh_editors_from_inspected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.suppress_sync = true;

        let Some(cell) = &self.inspected else {
            self.text_editor
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.json_editor
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.hex_dump_text = "".into();
            self.json_valid = None;
            self.suppress_sync = false;
            return;
        };

        let raw_text = match &cell.value {
            CellValue::Null => String::new(),
            CellValue::Bytes(b) => {
                if b.len() > MAX_INLINE_BINARY_EDIT_BYTES {
                    format!(
                        "[Binary payload: {} bytes — too large for text view; inspect in Hex mode]",
                        b.len()
                    )
                } else {
                    let mut hex = String::with_capacity(2 + b.len() * 2);
                    hex.push_str("0x");
                    for byte in b.iter() {
                        use std::fmt::Write as _;
                        let _ = write!(&mut hex, "{byte:02X}");
                    }
                    hex
                }
            }
            other => other.to_display_string().to_string(),
        };

        // Hex dump representation
        self.hex_dump_text = match &cell.value {
            CellValue::Null => "(NULL)".into(),
            CellValue::Bytes(b) => format_hex_dump(b).into(),
            other => format_hex_dump(other.to_display_string().as_bytes()).into(),
        };

        // JSON pretty-print + validity status
        let (json_display, json_valid) = if cell.value.is_null()
            || matches!(cell.value, CellValue::Bytes(_))
        {
            (String::new(), None)
        } else {
            match try_pretty_json(&raw_text) {
                Ok(pretty) => (pretty, Some(true)),
                Err(_) => (raw_text.clone(), Some(false)),
            }
        };
        self.json_valid = json_valid;

        let resolved = resolve_value_mode(self.mode, cell.column.data_type, &cell.value);
        match resolved {
            ResolvedValueMode::Json => {
                self.json_editor
                    .update(cx, |s, cx| s.set_value(json_display, window, cx));
            }
            ResolvedValueMode::Text | ResolvedValueMode::Hex => {
                self.text_editor
                    .update(cx, |s, cx| s.set_value(raw_text, window, cx));
            }
        }

        self.suppress_sync = false;
    }

    fn on_editor_text_changed(&mut self, from_json_editor: bool, cx: &mut Context<Self>) {
        let Some(cell) = self.inspected.clone() else {
            return;
        };

        let raw = if from_json_editor {
            self.json_editor.read(cx).value().to_string()
        } else {
            self.text_editor.read(cx).value().to_string()
        };

        if from_json_editor {
            self.json_valid = if raw.trim().is_empty() {
                None
            } else {
                Some(try_pretty_json(&raw).is_ok())
            };
        }

        if !cell.editable {
            // Read-only grid: show hint, do not stage edit
            self.parse_error = cell
                .read_only_reason
                .clone()
                .map(SharedString::from)
                .or_else(|| Some("Grid is read-only".into()));
            cx.notify();
            return;
        }

        match parse_cell_input(&raw, cell.column.data_type) {
            Ok(parsed) => {
                self.parse_error = None;
                if let Some(insp) = &mut self.inspected {
                    insp.value = parsed.clone();
                    insp.is_dirty = true;
                }
                cx.emit(ValueInspectorEvent::ApplyCellEdit {
                    row: cell.row,
                    col: cell.col,
                    value: parsed,
                });
            }
            Err(err) => {
                self.parse_error = Some(err.into());
            }
        }
        cx.notify();
    }

    fn format_json_in_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.json_editor.read(cx).value().to_string();
        match try_pretty_json(&raw) {
            Ok(pretty) => {
                self.json_valid = Some(true);
                self.parse_error = None;
                self.suppress_sync = true;
                self.json_editor
                    .update(cx, |s, cx| s.set_value(pretty, window, cx));
                self.suppress_sync = false;
                if let Some(cell) = &self.inspected
                    && cell.editable
                {
                    self.on_editor_text_changed(true, cx);
                }
                cx.notify();
            }
            Err(err) => {
                self.json_valid = Some(false);
                self.parse_error = Some(format!("JSON error: {err}").into());
                cx.notify();
            }
        }
    }

    fn copy_value(&self, cx: &mut Context<Self>) {
        let Some(cell) = &self.inspected else {
            return;
        };
        let text = match self.resolved_mode() {
            ResolvedValueMode::Json => self.json_editor.read(cx).value().to_string(),
            ResolvedValueMode::Hex => self.hex_dump_text.to_string(),
            ResolvedValueMode::Text => match &cell.value {
                CellValue::Null => String::new(),
                other => other.to_display_string().to_string(),
            },
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn set_null(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.inspected.clone() else {
            return;
        };
        if !cell.editable {
            return;
        }
        if let Some(insp) = &mut self.inspected {
            insp.value = CellValue::Null;
            insp.is_dirty = true;
        }
        self.refresh_editors_from_inspected(window, cx);
        cx.emit(ValueInspectorEvent::SetNull {
            row: cell.row,
            col: cell.col,
        });
        cx.notify();
    }
}

impl Render for ValueInspectorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let accent = UiTokens::accent_blue(theme);
        let ok = UiTokens::ok_green(theme);
        let warn = UiTokens::warn_amber(theme);
        let danger = UiTokens::danger_red(theme);

        let resolved = self.resolved_mode();
        let mode = self.mode;
        let pid = uuid_key(self.panel_id);

        let header_info = self.inspected.as_ref().map(|c| {
            let len_info = match &c.value {
                CellValue::Null => "NULL".to_string(),
                CellValue::Bytes(b) => format!("{} byte(s)", b.len()),
                other => format!("{} char(s)", other.to_display_string().chars().count()),
            };
            (
                c.column.name.to_string(),
                c.column.raw_type_name.to_string(),
                c.column.is_primary_key,
                c.value.is_null(),
                c.is_dirty,
                c.editable,
                c.read_only_reason.clone(),
                len_info,
            )
        });

        let has_cell = header_info.is_some();
        let can_edit = header_info.as_ref().is_some_and(|h| h.5);
        let is_null = header_info.as_ref().is_some_and(|h| h.3);
        let ro_tooltip = header_info
            .as_ref()
            .and_then(|h| h.6.clone())
            .unwrap_or_else(|| "Select a cell to edit".to_string());

        v_flex()
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .border_l_1()
            .border_color(border)
            // Top Header: Title + Column Metadata + Collapse
            .child(
                h_flex()
                    .h(px(30.0))
                    .px(px(8.0))
                    .gap(px(6.0))
                    .items_center()
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .bg(theme.sidebar)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.0))
                            .items_center()
                            .overflow_hidden()
                            .child(Label::new("Value").text_xs().font_semibold().flex_shrink_0())
                            .when_some(header_info.as_ref(), |row, info| {
                                row.child(Label::new("•").text_xs().text_color(muted).flex_shrink_0())
                                    .when(info.2, |r| {
                                        r.child(
                                            Icon::new(LucideIcon::Key)
                                                .xsmall()
                                                .text_color(UiTokens::pk_gold(theme)),
                                        )
                                    })
                                    .child(
                                        Label::new(info.0.clone())
                                            .text_xs()
                                            .font_medium()
                                            .truncate(),
                                    )
                                    .child(
                                        Label::new(info.1.clone())
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate(),
                                    )
                                    .when(info.4, |r| {
                                        r.child(
                                            div()
                                                .px(px(4.0))
                                                .py(px(1.0))
                                                .flex_shrink_0()
                                                .rounded(px(3.0))
                                                .bg(warn.opacity(0.18))
                                                .child(
                                                    Label::new("MODIFIED")
                                                        .text_xs()
                                                        .font_semibold()
                                                        .text_color(warn),
                                                ),
                                        )
                                    })
                            }),
                    )
                    .child(
                        Button::new(("vi-close", pid))
                            .flex_shrink_0()
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(LucideIcon::PanelRightClose).xsmall())
                            .tooltip("Collapse Value Panel")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ValueInspectorEvent::ClosePanel);
                            })),
                    ),
            )
            // Mode Switcher & Quick Actions Bar
            .child(
                h_flex()
                    .h(px(30.0))
                    .px(px(6.0))
                    .gap(px(4.0))
                    .items_center()
                    .min_w_0()
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(border)
                    .bg(theme.sidebar.opacity(0.65))
                    .child(
                        Button::new(("vi-mode-auto", pid))
                            .xsmall()
                            .when(mode == ValueViewMode::Auto, |b| b.primary())
                            .when(mode != ValueViewMode::Auto, |b| b.ghost())
                            .label("Auto")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_mode(ValueViewMode::Auto, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("vi-mode-text", pid))
                            .xsmall()
                            .when(mode == ValueViewMode::Text, |b| b.primary())
                            .when(mode != ValueViewMode::Text, |b| b.ghost())
                            .label("Text")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_mode(ValueViewMode::Text, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("vi-mode-json", pid))
                            .xsmall()
                            .when(mode == ValueViewMode::Json, |b| b.primary())
                            .when(mode != ValueViewMode::Json, |b| b.ghost())
                            .label("JSON")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_mode(ValueViewMode::Json, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("vi-mode-hex", pid))
                            .xsmall()
                            .when(mode == ValueViewMode::Hex, |b| b.primary())
                            .when(mode != ValueViewMode::Hex, |b| b.ghost())
                            .label("Hex")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_mode(ValueViewMode::Hex, window, cx);
                            })),
                    )
                    // JSON valid / invalid badge
                    .when(resolved == ResolvedValueMode::Json, |row| {
                        row.when_some(self.json_valid, |r, valid| {
                            let (label, color) = if valid {
                                ("Valid JSON", ok)
                            } else {
                                ("Invalid JSON", danger)
                            };
                            r.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .border_1()
                                    .border_color(color.opacity(0.5))
                                    .bg(color.opacity(0.12))
                                    .child(Label::new(label).text_xs().text_color(color)),
                            )
                        })
                    })
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap(px(4.0))
                            .items_center()
                            .when(resolved == ResolvedValueMode::Json, |r| {
                                r.child(
                                    Button::new(("vi-fmt-json", pid))
                                        .xsmall()
                                        .ghost()
                                        .disabled(!has_cell)
                                        .label("Pretty")
                                        .tooltip("Format / Pretty-print JSON")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.format_json_in_editor(window, cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new(("vi-copy", pid))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!has_cell)
                                    .icon(Icon::new(LucideIcon::Copy).xsmall())
                                    .tooltip("Copy Value")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.copy_value(cx);
                                    })),
                            )
                            .child(
                                Button::new(("vi-null", pid))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!can_edit || is_null)
                                    .label("NULL")
                                    .tooltip(if can_edit {
                                        "Set cell value to NULL".to_string()
                                    } else {
                                        ro_tooltip
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_null(window, cx);
                                    })),
                            ),
                    ),
            )
            // Inline validation/read-only warning strip
            .when_some(self.parse_error.clone(), |col, err| {
                col.child(
                    h_flex()
                        .px(px(8.0))
                        .py(px(4.0))
                        .gap(px(5.0))
                        .items_center()
                        .border_b_1()
                        .border_color(danger.opacity(0.5))
                        .bg(danger.opacity(0.10))
                        .child(Icon::new(LucideIcon::CircleAlert).xsmall().text_color(danger))
                        .child(Label::new(err).text_xs().text_color(danger).truncate()),
                )
            })
            // Body Viewer / Editor
            .child(if !has_cell {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(12.0))
                    .child(
                        Label::new("Select a cell in the grid to inspect its value")
                            .text_xs()
                            .text_color(muted),
                    )
                    .into_any_element()
            } else {
                match resolved {
                    ResolvedValueMode::Text => div()
                        .flex_1()
                        .min_h_0()
                        .size_full()
                        .child(
                            Editor::new(&self.text_editor)
                                .bordered(false)
                                .h_full(),
                        )
                        .into_any_element(),
                    ResolvedValueMode::Json => div()
                        .flex_1()
                        .min_h_0()
                        .size_full()
                        .child(
                            Editor::new(&self.json_editor)
                                .bordered(false)
                                .h_full(),
                        )
                        .into_any_element(),
                    ResolvedValueMode::Hex => div()
                        .id(("vi-hex-scroll", pid))
                        .flex_1()
                        .min_h_0()
                        .size_full()
                        .p(px(8.0))
                        .overflow_scroll()
                        .child(
                            Label::new(self.hex_dump_text.clone())
                                .text_xs()
                                .font_family(mono),
                        )
                        .into_any_element(),
                }
            })
            // Footer Metadata Bar
            .child(
                h_flex()
                    .h(px(24.0))
                    .px(px(8.0))
                    .gap(px(8.0))
                    .items_center()
                    .border_t_1()
                    .border_color(border)
                    .bg(theme.sidebar)
                    .when_some(header_info, |row, info| {
                        row.child(Label::new(info.7).text_xs().text_color(muted))
                            .child(
                                Label::new(if info.5 {
                                    "Editable (auto-staged)"
                                } else {
                                    "Read-Only"
                                })
                                .ml_auto()
                                .text_xs()
                                .text_color(if info.5 { accent } else { muted }),
                            )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{ResolvedValueMode, ValueViewMode, resolve_value_mode};
    use rbeaver_core::{CellValue, ColumnType, parse_hex_bytes};

    #[test]
    fn auto_mode_detects_json_binary_and_text() {
        assert_eq!(
            resolve_value_mode(
                ValueViewMode::Auto,
                ColumnType::Text,
                &CellValue::Text("{\"k\":1}".into())
            ),
            ResolvedValueMode::Json
        );
        assert_eq!(
            resolve_value_mode(
                ValueViewMode::Auto,
                ColumnType::Json,
                &CellValue::Null
            ),
            ResolvedValueMode::Json
        );
        assert_eq!(
            resolve_value_mode(
                ValueViewMode::Auto,
                ColumnType::Binary,
                &CellValue::Bytes(parse_hex_bytes("0xDEAD").unwrap())
            ),
            ResolvedValueMode::Hex
        );
        assert_eq!(
            resolve_value_mode(
                ValueViewMode::Auto,
                ColumnType::Text,
                &CellValue::Text("/uploads/cv_file.pdf".into())
            ),
            ResolvedValueMode::Text
        );
        // Manual override takes precedence
        assert_eq!(
            resolve_value_mode(
                ValueViewMode::Hex,
                ColumnType::Text,
                &CellValue::Text("hello".into())
            ),
            ResolvedValueMode::Hex
        );
    }
}
