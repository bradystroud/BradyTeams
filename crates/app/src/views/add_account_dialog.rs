//! Asks for a short name and opens another Microsoft account in a window of its own (ADR 0030).
//! The name is the `--account` name: it names the account's folders and its window.
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{WindowExt as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const DIALOG_WIDTH: f32 = 380.;
const FIELD_GAP: f32 = 8.;
const TEXT_SIZE: f32 = 12.;

struct AddAccountForm {
    state: Entity<AppState>,
    name: Entity<InputState>,
    error: Option<String>,
    _subscription: Subscription,
}

impl AddAccountForm {
    fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("client"));
        let subscription = cx.subscribe_in(&name, window, Self::on_enter);
        AddAccountForm {
            state,
            name,
            error: None,
            _subscription: subscription,
        }
    }

    fn on_enter(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) && self.submit(cx) {
            window.close_dialog(cx);
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let name = self.name.read(cx).value().to_string();
        let opened = self
            .state
            .update(cx, |state, cx| state.open_account_in_new_window(&name, cx));
        self.error = opened.as_ref().err().cloned();
        cx.notify();
        opened.is_ok()
    }
}

fn small_text(text: String, color: Hsla) -> Div {
    div().text_size(px(TEXT_SIZE)).text_color(color).child(text)
}

impl Render for AddAccountForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(px(FIELD_GAP))
            .child(small_text(
                tr("status_menu.add_account_name"),
                theme::text_muted(),
            ))
            .child(Input::new(&self.name))
            .child(small_text(
                tr("status_menu.add_account_hint"),
                theme::text_soft(),
            ))
            .when_some(self.error.clone(), |form, error| {
                form.child(small_text(error, theme::red_soft()))
            })
    }
}

pub fn open(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| AddAccountForm::new(state, window, cx));
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let submit_form = form.clone();
        let footer = DialogFooter::new()
            .child(
                Button::new("add-account-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("add-account-open")
                    .primary()
                    .label(tr("status_menu.add_account_open"))
                    .on_click(move |_, window, cx| {
                        if submit_form.update(cx, |form, cx| form.submit(cx)) {
                            window.close_dialog(cx);
                        }
                    }),
            );
        dialog
            .title(tr("status_menu.add_account"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
    });
}
