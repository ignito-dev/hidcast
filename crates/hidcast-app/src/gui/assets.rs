//! Asset source: only the Lucide icons the app and its components use
//! (assets/icons, ISC licence; see ATTRIBUTION.txt there) and the HIDCast
//! logomark. GPUI Kit's default bundle isn't used, so its icons aren't
//! compiled in.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

pub struct HidcastAssets;

const MARK: &str = include_str!("../../../../assets/icon/hidcast-mark.svg");

pub const ICON_IDENTIFY: &str = "hidcast/lightbulb.svg";
/// What carries the keyboard and mouse, on the line of the picture: USB for
/// a dongle plugged in here, Bluetooth for a receiver. Lucide's icons.
pub const ICON_USB: &str = "icons/usb.svg";
pub const ICON_BLUETOOTH: &str = "icons/bluetooth.svg";
/// The header's "Help" button.
pub const ICON_HELP: &str = "icons/circle-question-mark.svg";

/// `icons/<name>.svg`, the paths gpui-component's `IconName`s load.
macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        &[$((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../../assets/icons/", $name, ".svg")))),*]
    };
}

/// Ours (`IconName::…` in this crate) plus those gpui-component's buttons,
/// inputs, menus, dialogs and checkboxes use internally.
const ICONS: &[(&str, &[u8])] = icons![
    "asterisk",
    "bluetooth",
    "case-sensitive",
    "check",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "circle-alert",
    "circle-check",
    "circle-question-mark",
    "circle-x",
    "close",
    "copy",
    "delete",
    "external-link",
    "eye",
    "eye-off",
    "file",
    "info",
    "loader",
    "minus",
    "play",
    "plus",
    "replace",
    "settings",
    "triangle-alert",
    "usb",
];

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
        if own.is_some() {
            return Ok(own);
        }
        match ICONS.iter().find(|(p, _)| *p == path) {
            Some((_, b)) => Ok(Some(Cow::Borrowed(b))),
            None => {
                log::debug!("asset not bundled: {path}");
                Ok(None)
            }
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::{IconName, IconNamed as _};

    /// Every icon the app names is bundled.
    #[test]
    fn used_icons_are_bundled() {
        use IconName::*;
        for i in [
            ChevronDown, ChevronLeft, ChevronRight, ChevronUp, CircleAlert, CircleCheck, Copy, Delete, File, Info, Play, Plus,
            Settings, TriangleAlert, Check, Close, Minus, Loader,
        ] {
            let p = i.path();
            assert!(HidcastAssets.load(&p).unwrap().is_some(), "{p}");
        }
        assert!(HidcastAssets.load(ICON_IDENTIFY).unwrap().is_some());
        assert!(HidcastAssets.load(ICON_USB).unwrap().is_some());
        assert!(HidcastAssets.load(ICON_BLUETOOTH).unwrap().is_some());
        assert!(HidcastAssets.load(ICON_HELP).unwrap().is_some());
    }
}
