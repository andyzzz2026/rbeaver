//! Export Data modal dialog — streams result batches to CSV, JSON, SQL INSERT, XML, or TSV files
//! off-thread via `TokioBridge::spawn_blocking` to avoid UI blocking and RAM spikes.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use chrono::Local;
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rbeaver_core::{
    EngineKind, ExportFormat, ExportOptions, ResultBatch, export_batch_to_file,
    export_batch_to_writer,
};

use crate::tokio_bridge::TokioBridge;
use crate::ui::theme::UiTokens;

#[derive(Debug, Clone)]
enum ExportStatus {
    Idle,
    Running,
    Success(String),
    Error(String),
}

pub struct ExportDialogView {
    batch: Arc<ResultBatch>,
    selected_rows: Vec<usize>,
    export_selected_only: bool,
    format: ExportFormat,
    engine: EngineKind,
    include_headers: bool,
    null_as_literal: bool,
    pretty_json: bool,

    path_input: Entity<InputState>,
    table_input: Entity<InputState>,
    schema_input: Entity<InputState>,

    status: ExportStatus,
}

impl ExportDialogView {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        batch: Arc<ResultBatch>,
        default_table: String,
        default_schema: Option<String>,
        engine: EngineKind,
        selected_rows: Option<Vec<usize>>,
        default_selected_only: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog_view = cx.new(|cx| {
            Self::new(
                batch,
                default_table,
                default_schema,
                engine,
                selected_rows,
                default_selected_only,
                window,
                cx,
            )
        });

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title("Export Data")
                .w(px(560.0))
                .overlay(true)
                .overlay_closable(true)
                .child(dialog_view.clone())
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        batch: Arc<ResultBatch>,
        default_table: String,
        default_schema: Option<String>,
        engine: EngineKind,
        selected_rows: Option<Vec<usize>>,
        default_selected_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected_rows = selected_rows.unwrap_or_default();
        let export_selected_only = default_selected_only && !selected_rows.is_empty();
        let safe_table = sanitize_filename(&default_table);
        let default_path = default_export_path(&safe_table, ExportFormat::Csv);

        let path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path to output file...")
                .default_value(default_path)
        });
        let table_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Table name")
                .default_value(default_table)
        });
        let schema_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional schema / database")
                .default_value(default_schema.unwrap_or_default())
        });

        Self {
            batch,
            selected_rows,
            export_selected_only,
            format: ExportFormat::Csv,
            engine,
            include_headers: true,
            null_as_literal: false,
            pretty_json: true,
            path_input,
            table_input,
            schema_input,
            status: ExportStatus::Idle,
        }
    }

    fn set_format(&mut self, fmt: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        if self.format == fmt {
            return;
        }
        self.format = fmt;

        // Update file extension in the path input automatically
        let current = self.path_input.read(cx).value().to_string();
        let updated = replace_extension(&current, fmt.extension());
        self.path_input.update(cx, |state, cx| {
            state.set_value(updated, window, cx);
        });
        cx.notify();
    }

    fn build_options(&self, cx: &App) -> ExportOptions {
        let table_name = self.table_input.read(cx).value().trim().to_string();
        let schema_raw = self.schema_input.read(cx).value().trim().to_string();
        ExportOptions {
            format: self.format,
            include_headers: self.include_headers,
            null_representation: if self.null_as_literal {
                "NULL".to_string()
            } else {
                String::new()
            },
            table_name: if table_name.is_empty() {
                "exported_table".to_string()
            } else {
                table_name
            },
            schema_name: if schema_raw.is_empty() {
                None
            } else {
                Some(schema_raw)
            },
            engine: self.engine,
            pretty_json: self.pretty_json,
            row_indices: if self.export_selected_only && !self.selected_rows.is_empty() {
                Some(self.selected_rows.clone())
            } else {
                None
            },
        }
    }

    fn start_file_export(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, ExportStatus::Running) {
            return;
        }
        let path_str = self.path_input.read(cx).value().trim().to_string();
        if path_str.is_empty() {
            self.status = ExportStatus::Error("Please enter an output file path.".to_string());
            cx.notify();
            return;
        }

        let path = PathBuf::from(&path_str);
        let batch = self.batch.clone();
        let options = self.build_options(cx);
        self.status = ExportStatus::Running;
        cx.notify();

        let rx = TokioBridge::spawn_blocking(move || -> Result<(usize, u64), String> {
            let started = Instant::now();
            let count = export_batch_to_file(&batch, &options, &path).map_err(|e| e.to_string())?;
            Ok((count, started.elapsed().as_millis() as u64))
        });

        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok((rows, ms)) => {
                        view.status = ExportStatus::Success(format!(
                            "Exported {rows} row(s) to {path_str} in {ms} ms"
                        ));
                    }
                    Err(err) => {
                        view.status = ExportStatus::Error(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_to_clipboard(&mut self, cx: &mut Context<Self>) {
        if matches!(self.status, ExportStatus::Running) {
            return;
        }
        let batch = self.batch.clone();
        let options = self.build_options(cx);
        self.status = ExportStatus::Running;
        cx.notify();

        let rx = TokioBridge::spawn_blocking(move || -> Result<(String, usize), String> {
            let mut buf = Vec::with_capacity(4096);
            let rows = export_batch_to_writer(&batch, &options, &mut buf)
                .map_err(|e| e.to_string())?;
            let text = String::from_utf8(buf).map_err(|e| e.to_string())?;
            Ok((text, rows))
        });

        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok((text, rows)) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        view.status = ExportStatus::Success(format!(
                            "Copied {rows} row(s) ({}) to clipboard",
                            view.format.label()
                        ));
                    }
                    Err(err) => {
                        view.status = ExportStatus::Error(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for ExportDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let is_running = matches!(self.status, ExportStatus::Running);
        let row_count = self.batch.row_count;
        let selected_count = self.selected_rows.len();
        let col_count = self.batch.columns.len();
        let summary_text = if self.export_selected_only && selected_count > 0 {
            format!(
                "Selected {selected_count} of {row_count} row(s) × {col_count} column(s) (streaming writer)"
            )
        } else {
            format!(
                "Current result set: {row_count} row(s) × {col_count} column(s) (streaming writer)"
            )
        };

        let formats = [
            ExportFormat::Csv,
            ExportFormat::Json,
            ExportFormat::SqlInsert,
            ExportFormat::Xml,
            ExportFormat::Tsv,
        ];

        v_flex()
            .w_full()
            .gap(px(14.0))
            .pt(px(4.0))
            // Summary line
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .bg(theme.sidebar)
                    .child(Icon::new(LucideIcon::Table).small().text_color(muted))
                    .child(Label::new(summary_text).text_xs().text_color(muted)),
            )
            // Optional selected-rows toggle
            .when(selected_count > 0, |col| {
                col.child(
                    Checkbox::new("exp-selected-only")
                        .checked(self.export_selected_only)
                        .label(format!(
                            "Export selected rows only ({selected_count} of {row_count} rows)"
                        ))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.export_selected_only = *checked;
                            cx.notify();
                        })),
                )
            })
            // Format selector
            .child(
                v_flex()
                    .gap(px(6.0))
                    .child(Label::new("Format").text_xs().font_semibold())
                    .child(h_flex().gap(px(6.0)).children(formats.into_iter().map(|fmt| {
                        let active = self.format == fmt;
                        Button::new(("exp-fmt", fmt as usize))
                            .small()
                            .when(active, |b| b.primary())
                            .when(!active, |b| b.outline())
                            .label(fmt.label())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_format(fmt, window, cx);
                            }))
                    }))),
            )
            // Output path
            .child(
                v_flex()
                    .gap(px(6.0))
                    .child(Label::new("Output File Path").text_xs().font_semibold())
                    .child(Input::new(&self.path_input).small()),
            )
            // Format-specific options
            .child(match self.format {
                ExportFormat::Csv | ExportFormat::Tsv => v_flex()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .child(
                        Checkbox::new("exp-headers")
                            .checked(self.include_headers)
                            .label("Include column headers in first row")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.include_headers = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("exp-null-literal")
                            .checked(self.null_as_literal)
                            .label("Write NULL values as literal \"NULL\" (unchecked = empty cell)")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.null_as_literal = *checked;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
                ExportFormat::Json => v_flex()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .child(
                        Checkbox::new("exp-json-pretty")
                            .checked(self.pretty_json)
                            .label("Pretty-print JSON array (one object per line)")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.pretty_json = *checked;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
                ExportFormat::SqlInsert => v_flex()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(4.0))
                                    .child(Label::new("Schema (optional)").text_xs().text_color(muted))
                                    .child(Input::new(&self.schema_input).small()),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(4.0))
                                    .child(Label::new("Table Name").text_xs().text_color(muted))
                                    .child(Input::new(&self.table_input).small()),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(Label::new("SQL Dialect:").text_xs().text_color(muted))
                            .child(
                                Button::new("exp-dialect-pg")
                                    .xsmall()
                                    .when(self.engine == EngineKind::PostgreSql, |b| b.primary())
                                    .when(self.engine != EngineKind::PostgreSql, |b| b.outline())
                                    .label("PostgreSQL (\")")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.engine = EngineKind::PostgreSql;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("exp-dialect-mysql")
                                    .xsmall()
                                    .when(self.engine != EngineKind::PostgreSql, |b| b.primary())
                                    .when(self.engine == EngineKind::PostgreSql, |b| b.outline())
                                    .label("MySQL / MariaDB (`)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.engine = EngineKind::MySql;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
                ExportFormat::Xml => v_flex()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .gap(px(4.0))
                            .child(
                                Label::new("Root Element / Table Name")
                                    .text_xs()
                                    .text_color(muted),
                            )
                            .child(Input::new(&self.table_input).small()),
                    )
                    .child(
                        Checkbox::new("exp-xml-null-literal")
                            .checked(self.null_as_literal)
                            .label("Write NULL values as <col>NULL</col> (unchecked = <col/>)")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.null_as_literal = *checked;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            })
            // Status banner
            .children(match &self.status {
                ExportStatus::Idle => None,
                ExportStatus::Running => Some(
                    h_flex()
                        .w_full()
                        .overflow_hidden()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(border)
                        .child(Spinner::new().xsmall())
                        .child(Label::new("Streaming export to disk...").text_xs())
                        .into_any_element(),
                ),
                ExportStatus::Success(msg) => {
                    let ok = UiTokens::ok_green(cx.theme());
                    Some(
                        h_flex()
                            .w_full()
                            .overflow_hidden()
                            .items_start()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(ok.opacity(0.6))
                            .bg(ok.opacity(0.12))
                            .child(
                                Icon::new(LucideIcon::CircleCheck)
                                    .small()
                                    .text_color(ok)
                                    .flex_shrink_0()
                                    .mt(px(2.0)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .text_color(ok)
                                    .whitespace_normal()
                                    .child(msg.clone()),
                            )
                            .into_any_element(),
                    )
                }
                ExportStatus::Error(err) => {
                    let danger = UiTokens::danger_red(cx.theme());
                    Some(
                        h_flex()
                            .w_full()
                            .overflow_hidden()
                            .items_start()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(danger.opacity(0.6))
                            .bg(danger.opacity(0.12))
                            .child(
                                Icon::new(LucideIcon::CircleAlert)
                                    .small()
                                    .text_color(danger)
                                    .flex_shrink_0()
                                    .mt(px(2.0)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .text_color(danger)
                                    .whitespace_normal()
                                    .child(err.clone()),
                            )
                            .into_any_element(),
                    )
                }
            })
            // Footer action buttons
            .child(
                h_flex()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(border)
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::new("exp-copy-clip")
                            .small()
                            .outline()
                            .disabled(is_running)
                            .icon(Icon::new(LucideIcon::Copy).xsmall())
                            .label("Copy to Clipboard")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_to_clipboard(cx);
                            })),
                    )
                    .child(
                        Button::new("exp-write-file")
                            .small()
                            .primary()
                            .disabled(is_running)
                            .icon(Icon::new(LucideIcon::Download).xsmall())
                            .label("Export to File")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_file_export(cx);
                            })),
                    ),
            )
    }
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "result".to_string()
    } else {
        cleaned
    }
}

fn default_export_path(table: &str, format: ExportFormat) -> String {
    let ts = Local::now().format("%Y%m%d_%H%M%S");
    let filename = format!("{table}_{ts}.{}", format.extension());

    let base_dir = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .map(|home| {
            let dl = home.join("Downloads");
            if dl.is_dir() { dl } else { home }
        })
        .unwrap_or_else(|| PathBuf::from("."));

    base_dir.join(filename).to_string_lossy().to_string()
}

fn replace_extension(path: &str, new_ext: &str) -> String {
    let mut pb = PathBuf::from(path);
    pb.set_extension(new_ext);
    pb.to_string_lossy().to_string()
}
