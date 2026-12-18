use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use app_base::tenant_profiles::Scoped;

use super::profiles::{appearance_org_only, with_org_only};
use super::rows::{Choice, ROW_INSET, caption, control_row, radio, select_with_width, titled};
use crate::active_appearance;
use crate::active_locale;
use crate::app_state::AppState;
use crate::appearance::{self, ThemeChoice};
use crate::i18n::{tr, tr_with};
use crate::message_layout::{self, MessageLayout};
use crate::theme::{self, Palette};
use app_base::ui_locale::LocalePreference;

const TILE_WIDTH: f32 = 168.;
const TILE_PADDING: f32 = 8.;
const TILE_GAP: f32 = 12.;
const TILE_RADIUS: f32 = 12.;
const PREVIEW_HEIGHT: f32 = 96.;
const PREVIEW_RADIUS: f32 = TILE_RADIUS - TILE_PADDING;
const THEME_SELECT_WIDTH: f32 = 240.;
const LANGUAGE_SELECT_WIDTH: f32 = 240.;
const MESSAGE_LAYOUT_SELECT_WIDTH: f32 = 240.;

fn language_label(pref: LocalePreference) -> String {
    match pref {
        LocalePreference::Auto => tr("settings.appearance.language.follow_system"),
        LocalePreference::Fixed(code) => app_base::ui_locale::native_name(code),
    }
}

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let current = active_appearance::current(cx);
    let locale_pref = active_locale::current_preference(cx);
    let mut preferences = vec![LocalePreference::Auto];
    preferences.extend(
        app_base::ui_locale::available_locales()
            .iter()
            .copied()
            .map(LocalePreference::Fixed),
    );
    let language_choices = preferences
        .into_iter()
        .map(|pref| {
            let app = app.clone();
            Choice::new(language_label(pref), pref == locale_pref, move |cx| {
                let store = app.read(cx).store.clone();
                active_locale::set_preference(pref, &store, cx);
            })
        })
        .collect();
    let scheme_tiles = theme::SCHEMES.into_iter().map(|scheme| {
        let app = app.clone();
        tile(
            SharedString::from(format!("settings-color-scheme-{}", scheme.id)),
            scheme.name,
            scheme.id == current.color_scheme.id,
            scheme_preview(scheme.palette(theme::shade())),
        )
        .on_click(move |_, _, cx| {
            let store = app.read(cx).store.clone();
            active_appearance::set_color_scheme(scheme, &store, cx);
        })
    });
    let theme_choices = ThemeChoice::ALL
        .into_iter()
        .map(|choice| {
            let app = app.clone();
            Choice::new(choice.label(), choice == current.theme, move |cx| {
                let store = app.read(cx).store.clone();
                active_appearance::set_theme(choice, &store, cx);
            })
        })
        .collect();
    let layout = message_layout::current(cx);
    let layout_choices = MessageLayout::ALL
        .into_iter()
        .map(|choice| {
            let app = app.clone();
            Choice::new(choice.label(), choice == layout, move |cx| {
                let store = app.read(cx).store.clone();
                message_layout::set(choice, &store, cx);
            })
        })
        .collect();
    v_flex()
        .w_full()
        .child(caption(&tr("settings.caption.language")))
        .child(control_row(
            &tr("settings.appearance.language.title"),
            &tr("settings.appearance.language.detail"),
            select_with_width(
                "settings-language",
                language_label(locale_pref),
                LANGUAGE_SELECT_WIDTH,
                false,
                language_choices,
            ),
        ))
        .child(caption(tr("settings.caption.regional_format")))
        .children(super::regional::rows(app, cx))
        .child(caption(tr("settings.caption.theme")))
        .child(control_row(
            tr("settings.appearance.theme"),
            tr("settings.appearance.theme_detail"),
            with_org_only(
                select_with_width(
                    "settings-theme",
                    current.theme.label(),
                    THEME_SELECT_WIDTH,
                    false,
                    theme_choices,
                ),
                appearance_org_only("settings-theme-org-only", Scoped::Theme, cx),
            ),
        ))
        .children(
            appearance_org_only("settings-zoom-org-only", Scoped::Zoom, cx).map(|switch| {
                control_row(
                    tr("settings.profiles.zoom"),
                    tr_with(
                        "settings.profiles.zoom_detail",
                        &[(
                            "percent",
                            &appearance::zoom_percent(current.zoom).to_string(),
                        )],
                    ),
                    switch,
                )
            }),
        )
        .child(control_row(
            tr("settings.appearance.message_layout"),
            tr("settings.appearance.message_layout_detail"),
            select_with_width(
                "settings-message-layout",
                layout.label(),
                MESSAGE_LAYOUT_SELECT_WIDTH,
                false,
                layout_choices,
            ),
        ))
        .child(choice_group(
            tr("settings.appearance.color_scheme"),
            tr("settings.appearance.color_scheme_detail"),
            appearance_org_only("settings-color-scheme-org-only", Scoped::ColorScheme, cx),
            scheme_tiles,
        ))
}

fn choice_group(
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    org_only: Option<Stateful<Div>>,
    tiles: impl Iterator<Item = Stateful<Div>>,
) -> Div {
    v_flex()
        .w_full()
        .px(px(ROW_INSET))
        .py(px(12.))
        .gap(px(12.))
        .child(
            h_flex()
                .w_full()
                .gap(px(12.))
                .items_center()
                .child(titled(title, detail, theme::text_muted()))
                .children(org_only),
        )
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children(tiles),
        )
}

fn tile(id: SharedString, label: &'static str, selected: bool, preview: Div) -> Stateful<Div> {
    v_flex()
        .id(id)
        .w(px(TILE_WIDTH))
        .flex_none()
        .p(px(TILE_PADDING))
        .gap(px(TILE_PADDING))
        .rounded(px(TILE_RADIUS))
        .bg(theme::surface_raised())
        .cursor_pointer()
        .hover(|tile| tile.bg(theme::popup_hover()))
        .child(preview)
        .child(
            h_flex()
                .w_full()
                .px(px(TILE_PADDING / 2.))
                .pb(px(TILE_PADDING / 2.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(theme::text())
                        .child(label),
                )
                .child(radio(selected)),
        )
}

fn preview_frame(background: Hsla) -> Div {
    div()
        .w_full()
        .h(px(PREVIEW_HEIGHT))
        .rounded(px(PREVIEW_RADIUS))
        .overflow_hidden()
        .bg(background)
}

fn scheme_preview(palette: &Palette) -> Div {
    let fill = |hex: u32| theme::color(hex);
    let bubble = |hex: u32, width: f32| div().w(px(width)).h(px(12.)).rounded(px(6.)).bg(fill(hex));
    preview_frame(fill(palette.background)).child(
        h_flex()
            .size_full()
            .p(px(6.))
            .gap(px(6.))
            .child(
                v_flex()
                    .w(px(14.))
                    .h_full()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .size(px(10.))
                            .rounded(px(3.))
                            .bg(fill(palette.surface_raised)),
                    )
                    .child(div().size(px(10.)).rounded(px(3.)).bg(fill(palette.accent))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .p(px(8.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(fill(palette.surface))
                    .child(h_flex().child(bubble(palette.bubble_other, 64.)))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(bubble(palette.bubble_own, 52.)),
                    )
                    .child(h_flex().child(bubble(palette.bubble_other, 40.)))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(div().size(px(12.)).rounded_full().bg(fill(palette.accent))),
                    ),
            ),
    )
}
