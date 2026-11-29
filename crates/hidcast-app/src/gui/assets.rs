//! Asset source: gpui-component's default Lucide icons, plus a few extra
//! Lucide icons (assets/icons, ISC licence) and the HIDCast logomark.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

pub struct HidcastAssets;

const MARK: &str = include_str!("../../../../assets/icon/hidcast-mark.svg");

pub const ICON_IDENTIFY: &str = "hidcast/lightbulb.svg";

/// The logomark for the current appearance (its keycap is `currentColor`,
/// which an image can't inherit, so each appearance gets its own copy).
pub fn mark(dark: bool) -> &'static str {
    if dark { "hidcast/mark-dark.svg" } else { "hidcast/mark-light.svg" }
}

impl AssetSource for HidcastAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let own: Option<Cow<'static, [u8]>> = match path {
            ICON_IDENTIFY => Some(Cow::Borrowed(include_bytes!("../../assets/icons/lightbulb.svg"))),
            "hidcast/mark-light.svg" => Some(Cow::Owned(MARK.replace("currentColor", "#15181C").into_bytes())),
            "hidcast/mark-dark.svg" => Some(Cow::Owned(MARK.replace("currentColor", "#E7E9EC").into_bytes())),
            _ => None,
        };
        match own {
            Some(b) => Ok(Some(b)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
