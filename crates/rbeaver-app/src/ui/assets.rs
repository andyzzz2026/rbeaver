//! Zero-copy bundled icon assets for RBeaver.
//!
//! `gpui_kit::assets::Assets` only bundles the 108 default component icons, so
//! database/IDE icons such as `Database`, `Table2`, `KeyRound`, `Server`, and
//! `SlidersHorizontal` render blank unless embedded. Using `icon_assets!`
//! embeds only the exact SVGs RBeaver uses as static byte slices (~25 KB total,
//! zero heap cache overhead) instead of pulling the full ~1.5 MB catalog.

use std::borrow::Cow;

use gpui_kit::assets::{Assets as DefaultAssets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    ExtraIcons,
    [
        Activity,
        Check,
        ChevronDown,
        ChevronRight,
        CircleAlert,
        CircleCheck,
        Clock,
        Code,
        CodeXml,
        Columns3,
        Copy,
        CopyPlus,
        Database,
        Download,
        Eye,
        FastForward,
        FileCode,
        FilePlus,
        FileText,
        Hash,
        Key,
        KeyRound,
        Layers,
        Link,
        Link2,
        List,
        Lock,
        Minus,
        Moon,
        PanelLeft,
        PanelRight,
        PanelRightClose,
        PanelRightOpen,
        Pencil,
        Pin,
        Play,
        Plug,
        Plus,
        RefreshCw,
        RotateCcw,
        Save,
        Search,
        Server,
        SlidersHorizontal,
        Sparkles,
        Square,
        Sun,
        Table,
        Table2,
        Terminal,
        Trash,
        TriangleAlert,
        Undo2,
        Unplug,
        X,
        Zap,
    ]
);

/// Asset path for the embedded full-color RBeaver application icon.
pub const APP_ICON_PATH: &str = "rbeaver.svg";
const APP_ICON_SVG: &[u8] = include_bytes!("../../assets/rbeaver.svg");

/// Combined asset source serving RBeaver's selected Lucide icons with fallback
/// to `gpui_kit::assets::Assets` for internal `gpui-component` icons.
#[derive(Clone, Copy, Debug, Default)]
pub struct RBeaverAssets;

impl AssetSource for RBeaverAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON_PATH {
            return Ok(Some(Cow::Borrowed(APP_ICON_SVG)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        DefaultAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = DefaultAssets.list(path)?;
        for extra in ExtraIcons.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        let app_icon = SharedString::from(APP_ICON_PATH);
        if path.is_empty() && !items.contains(&app_icon) {
            items.push(app_icon);
        }
        Ok(items)
    }
}
