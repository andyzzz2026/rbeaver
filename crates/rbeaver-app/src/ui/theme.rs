//! RBeaver Light & Dark Slate themes and shared semantic design tokens.

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, rgb};

/// Convert a 24-bit RGB hex literal (`0xRRGGBB`) into `Hsla`.
#[inline]
pub fn hex(color: u32) -> Hsla {
    rgb(color).into()
}

/// Shared semantic colors used across Navigator, Table Designer, Data Grid,
/// Object Viewer, SQL Editor, dialogs, and Shell chrome so every panel keeps
/// crisp contrast in both Light and Dark modes.
pub struct UiTokens;

impl UiTokens {
    pub fn pk_gold(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0xf59e0b)
        } else {
            hex(0xb45309)
        }
    }

    pub fn db_cyan(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0x38bdf8)
        } else {
            hex(0x0284c7)
        }
    }

    pub fn accent_blue(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0x3b82f6)
        } else {
            hex(0x2563eb)
        }
    }

    pub fn accent_blue_text(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0x60a5fa)
        } else {
            hex(0x1d4ed8)
        }
    }

    pub fn ok_green(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0x22c55e)
        } else {
            hex(0x15803d)
        }
    }

    pub fn warn_amber(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0xf59e0b)
        } else {
            hex(0xb45309)
        }
    }

    pub fn danger_red(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0xef4444)
        } else {
            hex(0xdc2626)
        }
    }

    pub fn muted_dim(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0x6e7b91)
        } else {
            hex(0x64748b)
        }
    }

    /// Data Grid column type badge colors.
    pub fn type_num(theme: &Theme) -> Hsla {
        Self::accent_blue_text(theme)
    }

    pub fn type_date(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0x2dd4bf)
        } else {
            hex(0x0f766e)
        }
    }

    pub fn type_json(theme: &Theme) -> Hsla {
        Self::warn_amber(theme)
    }

    pub fn type_bin(theme: &Theme) -> Hsla {
        if theme.is_dark() {
            hex(0xc084fc)
        } else {
            hex(0x7e22ce)
        }
    }

    pub fn type_bool(theme: &Theme) -> Hsla {
        Self::ok_green(theme)
    }
}

/// Switches `gpui-component` to `mode` (updating `highlight_theme` for SQL
/// syntax highlighting as well) and applies RBeaver's matching Slate palette
/// immediately across all open windows without requiring a restart.
pub fn apply_rbeaver_theme(mode: ThemeMode, cx: &mut App) {
    Theme::change(mode, None, cx);
    match mode {
        ThemeMode::Light => apply_rbeaver_light_theme(cx),
        ThemeMode::Dark => apply_rbeaver_dark_theme(cx),
    }
}

/// Applies RBeaver's crisp Light Slate + Cobalt Blue palette on top of
/// `gpui-component`'s light theme (preserving its light SQL `highlight_theme`).
pub fn apply_rbeaver_light_theme(cx: &mut App) {
    Theme::update(cx, |theme| {
        let c = &mut theme.colors;

        // Core surfaces
        c.background = hex(0xffffff);
        c.foreground = hex(0x0f172a);
        c.border = hex(0xe2e8f0);
        c.input = hex(0xcbd5e1);
        c.ring = hex(0x2563eb);
        c.caret = hex(0x2563eb);

        // Sidebar & chrome
        c.sidebar = hex(0xf4f6fa);
        c.sidebar_foreground = hex(0x1e293b);
        c.sidebar_border = hex(0xe2e8f0);
        c.sidebar_accent = hex(0xe6ebf2);
        c.sidebar_accent_foreground = hex(0x0f172a);
        c.sidebar_primary = hex(0x2563eb);
        c.sidebar_primary_foreground = hex(0xffffff);
        c.title_bar = hex(0xf4f6fa);
        c.title_bar_border = hex(0xe2e8f0);
        c.status_bar = hex(0xf4f6fa);
        c.status_bar_border = hex(0xe2e8f0);

        // Dock Tabs
        c.tab_bar = hex(0xf1f5f9);
        c.tab_bar_segmented = hex(0xe2e8f0);
        c.tab = hex(0xf1f5f9);
        c.tab_foreground = hex(0x475569);
        c.tab_active = hex(0xffffff);
        c.tab_active_foreground = hex(0x0f172a);

        // Subtle neutral hover surface (`accent`) & muted tokens
        c.accent = hex(0xe8edf5);
        c.accent_foreground = hex(0x0f172a);
        c.muted = hex(0xf1f5f9);
        c.muted_foreground = hex(0x64748b);
        c.popover = hex(0xffffff);
        c.popover_foreground = hex(0x0f172a);

        // Primary Cobalt Blue CTA
        c.primary = hex(0x2563eb);
        c.primary_hover = hex(0x1d4ed8);
        c.primary_active = hex(0x1e40af);
        c.primary_foreground = hex(0xffffff);
        c.button_primary = hex(0x2563eb);
        c.button_primary_hover = hex(0x1d4ed8);
        c.button_primary_active = hex(0x1e40af);
        c.button_primary_foreground = hex(0xffffff);

        // Secondary / subtle buttons
        c.secondary = hex(0xf1f5f9);
        c.secondary_hover = hex(0xe2e8f0);
        c.secondary_active = hex(0xcbd5e1);
        c.secondary_foreground = hex(0x0f172a);
        c.button = hex(0xf1f5f9);
        c.button_hover = hex(0xe2e8f0);
        c.button_active = hex(0xcbd5e1);
        c.button_foreground = hex(0x0f172a);
        c.button_secondary = hex(0xf1f5f9);
        c.button_secondary_hover = hex(0xe2e8f0);
        c.button_secondary_active = hex(0xcbd5e1);
        c.button_secondary_foreground = hex(0x0f172a);

        // Semantic status & button variants
        c.danger = hex(0xdc2626);
        c.danger_hover = hex(0xb91c1c);
        c.danger_active = hex(0x991b1b);
        c.danger_foreground = hex(0xffffff);
        c.button_danger = hex(0xdc2626);
        c.button_danger_hover = hex(0xb91c1c);
        c.button_danger_active = hex(0x991b1b);
        c.button_danger_foreground = hex(0xffffff);

        c.success = hex(0x16a34a);
        c.success_hover = hex(0x15803d);
        c.success_active = hex(0x166534);
        c.success_foreground = hex(0xffffff);
        c.button_success = hex(0x16a34a);
        c.button_success_hover = hex(0x15803d);
        c.button_success_active = hex(0x166534);
        c.button_success_foreground = hex(0xffffff);

        c.warning = hex(0xd97706);
        c.warning_hover = hex(0xb45309);
        c.warning_active = hex(0x92400e);
        c.warning_foreground = hex(0xffffff);
        c.button_warning = hex(0xd97706);
        c.button_warning_hover = hex(0xb45309);
        c.button_warning_active = hex(0x92400e);
        c.button_warning_foreground = hex(0xffffff);

        c.info = hex(0x0284c7);
        c.info_hover = hex(0x0369a1);
        c.info_active = hex(0x075985);
        c.info_foreground = hex(0xffffff);
        c.button_info = hex(0x0284c7);
        c.button_info_hover = hex(0x0369a1);
        c.button_info_active = hex(0x075985);
        c.button_info_foreground = hex(0xffffff);

        // Lists & Tree
        c.list = hex(0xf4f6fa);
        c.list_even = hex(0xf4f6fa);
        c.list_head = hex(0xf1f5f9);
        c.list_hover = hex(0xe8edf5);
        c.list_active = hex(0x2563eb).opacity(0.12);
        c.list_active_border = hex(0x2563eb);
        c.list_highlight_foreground = hex(0x1d4ed8);

        // Data Tables
        c.table = hex(0xffffff);
        c.table_head = hex(0xf8fafc);
        c.table_head_foreground = hex(0x475569);
        c.table_even = hex(0xf8fafc);
        c.table_hover = hex(0xeff6ff);
        c.table_active = hex(0x2563eb).opacity(0.12);
        c.table_active_border = hex(0x2563eb);
        c.table_row_border = hex(0xe2e8f0);
        c.table_foot = hex(0xf8fafc);
        c.table_foot_foreground = hex(0x475569);

        c.drag_border = hex(0x2563eb);
        c.drop_target = hex(0x2563eb).opacity(0.18);
        c.selection = hex(0x2563eb).opacity(0.20);
    });
}

/// Applies RBeaver's refined Dark Slate palette on top of `gpui-component`'s
/// dark theme via `Theme::update` so `theme.tokens` and `gpui_base::Theme`
/// stay synchronized with `theme.colors`.
pub fn apply_rbeaver_dark_theme(cx: &mut App) {
    Theme::update(cx, |theme| {
        let c = &mut theme.colors;

        // Core surfaces
        c.background = hex(0x111318);
        c.foreground = hex(0xe6eaf2);
        c.border = hex(0x252a35);
        c.input = hex(0x272d39);
        c.ring = hex(0x3b82f6);
        c.caret = hex(0x60a5fa);

        // Sidebar & chrome
        c.sidebar = hex(0x161920);
        c.sidebar_foreground = hex(0xdce3ef);
        c.sidebar_border = hex(0x252a35);
        c.sidebar_accent = hex(0x1f2532);
        c.sidebar_accent_foreground = hex(0xf8fafc);
        c.sidebar_primary = hex(0x3b82f6);
        c.sidebar_primary_foreground = hex(0xffffff);
        c.title_bar = hex(0x161920);
        c.title_bar_border = hex(0x252a35);
        c.status_bar = hex(0x161920);
        c.status_bar_border = hex(0x252a35);

        // Dock Tabs
        c.tab_bar = hex(0x161920);
        c.tab_bar_segmented = hex(0x111318);
        c.tab = hex(0x161920);
        c.tab_foreground = hex(0x8896ab);
        c.tab_active = hex(0x111318);
        c.tab_active_foreground = hex(0xf8fafc);

        // Subtle neutral hover surface (`accent`) & muted tokens
        c.accent = hex(0x1e2430);
        c.accent_foreground = hex(0xf8fafc);
        c.muted = hex(0x1c2028);
        c.muted_foreground = hex(0x8b98ae);
        c.popover = hex(0x181c24);
        c.popover_foreground = hex(0xe6eaf2);

        // Primary Cobalt Blue CTA
        c.primary = hex(0x3b82f6);
        c.primary_hover = hex(0x2563eb);
        c.primary_active = hex(0x1d4ed8);
        c.primary_foreground = hex(0xffffff);
        c.button_primary = hex(0x3b82f6);
        c.button_primary_hover = hex(0x2563eb);
        c.button_primary_active = hex(0x1d4ed8);
        c.button_primary_foreground = hex(0xffffff);

        // Secondary / subtle buttons
        c.secondary = hex(0x1e232e);
        c.secondary_hover = hex(0x262d3b);
        c.secondary_active = hex(0x2d3545);
        c.secondary_foreground = hex(0xe2e8f0);
        c.button = hex(0x1e232e);
        c.button_hover = hex(0x262d3b);
        c.button_active = hex(0x2d3545);
        c.button_foreground = hex(0xe2e8f0);
        c.button_secondary = hex(0x1e232e);
        c.button_secondary_hover = hex(0x262d3b);
        c.button_secondary_active = hex(0x2d3545);
        c.button_secondary_foreground = hex(0xe2e8f0);

        // Semantic status & button variants (crisp contrast on Dark Slate)
        c.danger = hex(0xdc2626);
        c.danger_hover = hex(0xef4444);
        c.danger_active = hex(0xb91c1c);
        c.danger_foreground = hex(0xffffff);
        c.button_danger = hex(0xdc2626);
        c.button_danger_hover = hex(0xef4444);
        c.button_danger_active = hex(0xb91c1c);
        c.button_danger_foreground = hex(0xffffff);

        c.success = hex(0x16a34a);
        c.success_hover = hex(0x22c55e);
        c.success_active = hex(0x15803d);
        c.success_foreground = hex(0xffffff);
        c.button_success = hex(0x16a34a);
        c.button_success_hover = hex(0x22c55e);
        c.button_success_active = hex(0x15803d);
        c.button_success_foreground = hex(0xffffff);

        c.warning = hex(0xd97706);
        c.warning_hover = hex(0xf59e0b);
        c.warning_active = hex(0xb45309);
        c.warning_foreground = hex(0xffffff);
        c.button_warning = hex(0xd97706);
        c.button_warning_hover = hex(0xf59e0b);
        c.button_warning_active = hex(0xb45309);
        c.button_warning_foreground = hex(0xffffff);

        c.info = hex(0x0284c7);
        c.info_hover = hex(0x0ea5e9);
        c.info_active = hex(0x0369a1);
        c.info_foreground = hex(0xffffff);
        c.button_info = hex(0x0284c7);
        c.button_info_hover = hex(0x0ea5e9);
        c.button_info_active = hex(0x0369a1);
        c.button_info_foreground = hex(0xffffff);

        // Lists & Tree
        c.list = hex(0x161920);
        c.list_even = hex(0x161920);
        c.list_head = hex(0x161920);
        c.list_hover = hex(0x1e2430);
        c.list_active = hex(0x3b82f6).opacity(0.16);
        c.list_active_border = hex(0x3b82f6);
        c.list_highlight_foreground = hex(0x60a5fa);

        // Data Tables
        c.table = hex(0x111318);
        c.table_head = hex(0x161920);
        c.table_head_foreground = hex(0x94a3b8);
        c.table_even = hex(0x14171f);
        c.table_hover = hex(0x1c212c);
        c.table_active = hex(0x3b82f6).opacity(0.14);
        c.table_active_border = hex(0x3b82f6);
        c.table_row_border = hex(0x1e232e);
        c.table_foot = hex(0x161920);
        c.table_foot_foreground = hex(0x8b98ae);

        c.drag_border = hex(0x3b82f6);
        c.drop_target = hex(0x3b82f6).opacity(0.24);
        c.selection = hex(0x3b82f6).opacity(0.30);
    });
}
