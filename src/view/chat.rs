//! Authentic OpenCode Drop feed, floating find bar, and raised composer.

use crate::{ContextMenu, State, view};
use feral::board::Item;
use rune::{
    Anim, El, LocalTime, ScrollFade, ScrollSpec, Spring, SpringPair, TextStyle, Transition, Tx,
    col, el, icon, row, spacer, text,
};
use rune_kit::{
    ControlSize, FindBar, FindBarAppearance, IconButton, IconButtonVariant, Kit, ScrollBar,
    TextArea, TextAreaMetrics,
};
use rune_theme_opencode::icons;
use std::time::{SystemTime, UNIX_EPOCH};

const THREAD_PAD_X: f32 = 14.;
const BUBBLE_RADIUS: f32 = 10.;
const RUN_RADIUS: f32 = 4.;
const FOOTER_ROOM: f32 = 24.;
const RUN_GAP: f32 = FOOTER_ROOM;
const TURN_GAP: f32 = 28.;
const RUN_WINDOW_MS: u64 = 2 * 60_000;
/// Exact OpenCode prompt-footer button box (`session-view/src/working.rs`: `COPY`, `COPY_GLYPH`).
const ACTION_BUTTON: f32 = 20.;
const ACTION_GLYPH: f32 = 14.;
/// Exact OpenCode copied-tick spring (`session-view/src/copied.rs`: `GROW`, `FROM`).
const COPY_GROW_SECS: f32 = 0.15;
const COPY_GROW_FROM: f32 = 0.7;
/// Exact OpenCode footer timestamp typography (`session-view/src/timeline/parts.rs`: `META`).
const FOOTER_META: TextStyle = TextStyle::new(12.0, 440.0).lh(18.0).tracking(0.05);

/// Howard Hinnant's civil-from-date day index for comparing local calendar days.
fn civil_days(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Formats a message timestamp like OpenCode (`session-view/src/timeline/parts_ui.rs:354-387`):
/// `"Today, 6:03 AM"`, `"Yesterday, 6:03 AM"`, `"Nov 7, 6:03 AM"`, or `"Nov 7, 2025, 6:03 AM"`.
pub(crate) fn sent_label(created: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let sent = LocalTime::at(created as i64);
    let today = LocalTime::at(now_ms);
    let days = civil_days(today.year, today.month, today.day)
        - civil_days(sent.year, sent.month, sent.day);
    let (hour12, meridiem) = match sent.hour {
        0 => (12, "AM"),
        1..=11 => (sent.hour, "AM"),
        12 => (12, "PM"),
        _ => (sent.hour - 12, "PM"),
    };
    let clock = format!("{hour12}:{:02} {meridiem}", sent.minute);
    match days {
        0 => format!("Today, {clock}"),
        1 => format!("Yesterday, {clock}"),
        _ => {
            let month = MONTHS
                .get(sent.month.saturating_sub(1) as usize)
                .copied()
                .unwrap_or("Jan");
            if sent.year == today.year {
                format!("{month} {}, {clock}", sent.day)
            } else {
                format!("{month} {}, {}, {clock}", sent.day, sent.year)
            }
        }
    }
}

/// Exact OpenCode `user_action_button` (`session-view/src/timeline/parts.rs:63-77`,
/// `icon-button.css:29-33,103-117`): 20×20 ghost-muted button, 4pt corners, neutral hover/press.
fn user_action_button(k: &Kit, key: String, label: &'static str) -> El {
    let c = &k.c;
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .help_above()
        .size(ACTION_BUTTON, ACTION_BUTTON)
        .center()
        .radius(k.radius.sm)
        .focusable(true)
        .focus_ring(1.5, -1., c.border_focus)
        .hover(c.hover)
        .press(c.pressed)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
}

/// Exact OpenCode `copied::glyph` (`session-view/src/copied.rs:339-357`):
/// 14pt `icon_muted` copy glyph, swapping to monochrome 14pt `icon_muted` tick growing in on a
/// 0.15s spring from 0.7 scale.
pub(crate) fn copy_glyph(k: &Kit, copied: bool) -> El {
    if copied {
        let grow = Transition::asymmetric(
            Transition::scale(COPY_GROW_FROM)
                .combined(Transition::opacity())
                .allow_small_scale(),
            Transition::none(),
        )
        .springs(SpringPair::new(
            Spring::new(COPY_GROW_SECS, 0.0),
            Spring::NONE,
        ));
        icon(&icons::CHECK, ACTION_GLYPH)
            .key("tick")
            .color(k.c.icon_muted)
            .transition(grow)
            .a11y_hidden()
    } else {
        icon(&icons::OUTLINE_COPY, ACTION_GLYPH)
            .key("copy-glyph")
            .color(k.c.icon_muted)
            .transition(Transition::none())
            .a11y_hidden()
    }
}

pub(crate) fn image_dimensions(preview: &str) -> (f32, f32) {
    preview
        .split_once(" × ")
        .and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))
        .filter(|(w, h)| *w > 0. && *h > 0.)
        .unwrap_or((1., 1.))
}

fn same_run(earlier: &Item, later: &Item) -> bool {
    earlier.outgoing == later.outgoing
        && later.created.saturating_sub(earlier.created) <= RUN_WINDOW_MS
}

fn feed_search(s: &State, k: &Kit, width: f32) -> El {
    let searching = !s.feed.search.text.trim().is_empty();
    let total = if searching {
        s.feed.matches().count()
    } else {
        0
    };
    let active = (total > 0).then(|| s.feed.search_match.min(total - 1));
    let bar_w = (width - 24.).clamp(200., 252.);

    FindBar::new(&s.feed.search)
        .appearance(FindBarAppearance::Floating)
        .control_size(ControlSize::Small)
        .width(Some(bar_w))
        .placeholder("Search Drop")
        .label("Search Drop")
        .matches(active, total)
        .close_key("clear-search")
        .close_shortcut("escape")
        .on_edit(|s: &mut State| &mut s.feed.search)
        .on_change(|s: &mut State, tx: &mut Tx| {
            s.feed.confirm = None;
            s.feed.search_match = 0;
            tx.instant();
            tx.scroll_to_bottom_instant("feed-scroll");
        })
        .on_step(|s: &mut State, forward: bool, tx: &mut Tx| {
            if let Some(id) = s.feed.step_search(forward) {
                tx.scroll_into_view(format!("item-{id}"));
            }
        })
        .on_close(|s: &mut State, tx: &mut Tx| {
            s.dismiss_search(tx);
            tx.scroll_to_bottom_instant("feed-scroll");
        })
        .build(k)
        .fill(k.c.bg_base)
        .key("feed-search")
}

#[allow(clippy::too_many_arguments)]
fn bubble(
    s: &State,
    k: &Kit,
    item: &Item,
    width: f32,
    active_match: bool,
    same_above: bool,
    same_below: bool,
    top_gap: f32,
) -> El {
    let id = &item.id;
    let c = &k.c;
    let sent = item.outgoing;
    let fade = k.motion.control;
    let bg = if sent { c.layer_02 } else { c.layer_01 };
    let corners = if sent {
        [
            BUBBLE_RADIUS,
            if same_above {
                RUN_RADIUS
            } else {
                BUBBLE_RADIUS
            },
            if same_below {
                RUN_RADIUS
            } else {
                BUBBLE_RADIUS
            },
            BUBBLE_RADIUS,
        ]
    } else {
        [
            if same_above {
                RUN_RADIUS
            } else {
                BUBBLE_RADIUS
            },
            BUBBLE_RADIUS,
            BUBBLE_RADIUS,
            if same_below {
                RUN_RADIUS
            } else {
                BUBBLE_RADIUS
            },
        ]
    };

    let max = (width * 0.82)
        .min(570.5)
        .min((width - THREAD_PAD_X * 2. - 16.).max(136.));

    let hover_key = format!("msg-hover-{id}");
    let menu_id = id.clone();
    let mut card = col()
        .key("bubble")
        .max_w(max)
        .min_w(0.)
        .shrink()
        .corners(corners)
        .fill(bg)
        .hover_group_shared(hover_key.clone())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_secondary_press(move |s: &mut State, press, _| {
            view::message_context(s, menu_id.clone(), press);
        });
    if active_match {
        card = card.border(1., c.border_strong);
    } else if item.is_image || (!sent && !k.dark) {
        card = card.border(0.5, c.border_muted);
    }

    if item.is_image {
        let (w, h) = image_dimensions(&item.preview);
        let scale = (max.min(288.) / w).min(208. / h).min(1.);
        let img_w = (w * scale).max(28.);
        let img_h = (h * scale).max(28.);
        let preview_id = id.clone();
        let image = el()
            .key("photo")
            .role("button")
            .label("Preview image")
            .help("Preview image")
            .cursor(rune::Cursor::Pointer)
            .size(img_w, img_h)
            .corners(corners)
            .fill(c.layer_02);
        let image = if let Some(px) = s.feed.thumbnails.get(id) {
            image.pixels_fit(px, rune::SurfaceFit::Fit)
        } else {
            image
                .center()
                .child(icon(&icons::PHOTO, 20.).color(c.icon_muted))
        };
        card =
            card.child(image.on_press(move |s: &mut State, tx: &mut Tx| {
                s.preview_image(preview_id.clone(), tx)
            }));
    } else {
        let (value, more) = s.feed.text(item);
        let body = text(value)
            .font(TextStyle {
                weight: 440.,
                ..k.ty.body
            })
            .color(c.text_base)
            .wrap_anywhere()
            .selection_color(k.selection())
            .selectable(true);
        card = card.px(12.).py(8.).gap(6.).child(body);
        if let Some(label) = more {
            let expand = id.clone();
            card = card.child(
                text(label)
                    .key(format!("expand-{id}"))
                    .role("button")
                    .focusable(true)
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.instant();
                        s.feed.expand(expand.clone())
                    }),
            );
        }
    }

    // Authentic OpenCode `prompt_footer` (`session-view/src/timeline/parts_ui.rs:195-241` +
    // `parts.rs:63-96`): 20×20 ghost-muted 14pt `[Copy] [Delete]  [Today, 6:03 AM]` pinned into
    // the existing gap below the bubble, revealed instantly as one unit on hover with zero shift.
    let copied = s.feed.copied.as_ref() == Some(id);
    let confirming = s.feed.confirm.as_ref() == Some(id);
    let menu_open = matches!(
        s.actions.as_ref(),
        Some(ContextMenu::Message { id: mid, .. }) if mid == id
    );
    let open = copied || confirming || menu_open;

    let copy_id = id.clone();
    let trash_id = id.clone();

    let copy_btn = user_action_button(
        k,
        format!("copy-{id}"),
        if copied { "Copied" } else { "Copy" },
    )
    .on_press(move |s: &mut State| s.feed.copy(copy_id.clone()))
    .child(copy_glyph(k, copied));

    let delete_btn = user_action_button(k, format!("trash-{id}"), "Delete")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.feed.confirm = Some(trash_id.clone());
            tx.instant();
        })
        .child(
            icon(&icons::OUTLINE_TRASH, ACTION_GLYPH)
                .color(c.icon_muted)
                .a11y_hidden(),
        );

    let stamp = text(sent_label(item.created))
        .key("stamp")
        .font(FOOTER_META)
        .color(c.text_faint)
        .a11y_hidden()
        .ml(4.);

    let items = row()
        .key("prompt-footer-items")
        .h(ACTION_BUTTON)
        .gap(4.)
        .center_y()
        .child(copy_btn)
        .child(delete_btn)
        .child(stamp);
    let items = if open {
        items.opacity(1.).opacity_motion(Anim::INSTANT)
    } else {
        items
            .group_opacity(0., 1.)
            .group_motion(Anim::INSTANT, Anim::INSTANT)
    };

    let (pin_left, pin_right) = if sent {
        (None, Some(0.))
    } else {
        (Some(0.), None)
    };
    let footer = row()
        .key("prompt-footer")
        .pin(pin_left, None, pin_right, Some(-FOOTER_ROOM))
        .h(FOOTER_ROOM)
        .clip_y()
        .center_y()
        .hover_group_shared(hover_key)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .child(items);

    card = card.child(footer);

    let line = row().key("message").w_full();
    let line = if sent {
        line.child(spacer()).child(card)
    } else {
        line.child(card).child(spacer())
    };

    let slide_x = if sent { 4. } else { -4. };
    let mut entry = col()
        .key(format!("item-{id}"))
        .role("listitem")
        .transition(
            Transition::asymmetric(
                Transition::offset(slide_x, 4.).combined(Transition::opacity()),
                Transition::identity(),
            )
            .springs(SpringPair::new(fade, Spring::NONE)),
        )
        .w_full()
        .child(line);
    if top_gap > 0. {
        entry = entry.mt(top_gap);
    }
    entry
}

fn composer(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let ready = !s.feed.draft.text.trim().is_empty() && !s.feed.sending;

    let send = IconButton::new(&icons::ARROW_UP)
        .variant(IconButtonVariant::Submit)
        .control_size(ControlSize::Large)
        .label("Send")
        .help("Send")
        .disabled(!ready)
        .on_press(State::send_message)
        .build(k)
        .key("send");

    let mut area_kit = k.clone();
    area_kit.metrics.text_area = Some(TextAreaMetrics {
        style: TextStyle {
            weight: 440.,
            ..k.ty.body
        },
        padding: 0.,
    });

    let fill = if k.dark { c.layer_01 } else { c.bg_base };
    let field = TextArea::new(&s.feed.draft)
        .label("Drop")
        .placeholder("Drop…")
        .plain()
        .auto_grow(1, 5)
        .return_inserts_newline(false)
        .width(None)
        .autofocus()
        .scroll_bar(true)
        .scroll_fade(ScrollFade::strength(10.))
        .stick_bottom(true)
        .trailing(send)
        .on_edit(|s: &mut State| &mut s.feed.draft)
        .on_submit(State::send_message)
        .on_input_paste(State::paste_in_composer)
        .build(&area_kit)
        .center_y()
        .pl(12.)
        .pr(6.)
        .py(6.)
        .fill(fill)
        .radius(k.radius.xl)
        .key("composer")
        .on_mount(|s: &mut State, tx: &mut Tx| {
            if s.finding.is_none() {
                tx.focus("composer", false)
            }
        });

    col()
        .key("compose-bar")
        .px(12.)
        .pb(12.)
        .pt(6.)
        .child(k.elevate(field, &k.elevation.raised))
}

pub(crate) fn view(s: &State, k: &Kit, width: f32) -> El {
    let f = &s.feed;
    let searching = !f.search.text.trim().is_empty();
    let matches: Vec<&Item> = f.matches().collect();
    let active_match_idx =
        (searching && matches.len() > 1).then(|| f.search_match.min(matches.len() - 1));

    let mut thread = col()
        .key("feed-scroll")
        .grow(1.)
        .shrink()
        .min_h(0.)
        .scroll(ScrollSpec::stick_bottom())
        .scroll_fade(ScrollFade::strength(20.).with_end(ScrollFade::strength(0.)))
        .scroll_margin(16.);

    if matches.is_empty() {
        thread = thread.child(
            col()
                .key("empty")
                .grow(1.)
                .center()
                .gap(9.)
                .child(
                    icon(
                        if searching {
                            k.glyph.search
                        } else {
                            &icons::OUTLINE_SHARE
                        },
                        20.,
                    )
                    .color(k.c.icon_muted),
                )
                .child(
                    text(if searching {
                        "No drops found"
                    } else {
                        "Drop text, links, or images to your devices"
                    })
                    .font(k.ty.ui)
                    .color(k.c.text_muted),
                ),
        );
    } else {
        let top_pad = if s.finding.is_some() { 44. } else { 16. };
        let len = matches.len();
        thread = thread.child(
            col()
                .key("messages")
                .px(THREAD_PAD_X)
                .pt(top_pad)
                .pb(FOOTER_ROOM)
                .children((0..len).map(|idx| {
                    let item = matches[idx];
                    let same_above = idx > 0 && same_run(matches[idx - 1], item);
                    let same_below = idx + 1 < len && same_run(item, matches[idx + 1]);
                    let top_gap = if idx == 0 {
                        0.
                    } else if same_above {
                        RUN_GAP
                    } else {
                        TURN_GAP
                    };
                    bubble(
                        s,
                        k,
                        item,
                        width,
                        active_match_idx == Some(idx),
                        same_above,
                        same_below,
                        top_gap,
                    )
                })),
        );
    }

    let mut body = col()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .on_secondary_press(view::context)
        .child(
            thread
                .scroll_bar_styled(view::scroll_bar_style(k))
                .grow(1.)
                .shrink()
                .min_h(0.),
        );
    if s.finding.is_some() {
        body = body.child(
            feed_search(s, k, width)
                .pin(None, Some(10.), Some(12.), None)
                .raise(),
        );
    } else {
        body = body.child(composer(s, k));
    }
    body
}
