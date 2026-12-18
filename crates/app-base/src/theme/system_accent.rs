//! Reads the accent the user picked in System Settings > Appearance from AppKit.

use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;

use super::schemes::SystemAccent;

/// The accent for the light (Aqua) and dark (Dark Aqua) appearance. Both are read now,
/// whatever the window shows, so a later switch of the shade needs no second read.
pub fn read() -> Option<(SystemAccent, SystemAccent)> {
    Some((
        read_for("NSAppearanceNameAqua")?,
        read_for("NSAppearanceNameDarkAqua")?,
    ))
}

/// AppKit resolves dynamic colors against `NSAppearance.currentAppearance`, so the named
/// appearance is made current for the two reads and the previous one restored after.
fn read_for(name: &str) -> Option<SystemAccent> {
    let name = NSString::from_str(name);
    // SAFETY: plain AppKit class messages on the main thread (GPUI's app thread), with the
    // argument and return types the AppKit headers declare.
    unsafe {
        let appearance: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: &*name];
        if appearance.is_null() {
            return None;
        }
        let previous: *mut AnyObject = msg_send![class!(NSAppearance), currentAppearance];
        let _: () = msg_send![class!(NSAppearance), setCurrentAppearance: appearance];
        let accent = srgb(msg_send![class!(NSColor), controlAccentColor]);
        let selected = srgb(msg_send![class!(NSColor), selectedContentBackgroundColor]);
        let _: () = msg_send![class!(NSAppearance), setCurrentAppearance: previous];
        Some(SystemAccent {
            accent: accent?,
            selected: selected?,
        })
    }
}

/// # Safety
/// `color` is null or an `NSColor`.
unsafe fn srgb(color: *mut AnyObject) -> Option<u32> {
    if color.is_null() {
        return None;
    }
    // SAFETY: `color` is an NSColor (caller); the selectors are NSColor/NSColorSpace API.
    unsafe {
        let space: *mut AnyObject = msg_send![class!(NSColorSpace), sRGBColorSpace];
        let converted: *mut AnyObject = msg_send![color, colorUsingColorSpace: space];
        if converted.is_null() {
            return None;
        }
        let red: f64 = msg_send![converted, redComponent];
        let green: f64 = msg_send![converted, greenComponent];
        let blue: f64 = msg_send![converted, blueComponent];
        let byte = |value: f64| (value.clamp(0., 1.) * 255.).round() as u32;
        Some(byte(red) << 16 | byte(green) << 8 | byte(blue))
    }
}
