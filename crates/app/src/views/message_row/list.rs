//! The list layout (Settings > Appearance > Message layout): every message on the left under its
//! sender's avatar and a "Name  time  Edited" header, no bubble, as in the Teams desktop client.
//! A series from one sender shows the avatar and header once and stacks the later bodies below.

use super::*;
use crate::render::render_blocks;

const LIST_AVATAR_SIZE: f32 = 32.;
const LIST_AVATAR_GAP: f32 = 12.;
const HEADER_NAME_SIZE: f32 = 13.;
const HEADER_META_SIZE: f32 = 12.;
const HEADER_LINE_HEIGHT: f32 = 18.;
const GUTTER_TIME_SIZE: f32 = 10.;
/// The hover tint reaches this far past the avatar and the text on both sides.
const HOVER_BLEED: f32 = 8.;
const HOVER_RADIUS: f32 = 6.;
const ROW_PADDING_Y: f32 = 4.;
const COMPACT_ROW_PADDING_Y: f32 = 2.;
const MARKED_PADDING_X: f32 = 8.;
const MARKED_PADDING_Y: f32 = 4.;
const MARKED_RADIUS: f32 = 6.;
const LIST_SERIES_START_GAP: f32 = 12.;
const COMPACT_LIST_SERIES_START_GAP: f32 = 6.;

pub(super) fn list_row_spacing(has_previous: bool, compact: bool) -> f32 {
    match (has_previous, compact) {
        (true, _) => 0.,
        (false, false) => LIST_SERIES_START_GAP,
        (false, true) => COMPACT_LIST_SERIES_START_GAP,
    }
}

fn group_name(index: usize) -> SharedString {
    SharedString::from(format!("list-row-{index}"))
}

pub(super) fn list_row(
    row: &MessageRow,
    index: usize,
    directory: &Directory,
    bot: Option<&BotIdentity>,
    delivery: DeliveryActions,
    mut extras: BubbleExtras,
    cx: &App,
) -> Stateful<Div> {
    let translation = extras.translation.take();
    let agent_run = extras.agent_run.take();
    let reaction_proposal = extras.reaction_proposal.take();
    let menu = extras.menu.take();
    let scheduled_menu = extras.scheduled_menu.take();
    let first = !row.series.has_prev;
    let author = bot.map_or_else(|| row.author.clone(), |bot| bot.name.clone());
    let profile_user = row.sender_id.as_deref().filter(|_| bot.is_none());
    let group = group_name(index);

    let mut column = v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(if extras.compact { 2. } else { 4. }))
        .items_start();
    if first {
        column = column.child(header(row, index, &author, profile_user, extras.saved));
    } else if row.edited || extras.saved || matches!(row.delivery, Delivery::Scheduled(_)) {
        column = column.child(continuation_meta(row, extras.saved));
    }
    column = column.child(content(row, index, directory, &extras, cx));
    column = column.children(agent_chip(agent_run));
    column = column.children(reaction_proposal.map(|pill| reaction_pill(pill, &row.key)));
    column = column.children(translation_line(row, index, translation.as_ref()));
    if let Some(note) = delivery_note(row, delivery, index) {
        column = column.child(note);
    }

    let padding_y = if extras.compact {
        COMPACT_ROW_PADDING_Y
    } else {
        ROW_PADDING_Y
    };
    let mut element = h_flex()
        .id(ElementId::Name(format!("bubble-{index}").into()))
        .group(group.clone())
        .when_some(extras.hover.clone(), |element, hover| {
            element.on_hover(move |is_hovered, _, cx| hover(*is_hovered, cx))
        })
        .when_some(BUBBLE_TAGS.get(index).copied(), |element, tag| {
            element.debug_selector(|| tag.into())
        })
        .relative()
        .w_full()
        .mx(px(-HOVER_BLEED))
        .px(px(HOVER_BLEED))
        .py(px(padding_y))
        .gap(px(LIST_AVATAR_GAP))
        .items_start()
        .rounded(px(HOVER_RADIUS))
        .hover(|row| row.bg(theme::row_hover()))
        .when(extras.highlighted, |element| {
            element.child(jump_highlight(
                index,
                Corners {
                    top_left: HOVER_RADIUS,
                    top_right: HOVER_RADIUS,
                    bottom_right: HOVER_RADIUS,
                    bottom_left: HOVER_RADIUS,
                },
            ))
        })
        .child(lead(row, index, directory, bot, profile_user, first, group))
        .child(column)
        .children(
            (row.own && extras.latest_own)
                .then(|| delivery_mark(row, index))
                .flatten(),
        );
    if let Some(menu) = menu {
        element = element.child(placed_toolbar(
            message_toolbar(menu, cx),
            extras.timeline.clone(),
            TOOLBAR_RIGHT_INSET,
        ));
    }
    if let Some(menu) = scheduled_menu {
        element = element.child(placed_toolbar(
            scheduled_toolbar(menu),
            extras.timeline.clone(),
            TOOLBAR_RIGHT_INSET,
        ));
    }
    element
}

/// The avatar on the first message of a series; later messages show their time there on hover.
fn lead(
    row: &MessageRow,
    index: usize,
    directory: &Directory,
    bot: Option<&BotIdentity>,
    profile_user: Option<&str>,
    first: bool,
    group: SharedString,
) -> Stateful<Div> {
    let holder = opens_profile(
        div().id(ElementId::Name(format!("author-avatar-{index}").into())),
        profile_user.filter(|_| first),
    )
    .w(px(LIST_AVATAR_SIZE))
    .flex_none();
    if !first {
        return holder.child(
            div()
                .w_full()
                .pt(px(3.))
                .text_size(px(GUTTER_TIME_SIZE))
                .line_height(px(14.))
                .text_color(theme::text_muted())
                .opacity(0.)
                .group_hover(group, |time| time.opacity(1.))
                .child(row.time.clone()),
        );
    }
    let avatar = if let Some(bot) = bot {
        bot_avatar(bot, LIST_AVATAR_SIZE)
    } else {
        let avatar = person_avatar(
            directory,
            row.sender_id.as_deref(),
            &row.author,
            LIST_AVATAR_SIZE,
        );
        match row.sender_id.as_deref() {
            Some(sender_id) => with_presence(
                avatar,
                directory.presence_of(sender_id),
                LIST_AVATAR_SIZE,
                theme::surface(),
            )
            .into_any_element(),
            None => avatar,
        }
    };
    holder.child(avatar)
}

/// "Name  time  Edited", with the saved mark and the scheduled clock after them.
fn header(
    row: &MessageRow,
    index: usize,
    author: &str,
    profile_user: Option<&str>,
    saved: bool,
) -> Div {
    h_flex()
        .when_some(BUBBLE_META_TAGS.get(index).copied(), |meta, tag| {
            meta.debug_selector(|| tag.into())
        })
        .gap(px(8.))
        .items_center()
        .line_height(px(HEADER_LINE_HEIGHT))
        .child(
            opens_profile(
                div().id(ElementId::Name(format!("author-{index}").into())),
                profile_user,
            )
            .text_size(px(HEADER_NAME_SIZE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(author.to_owned()),
        )
        .child(
            div()
                .text_size(px(HEADER_META_SIZE))
                .text_color(theme::text_muted())
                .child(row.time.clone()),
        )
        .children(meta_marks(row, saved))
}

/// A later message of a series has no header, so its "Edited" and marks go on a line above the body.
fn continuation_meta(row: &MessageRow, saved: bool) -> Div {
    h_flex()
        .gap(px(6.))
        .items_center()
        .line_height(px(14.))
        .children(meta_marks(row, saved))
}

fn meta_marks(row: &MessageRow, saved: bool) -> Vec<AnyElement> {
    let mut marks = Vec::new();
    if row.edited {
        marks.push(
            div()
                .text_size(px(HEADER_META_SIZE))
                .text_color(theme::text_muted())
                .child(tr("message_row.edited"))
                .into_any_element(),
        );
    }
    if matches!(row.delivery, Delivery::Scheduled(_)) {
        marks.push(
            symbol("schedule", HEADER_META_SIZE + 2., theme::text_muted()).into_any_element(),
        );
    }
    if saved {
        marks.push(
            icon(IconName::Bookmark, SAVED_MARK_SIZE, theme::accent_text()).into_any_element(),
        );
    }
    marks
}

/// Sending clock and sent/read ticks of an own message, at the row's right edge as in Teams.
fn delivery_mark(row: &MessageRow, index: usize) -> Option<AnyElement> {
    let tint = theme::text_muted();
    let mark = match row.delivery {
        Delivery::Sending => symbol("schedule", META_CHECK_SIZE, tint).into_any_element(),
        Delivery::Delivered => match row.receipt {
            Receipt::Hidden => return None,
            Receipt::Sent => symbol("done", META_CHECK_SIZE, tint).into_any_element(),
            Receipt::Read => {
                symbol("done_all", META_CHECK_SIZE, theme::own_read()).into_any_element()
            }
            Receipt::ReadLive => receipt_fade_in(
                &row.key,
                div().child(symbol("done_all", META_CHECK_SIZE, theme::own_read())),
            )
            .into_any_element(),
        },
        _ => return None,
    };
    let holder = div()
        .id(ElementId::Name(format!("{}-receipt", row.key).into()))
        .debug_selector(|| format!("list-receipt/{index}"))
        .flex_none()
        .self_end()
        .child(mark);
    Some(match row.receipt_label.clone() {
        Some(label) => holder
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
            })
            .into_any_element(),
        None => holder.into_any_element(),
    })
}

/// The message itself: text or big emoji, attachments, cards and reactions. A failed send or a
/// scheduled message keeps the red or accent outline it has in the bubble layout.
fn content(
    row: &MessageRow,
    index: usize,
    directory: &Directory,
    extras: &BubbleExtras,
    cx: &App,
) -> Div {
    let body = v_flex()
        .w_full()
        .gap(px(6.))
        .text_size(px(theme::native_or(13., BODY_SIZE)))
        .line_height(relative(1.45))
        .text_color(theme::text());
    if row.deleted {
        return body.child(deleted_tombstone(index, extras.undo_delete.clone()));
    }
    let jumbo = row.jumbo.as_deref().filter(|_| {
        !row.deleted && matches!(row.delivery, Delivery::Delivered | Delivery::Sending)
    });
    let failed = matches!(row.delivery, Delivery::Failed(_));
    let scheduled = matches!(row.delivery, Delivery::Scheduled(_));
    let mut message = v_flex().max_w_full().gap(px(6.));
    message = message.children(importance_header(row, extras.compact));
    if row.forwarded {
        message = message.child(forwarded_header());
    }
    if let Some(jumbo) = jumbo {
        message = message.child(jumbo_row(&row.key, jumbo, false, directory, cx));
    } else if has_text(row) {
        let quotes = leading_quotes(&row.blocks);
        message = message.children(
            (0..quotes).map(|quote| fitted_quote(&row.blocks[quote..=quote], index, quote, cx)),
        );
        message = message.children(message_body(
            &row.blocks[quotes..],
            &row.images,
            &row.local_images,
            &row.sent_previews,
            &format!("message-{index}"),
            false,
            directory,
            extras.open_image.as_ref(),
            cx,
        ));
    }
    message = message.children(attachments_view(
        &row.blocks,
        &row.images,
        &row.local_images,
        &row.sent_previews,
        &row.files,
        &format!("message-{index}"),
        directory,
        extras.files.as_ref(),
        extras.open_image.as_ref(),
    ));
    message = message.children(
        row.meeting_link
            .clone()
            .map(|url| meeting_join_chip(format!("message-{index}-join"), url)),
    );
    message = message.children(row.link_preview.as_ref().map(|preview| {
        link_preview_card(
            preview,
            format!("message-{index}-link"),
            directory,
            false,
            None,
        )
    }));
    message = message.children(cards_view(
        &row.adaptive_cards,
        &row.conversation_id,
        &row.key,
        extras
            .open_image
            .as_ref()
            .and_then(|actions| actions.share.clone()),
        cx,
    ));
    let message = if failed || scheduled {
        let outline =
            if failed || row.delivery == Delivery::Scheduled(ScheduledState::DeliveryFailed) {
                theme::red()
            } else {
                theme::accent()
            };
        message
            .px(px(MARKED_PADDING_X))
            .py(px(MARKED_PADDING_Y))
            .rounded(px(MARKED_RADIUS))
            .border_1()
            .border_color(outline)
    } else {
        message
    };
    let body = body.child(message);
    if row.reactions.is_empty() {
        return body;
    }
    body.child(reaction_pills(
        &row.reactions,
        index,
        false,
        directory,
        extras.react.clone(),
        extras.controls.as_ref(),
    ))
}

/// Quote-replies Teams puts above the reply text.
fn leading_quotes(blocks: &[Block]) -> usize {
    blocks
        .iter()
        .take_while(|block| matches!(block, Block::Reply { .. }))
        .count()
}

/// A quote-reply box only as wide as its text, up to the row, as in Teams. The shared renderer
/// stretches it to its container, so it sits in a row that sizes it to its content.
fn fitted_quote(quote: &[Block], index: usize, position: usize, cx: &App) -> Div {
    h_flex().w_full().child(
        div()
            .debug_selector(|| format!("list-quote/{index}/{position}"))
            .min_w_0()
            .max_w_full()
            .child(render_blocks(
                quote,
                &format!("message-{index}-quote-{position}"),
                false,
                cx,
            )),
    )
}

pub(super) fn render_list_skeleton_row(skeleton: &Skeleton, index: usize) -> AnyElement {
    let bar = |width: Length, height: f32| {
        div()
            .w(width)
            .h(px(height))
            .rounded(px(4.))
            .bg(theme::bubble_other())
    };
    let mut column = v_flex()
        .flex_1()
        .gap(px(6.))
        .child(bar(px(140.).into(), 12.));
    for line in 0..skeleton.lines.max(1) {
        let ratio = if line + 1 == skeleton.lines.max(1) {
            skeleton.width_ratio
        } else {
            0.9
        };
        column = column.child(bar(relative(ratio).into(), 14.));
    }
    let line = h_flex()
        .w_full()
        .gap(px(LIST_AVATAR_GAP))
        .items_start()
        .child(
            div()
                .size(px(LIST_AVATAR_SIZE))
                .flex_none()
                .rounded_full()
                .bg(theme::bubble_other()),
        )
        .child(column);
    div()
        .id(ElementId::Name(format!("row-{index}").into()))
        .w_full()
        .px(px(ROW_PADDING))
        .pt(px(LIST_SERIES_START_GAP))
        .child(pulse("skeleton", line))
        .into_any_element()
}
