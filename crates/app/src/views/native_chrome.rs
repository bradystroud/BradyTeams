//! The main window's macOS look in the Native scheme: a unified, transparent title bar with
//! the traffic lights set into a translucent sidebar, and an opaque content area whose top
//! is the toolbar (search and the account controls), as in Mail and Notes.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::title_bar::TITLE_BAR_HEIGHT;
use super::widgets::icon;
use crate::i18n::tr;
use crate::theme;

/// A unified toolbar window: the title bar and toolbar share one 52 pt strip.
pub const TOOLBAR_HEIGHT: f32 = 52.;
/// Traffic lights of a toolbar window sit 20 pt from the left edge.
const TRAFFIC_LIGHT_LEFT: f32 = 20.;
const TRAFFIC_LIGHT_SIZE: f32 = 14.;
/// Where the three traffic lights end, plus the gap AppKit keeps after them.
const TRAFFIC_LIGHTS_END: f32 = 92.;
const SEARCH_WIDTH: f32 = 260.;
const SEARCH_HEIGHT: f32 = 30.;

/// Whether the main window wears the macOS look: the Native scheme, on macOS.
pub fn active() -> bool {
    cfg!(target_os = "macos") && theme::is_native()
}

/// Where the traffic lights sit for the current look.
pub fn traffic_light_position() -> Point<Pixels> {
    let height = if active() {
        TOOLBAR_HEIGHT
    } else {
        TITLE_BAR_HEIGHT
    };
    let left = if active() { TRAFFIC_LIGHT_LEFT } else { 9. };
    point(px(left), px((height - TRAFFIC_LIGHT_SIZE) / 2.))
}

/// The window-level side of the look, applied when the scheme changes: transparency, the
/// sidebar material and the traffic lights' place. Also turns a strip into a drag region.
#[derive(Default)]
pub struct WindowChrome {
    applied: Option<bool>,
    /// Where the left button went down on a caption, until the pointer moves or comes up.
    press: Rc<Cell<Option<Point<Pixels>>>>,
    #[cfg(target_os = "macos")]
    vibrancy: Option<crate::mac_vibrancy::Vibrancy>,
}

impl WindowChrome {
    pub fn sync(&mut self, window: &mut Window) {
        let native = active();
        if self.applied == Some(native) {
            return;
        }
        self.applied = Some(native);
        #[cfg(target_os = "macos")]
        {
            window.set_traffic_light_position(traffic_light_position());
            if native {
                window.set_background_appearance(WindowBackgroundAppearance::Transparent);
                self.vibrancy = crate::mac_vibrancy::Vibrancy::install(window);
            } else {
                self.vibrancy = None;
                window.set_background_appearance(WindowBackgroundAppearance::Opaque);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = window;
    }

    /// Makes the empty parts of `strip` move the window, and a double click zoom or minimize
    /// it (System Settings decides), like a title bar. Controls inside keep their clicks:
    /// buttons prevent the default on mouse down, and a press only becomes a move once the
    /// pointer travels a few points.
    pub fn caption(&self, id: &'static str, strip: Div) -> Stateful<Div> {
        let (down, up, moved) = (self.press.clone(), self.press.clone(), self.press.clone());
        strip
            .id(id)
            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                if window.default_prevented() {
                    return;
                }
                if event.click_count == 2 {
                    down.set(None);
                    window.titlebar_double_click();
                } else {
                    down.set(Some(event.position));
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, _| up.set(None))
            .on_mouse_move(move |event, window, _| {
                let Some(start) = moved.get() else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    moved.set(None);
                    return;
                }
                let travelled = event.position - start;
                if f32::from(travelled.x).abs() + f32::from(travelled.y).abs() > 3. {
                    moved.set(None);
                    window.start_window_move();
                }
            })
    }
}

/// Left inset that keeps the toolbar clear of the traffic lights when the sidebar is too
/// narrow to hold them (only the rail is showing).
pub fn toolbar_inset(sidebar_width: f32) -> f32 {
    (TRAFFIC_LIGHTS_END - sidebar_width).max(0.)
}

/// The toolbar search field: a capsule like the search fields of Mail and Finder.
pub fn search_field(
    on_search: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    h_flex()
        .id("title-search")
        .debug_selector(|| "shell/title-bar/search".into())
        .flex_none()
        .w(px(SEARCH_WIDTH))
        .h(px(SEARCH_HEIGHT))
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .rounded_full()
        .bg(theme::quiet_fill())
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(theme::text_muted())
        .hover(|search| search.bg(theme::text().opacity(0.11)))
        .child(
            div()
                .flex_none()
                .child(icon(IconName::Search, 14., theme::text_muted())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(tr("shell.search_hint")),
        )
        .on_click(move |event, window, cx| on_search(event, window, cx))
}

/// A small label in the toolbar ("Demo", the account name).
pub fn toolbar_tag(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(7.))
        .h(px(20.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(color.opacity(0.13))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(label.into())
}
