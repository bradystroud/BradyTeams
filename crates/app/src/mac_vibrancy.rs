//! The translucent sidebar material behind a window, as in Mail, Notes and Messages.
//!
//! GPUI's `WindowBackgroundAppearance::Blurred` adds an `NSVisualEffectView` too, but it
//! picks the colorless Selection material and strips the desktop tint, so the sidebar
//! would read as plain frosted glass. This view uses the Sidebar material with
//! behind-window blending. The window is made transparent and the app paints only the
//! content area opaque, so the material shows where the sidebar leaves the window clear.

use gpui_kit::Window;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSRect;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// `NSVisualEffectMaterialSidebar`.
const MATERIAL_SIDEBAR: isize = 7;
/// `NSVisualEffectBlendingModeBehindWindow`.
const BLENDING_BEHIND_WINDOW: isize = 0;
/// `NSVisualEffectStateFollowsWindowActiveState`: flat gray while the window is inactive.
const STATE_FOLLOWS_WINDOW: isize = 0;
/// `NSViewWidthSizable | NSViewHeightSizable`.
const FILL_SUPERVIEW: usize = 2 | 16;
/// `NSWindowBelow`.
const BELOW: isize = -1;

/// An effect view in a window's content view. Dropping it takes it out again.
pub struct Vibrancy {
    view: Retained<AnyObject>,
}

impl Vibrancy {
    /// Puts the Sidebar material under GPUI's view in `window`.
    pub fn install(window: &Window) -> Option<Vibrancy> {
        let gpui_view = match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::AppKit(handle) => handle.ns_view.as_ptr().cast::<AnyObject>(),
            _ => return None,
        };
        // SAFETY: `gpui_view` is the live GPUIView of this window (GPUI owns it for the
        // window's lifetime) and this runs on the main thread inside a GPUI update. The
        // messages are AppKit API with the types the headers declare.
        unsafe {
            let content: *mut AnyObject = msg_send![gpui_view, superview];
            if content.is_null() {
                return None;
            }
            let bounds: NSRect = msg_send![content, bounds];
            let view: Allocated<AnyObject> = msg_send![class!(NSVisualEffectView), alloc];
            let view: Option<Retained<AnyObject>> = msg_send![view, initWithFrame: bounds];
            let view = view?;
            let _: () = msg_send![&*view, setMaterial: MATERIAL_SIDEBAR];
            let _: () = msg_send![&*view, setBlendingMode: BLENDING_BEHIND_WINDOW];
            let _: () = msg_send![&*view, setState: STATE_FOLLOWS_WINDOW];
            let _: () = msg_send![&*view, setAutoresizingMask: FILL_SUPERVIEW];
            let _: () = msg_send![
                content,
                addSubview: &*view,
                positioned: BELOW,
                relativeTo: gpui_view
            ];
            Some(Vibrancy { view })
        }
    }
}

impl Drop for Vibrancy {
    fn drop(&mut self) {
        // SAFETY: the effect view is alive (retained here); taking it out of a window that
        // is already gone does nothing.
        unsafe {
            let _: () = msg_send![&*self.view, removeFromSuperview];
        }
    }
}
