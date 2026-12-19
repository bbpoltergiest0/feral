//! Native Rune shell using the authentic Hex / OpenCode surface hierarchy and chrome.

pub(crate) mod chat;
pub(crate) mod settings;

use crate::{ContextMenu, Page, State, editor, theme};
use rune::{
    Anim, Color, Cx, El, GridTrack, Orientation, ScrollSpec, TextStyle, Tx, col, el, icon, row,
    spacer, text,
};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant,
    Keybind, Kit, Menu, MenuItem, ScrollBar, ScrollBarStyle, TextInput, Toast, ToastRegion,
};
use rune_theme_opencode::icons;

pub(crate) fn scroll_bar_style(k: &Kit) -> ScrollBarStyle {
    ScrollBarStyle::scroll_view(k)
}

pub(crate) fn scroll(k: &Kit, key: &str, content: El, top: f32) -> El {
    col()
        .key(key)
        .grow(1.)
        .shrink()
        .min_h(0.)
        .scroll(ScrollSpec::default())
        .scroll_margin(top.max(24.))
        .child(col().pt(top).pb(24.).child(content))
        .scroll_bar_styled(scroll_bar_style(k))
        .grow(1.)
        .shrink()
        .min_h(0.)
}

pub(crate) fn context(s: &mut State, press: rune::PointerPress, _: &mut Tx) {
    s.actions = Some(ContextMenu::Toolbar(press));
}

pub(crate) fn message_context(s: &mut State, id: String, at: rune::PointerPress) {
    s.actions = Some(ContextMenu::Message { id, at });
}

fn toolbar_insets<S>(cx: &Cx<S>) -> (f32, f32, f32) {
    let insets = cx.chrome_insets();
    let leading = if insets.leading > 0. || insets.trailing > 0. {
        insets.leading
    } else {
        // On non-macOS headless runs, Rune reports macOS traffic-light clearance via
        // `titlebar_inset()` while leaving `chrome_insets` zeroed; on live Linux windows
        // `titlebar_inset()` is always 0.
        cx.titlebar_inset()
    };
    (leading, insets.trailing, insets.top)
}

fn edge_pads(width: f32, leading_inset: f32, trailing_inset: f32) -> (f32, f32) {
    let tight_asymmetric = width < 420. && (leading_inset > 90. || trailing_inset > 90.);
    let inset_gap = if tight_asymmetric { 4. } else { 8. };
    let left = if leading_inset > 0. {
        leading_inset + inset_gap
    } else if width < 420. && trailing_inset > 0. {
        8.
    } else {
        12.
    };
    let right = if trailing_inset > 0. {
        trailing_inset + inset_gap
    } else if width < 420. && leading_inset > 0. {
        8.
    } else {
        12.
    };
    (left, right)
}

fn nav_pill(base: El, k: &Kit, active: bool) -> El {
    let c = &k.c;
    if active {
        if k.dark {
            base.fill(c.layer_02)
        } else {
            base.fill(c.surface_base).border(0.5, c.border_muted)
        }
    } else {
        base.fill(Color::TRANSPARENT)
            .hover(c.hover)
            .press(c.pressed)
    }
}

fn note_slot(s: &State, k: &Kit, tab: usize, slot_w: f32, slot_h: f32, font_size: f32) -> El {
    let c = &k.c;
    let active = s.page == Page::Note && s.editor.active == tab && s.finding != Some(Page::Note);
    let on_drop = s.page == Page::Feed && s.finding != Some(Page::Note);
    let filled = !s.editor.is_empty(tab);
    let title = s.editor.title(tab);
    let digit = (tab + 1).to_string();

    let digit_style = TextStyle {
        size: font_size,
        weight: 530.0,
        line_height: font_size,
        features: "'tnum' 1",
        ..k.ty.small_medium
    };

    let label = if active {
        text(&digit)
            .font(digit_style)
            .color(c.text_base)
            .a11y_hidden()
    } else if filled {
        let rest = if on_drop {
            c.text_muted.alpha(0.65)
        } else {
            c.text_muted
        };
        text(&digit)
            .font(digit_style)
            .color(rest)
            .group_color(c.text_base)
            .a11y_hidden()
    } else {
        text(&digit)
            .font(digit_style)
            .color(c.text_faint.alpha(0.45))
            .group_color(c.text_muted)
            .a11y_hidden()
    };

    let populated = (!active && filled).then(|| {
        let dot_color = if on_drop {
            c.icon_muted.alpha(0.65)
        } else {
            c.icon_muted
        };
        row()
            .pin(Some(0.), None, Some(0.), Some(2.5))
            .center()
            .a11y_hidden()
            .child(
                el().key("populated")
                    .size(3., 3.)
                    .radius(1.5)
                    .fill(dot_color)
                    .group_fill(c.icon_base),
            )
    });

    let base = el()
        .key(format!("dot-{tab}"))
        .size(slot_w, slot_h)
        .role("tab")
        .checked(active)
        .label(&title)
        .help(&title)
        .help_keys([theme::MOD_KEY, digit.as_str()])
        .focusable(true)
        .focus_ring(1.5, -1., c.border_focus)
        .center()
        .radius(6.)
        .hover_group()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_scale(0.95)
        .on_press(move |s: &mut State, tx: &mut Tx| s.note(tab, tx))
        .child(label)
        .children(populated);

    nav_pill(base, k, active)
}

fn drop_button(s: &State, k: &Kit, height: f32, pad_x: f32, font_size: f32) -> El {
    let c = &k.c;
    let active = s.page == Page::Feed && s.finding != Some(Page::Note);

    let label_style = TextStyle {
        size: font_size,
        weight: 530.0,
        line_height: 18.0,
        ..k.ty.ui_medium
    };
    let label = if active {
        text("Drop")
            .font(label_style)
            .color(c.text_base)
            .a11y_hidden()
    } else {
        text("Drop")
            .font(label_style)
            .color(c.text_muted)
            .group_color(c.text_base)
            .a11y_hidden()
    };

    let base = row()
        .key("drop")
        .role("tab")
        .checked(active)
        .label("Drop")
        .help("Drop")
        .help_keys([theme::MOD_KEY, "."])
        .focusable(true)
        .focus_ring(1.5, -1., c.border_focus)
        .center_y()
        .h(height)
        .px(pad_x)
        .radius(6.)
        .hover_group()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_scale(0.97)
        .on_press(State::browse)
        .child(label);

    nav_pill(base, k, active)
}

fn settings_toolbar(k: &Kit, width: f32, leading_inset: f32, trailing_inset: f32) -> El {
    let c = &k.c;
    let (left_pad, right_pad) = edge_pads(width, leading_inset, trailing_inset);
    let back = row()
        .key("back")
        .role("button")
        .label("Back")
        .help("Back")
        .help_keys(["Esc"])
        .focusable(true)
        .focus_ring(1.5, 1., c.border_focus)
        .center_y()
        .gap(4.)
        .h(24.)
        .pl(6.)
        .pr(8.)
        .radius(k.radius.md)
        .hover_group()
        .hover(c.hover)
        .press(c.pressed)
        .on_press(State::toggle_settings)
        .child(
            icon(&icons::ARROW_LEFT, 14.)
                .color(c.icon_muted)
                .group_color(c.icon_base)
                .a11y_hidden(),
        )
        .child(
            text("Back")
                .font(k.ty.ui_medium)
                .color(c.text_muted)
                .group_color(c.text_base)
                .a11y_hidden(),
        );

    let leading = row()
        .key("toolbar-leading")
        .h_full()
        .center_y()
        .pl(left_pad)
        .child(back);

    let center = row().key("toolbar-center").h_full().center().child(
        text("Settings")
            .key("settings-title")
            .role("heading")
            .level(1)
            .font(k.ty.ui_medium)
            .color(c.text_base)
            .truncate(),
    );

    let trailing = row()
        .key("toolbar-trailing")
        .min_w(right_pad)
        .h_full()
        .justify_end()
        .center_y()
        .pr(right_pad);

    row()
        .key("toolbar")
        .role("toolbar")
        .on_secondary_press(context)
        .window_drag()
        .w_full()
        .h(40.)
        .grid_columns(&[GridTrack::fr(1.0), GridTrack::auto(), GridTrack::fr(1.0)])
        .gap(4.)
        .center_y()
        .child(leading)
        .child(center)
        .child(trailing)
}

fn toolbar(
    s: &State,
    k: &Kit,
    width: f32,
    hair: f32,
    leading_inset: f32,
    trailing_inset: f32,
) -> El {
    if s.page == Page::Settings {
        return settings_toolbar(k, width, leading_inset, trailing_inset);
    }

    let c = &k.c;
    let (left_pad, right_pad) = edge_pads(width, leading_inset, trailing_inset);
    let tight = width < 430.;
    let medium = width < 480.;
    let (slot_w, slot_h, slot_font, slot_gap, sep_mx, drop_px, drop_font, nav_est) = if tight {
        (20., 26., 12.5, 1., 4., 7., 12.5, 206.)
    } else if medium {
        (23., 27., 13., 2., 5., 9., 13., 242.)
    } else {
        (26., 28., 13.5, 3., 6., 11., 13.5, 272.)
    };
    let controls_on_left = trailing_inset > leading_inset;
    let action_pad = if controls_on_left {
        left_pad
    } else {
        right_pad
    };
    let action_room = (width - nav_est - 8.) * 0.5 - action_pad - 30.;

    let notes = row()
        .key("notes")
        .center_y()
        .gap(slot_gap)
        .children((0..7).map(|tab| note_slot(s, k, tab, slot_w, slot_h, slot_font)));

    let sep = el()
        .key("nav-sep")
        .w(hair.max(0.5))
        .h(14.)
        .mx(sep_mx)
        .fill(c.border_muted)
        .a11y_hidden();

    let nav = row()
        .key("nav")
        .role("tablist")
        .orientation(Orientation::Horizontal)
        .label("Workspace")
        .center_y()
        .child(notes)
        .child(sep)
        .child(drop_button(s, k, slot_h, drop_px, drop_font));

    let offline = s.sync.status.starts_with("Offline");
    let offline_el = offline.then(|| {
        if action_room >= 56. {
            Badge::new("Offline")
                .variant(BadgeVariant::Subtle)
                .build(k)
                .key("offline")
                .help(s.sync.status)
        } else {
            el().key("offline")
                .size(7., 7.)
                .radius(3.5)
                .fill(c.warning.fg)
                .help(s.sync.status)
        }
    });

    let settings_btn = IconButton::new(&icons::SLIDERS)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Regular)
        .label("Settings")
        .help("Settings")
        .on_press(State::toggle_settings)
        .build(k)
        .help_keys([theme::MOD_KEY, "⇧", ","])
        .key("settings-toggle");

    let (leading, trailing) = if controls_on_left {
        // Mirror macOS when OS window controls sit on the right (Linux/Windows): keep Settings
        // opposite the caption buttons so `1–7 | Drop` stays centered with generous clearance.
        let leading = row()
            .key("toolbar-leading")
            .h_full()
            .center_y()
            .pl(left_pad)
            .gap(6.)
            .child(settings_btn)
            .children(offline_el);
        let trailing = row()
            .key("toolbar-trailing")
            .min_w(right_pad)
            .h_full()
            .justify_end()
            .center_y()
            .pr(right_pad);
        (leading, trailing)
    } else {
        let leading = row()
            .key("toolbar-leading")
            .min_w(left_pad)
            .h_full()
            .center_y()
            .pl(left_pad);
        let trailing = row()
            .key("toolbar-trailing")
            .h_full()
            .justify_end()
            .center_y()
            .pr(right_pad)
            .gap(6.)
            .children(offline_el)
            .child(settings_btn);
        (leading, trailing)
    };

    let center = row().key("toolbar-center").h_full().center().child(nav);

    row()
        .key("toolbar")
        .role("toolbar")
        .on_secondary_press(context)
        .window_drag()
        .w_full()
        .h(40.)
        .grid_columns(&[GridTrack::fr(1.0), GridTrack::auto(), GridTrack::fr(1.0)])
        .gap(4.)
        .center_y()
        .child(leading)
        .child(center)
        .child(trailing)
}

/// Authentic OpenCode flat square keycaps (`opencode-ui/src/keycap.rs`):
/// 18×18 r4 (px 5 multi-char), translucent text tint, 11/530 tabular nums.
fn opencode_keycaps(k: &Kit, keys: &[&str]) -> El {
    let c = &k.c;
    let fill = c.text_base.alpha(if k.dark { 0.082 } else { 0.062 });
    let style = TextStyle {
        size: 11.0,
        weight: 530.0,
        line_height: 11.0,
        features: "'tnum' 1",
        ..k.ty.small_medium
    };
    row()
        .center_y()
        .gap(3.)
        .a11y_hidden()
        .children(keys.iter().map(|cap| {
            let wide = cap.chars().count() > 1;
            el().min_w(18.)
                .h(18.)
                .px(if wide { 5. } else { 4. })
                .center()
                .radius(k.radius.sm)
                .fill(fill)
                .child(text(*cap).font(style).color(c.text_muted))
        }))
}

fn note_search(s: &State, k: &Kit, hair: f32) -> El {
    let c = &k.c;
    let close = IconButton::new(&icons::CLOSE_SMALL)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Close search")
        .help("Close search")
        .on_press(State::dismiss_search)
        .build(k)
        .help_keys(["Esc"])
        .key("cancel-search");

    let search = el().px(8.).py(5.).child(
        TextInput::new(&s.search)
            .plain()
            .height(34.)
            .text_style(k.ty.ui)
            .trailing(close)
            .placeholder("Find a note")
            .width(None)
            .leading_icon(k.glyph.search)
            .on_edit(|s: &mut State| &mut s.search)
            .on_change(|s: &mut State, _| s.search_index = 0)
            .build(k)
            .key("note-search"),
    );

    let rule = el()
        .key("search-rule")
        .h(hair.max(0.5))
        .fill(c.border_muted)
        .a11y_hidden();

    let matches = s.matching_notes();
    let active_idx = if matches.is_empty() {
        0
    } else {
        s.search_index.min(matches.len() - 1)
    };

    let mut list = col().key("note-results").px(8.).gap(2.);
    if matches.is_empty() {
        list = list.child(
            text("No matching notes")
                .font(k.ty.ui)
                .color(c.text_muted)
                .px(10.)
                .pt(8.),
        );
    } else {
        for (idx, tab) in matches.into_iter().enumerate() {
            let selected = idx == active_idx;
            let digit = (tab + 1).to_string();
            let title = s.editor.title(tab);
            let mut item = row()
                .key(format!("result-{tab}"))
                .role("button")
                .label(&title)
                .focusable(true)
                .focus_ring(1.5, -1., c.border_focus)
                .h(34.)
                .px(10.)
                .gap(10.)
                .center_y()
                .radius(k.radius.md)
                .on_press(move |s: &mut State, tx: &mut Tx| s.note(tab, tx))
                .child(
                    text(&title)
                        .font(k.ty.ui)
                        .color(c.text_base)
                        .truncate()
                        .grow(1.)
                        .shrink()
                        .a11y_hidden(),
                )
                .child(opencode_keycaps(k, &[theme::MOD_KEY, digit.as_str()]));
            item = if selected {
                item.fill(c.layer_02)
            } else {
                item.fill(Color::TRANSPARENT)
                    .hover(c.hover)
                    .press(c.pressed)
            };
            list = list.child(item);
        }
    }

    col()
        .grow(1.)
        .min_h(0.)
        .child(search)
        .child(rule)
        .child(scroll(k, "search-results", list, 8.))
}

fn build_menu(s: &State, k: &Kit, layers: &mut Vec<El>) {
    let Some(target) = s.actions.as_ref() else {
        return;
    };
    match target {
        ContextMenu::Message { id, at } => {
            let item = s.feed.items.iter().find(|item| &item.id == id);
            let is_image = item.is_some_and(|item| item.is_image);
            let when = item.map(|item| chat::sent_label(item.created));
            let copy_id = id.clone();
            let delete_id = id.clone();
            let mut menu = Menu::new("message-actions")
                .open(true)
                .min_width(160.)
                .at(at.x, at.y)
                .backdrop_blur(12.);
            if let Some(when) = when {
                menu = menu.group_label(when).separator();
            }
            if is_image {
                let preview_id = id.clone();
                let open_id = id.clone();
                menu = menu
                    .item(
                        MenuItem::new("Preview")
                            .key("menu-preview")
                            .icon(&icons::OUTLINE_PHOTO)
                            .on_select_tx(move |s: &mut State, tx| {
                                s.actions = None;
                                s.preview_image(preview_id.clone(), tx);
                            }),
                    )
                    .item(
                        MenuItem::new("Open in viewer")
                            .key("menu-open")
                            .icon(&icons::SQUARE_ARROW_TOP_RIGHT)
                            .on_select_tx(move |s: &mut State, tx| {
                                s.actions = None;
                                s.open_image(open_id.clone(), tx);
                            }),
                    );
            }
            menu.item(
                MenuItem::new("Copy")
                    .key("menu-copy")
                    .icon(&icons::OUTLINE_COPY)
                    .on_select(move |s: &mut State| {
                        s.actions = None;
                        s.feed.copy(copy_id.clone());
                    }),
            )
            .separator()
            .item(
                MenuItem::new("Delete")
                    .key("menu-delete")
                    .icon(&icons::OUTLINE_TRASH)
                    .danger(true)
                    .on_select_tx(move |s: &mut State, tx| {
                        s.actions = None;
                        s.feed.confirm = Some(delete_id.clone());
                        tx.instant();
                    }),
            )
            .on_close(|s: &mut State| s.actions = None)
            .build_overlay(k, layers);
        }
        ContextMenu::Toolbar(anchor) => {
            let menu = Menu::new("actions")
                .open(true)
                .min_width(210.)
                .at(anchor.x, anchor.y)
                .keybind_shortcuts(true)
                .backdrop_blur(12.);

            let menu = if s.page == Page::Feed {
                menu.item(
                    MenuItem::new("Notes")
                        .icon(&icons::EDIT)
                        .shortcut_keybind(Keybind::new(&[theme::MOD_KEY, ","]))
                        .on_select_tx(|s: &mut State, tx| s.note(s.editor.active, tx)),
                )
                .item(
                    MenuItem::new("Search Drop")
                        .icon(k.glyph.search)
                        .shortcut_keybind(Keybind::new(&[theme::MOD_KEY, "F"]))
                        .on_select_tx(|s: &mut State, tx| s.find(Page::Feed, tx)),
                )
                .item(
                    MenuItem::new("Find a note")
                        .icon(&icons::FILE_DOCUMENT)
                        .shortcut_keybind(Keybind::new(&[theme::MOD_KEY, "K"]))
                        .on_select_tx(|s: &mut State, tx| s.find(Page::Note, tx)),
                )
            } else {
                menu.item(
                    MenuItem::new("Drop")
                        .icon(&icons::OUTLINE_SHARE)
                        .shortcut_keybind(Keybind::new(&[theme::MOD_KEY, "."]))
                        .on_select_tx(State::browse),
                )
                .item(
                    MenuItem::new("Find a note")
                        .icon(k.glyph.search)
                        .shortcut_keybind(Keybind::new(&[theme::MOD_KEY, "K"]))
                        .on_select_tx(|s: &mut State, tx| s.find(Page::Note, tx)),
                )
            };

            menu.separator()
                .item(
                    MenuItem::new("Settings…")
                        .key("menu-settings")
                        .icon(&icons::SLIDERS)
                        .shortcut_keybind(Keybind::new(&[theme::MOD_KEY, "⇧", ","]))
                        .on_select_tx(|s: &mut State, tx| s.switch(Page::Settings, tx)),
                )
                .item(
                    MenuItem::new(if s.tray.is_some() {
                        "Hide Feral"
                    } else {
                        "Close Feral"
                    })
                    .icon(&icons::CIRCLE_X)
                    .shortcut_keybind(Keybind::new(&["Esc"]))
                    .on_select_tx(State::hide),
                )
                .on_close(|s: &mut State| s.actions = None)
                .build_overlay(k, layers);
        }
    }
}

/// Authentic OpenCode `<Dialog fit>` delete confirmation modal (`session-menu/src/view.rs:59-102`,
/// `opencode-ui/src/widgets.rs:175-190`): 12pt `layer_01` card over scrim, ghost Cancel beside
/// quiet neutral-surface danger Delete (`c.layer_02` + red ink + danger wash on hover).
fn build_delete_dialog(s: &State, k: &Kit, width: f32, layers: &mut Vec<El>) {
    if s.page != Page::Feed || s.feed.confirm.is_none() {
        return;
    }
    let c = &k.c;
    let card_w = (width - 32.).clamp(240., 344.);
    let title_style = TextStyle {
        size: 14.0,
        weight: 530.0,
        line_height: 20.0,
        ..k.ty.body_medium
    };

    let cancel = Button::new("Cancel")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Large)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.feed.confirm = None;
            tx.instant();
        })
        .build(k)
        .px(11.)
        .radius(k.radius.md)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .key("cancel");

    let delete = Button::new("Delete")
        .variant(ButtonVariant::Danger)
        .control_size(ControlSize::Large)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.feed.delete();
            tx.instant();
        })
        .build(k)
        .px(11.)
        .radius(k.radius.md)
        .fill(c.layer_02)
        .hover(k.on(c.danger.bg, c.layer_01))
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .key("confirm");

    let card = col()
        .key("delete-question")
        .role("dialog")
        .label("Delete drop")
        .w(card_w)
        .radius(k.radius.xl + 2.)
        .fill(c.layer_01)
        .child(
            col()
                .key("delete-header")
                .w_full()
                .px(16.)
                .pt(16.)
                .gap(6.)
                .child(text("Delete drop").font(title_style).color(c.text_base))
                .child(
                    text("This removes it from all your devices.")
                        .font(k.ty.ui)
                        .color(c.text_muted)
                        .wrap()
                        .w_full(),
                ),
        )
        .child(
            row()
                .key("delete-footer")
                .w_full()
                .padding(16.)
                .gap(8.)
                .child(spacer())
                .child(cancel)
                .child(delete),
        );

    let scrim = el()
        .key("delete-scrim")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .fill(c.scrim)
        .on_press(|s: &mut State, tx: &mut Tx| {
            s.feed.confirm = None;
            tx.instant();
        });

    let modal = el()
        .key("delete-modal")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .center()
        .child(scrim)
        .child(k.elevate(card, &k.elevation.overlay));

    layers.push(modal);
}

fn build_lightbox(s: &State, k: &Kit, width: f32, height: f32, hair: f32, layers: &mut Vec<El>) {
    if s.page != Page::Feed {
        return;
    }
    let Some(preview) = s.feed.lightbox.as_ref() else {
        return;
    };
    let Some(item) = s
        .feed
        .items
        .iter()
        .find(|item| item.id == preview.id && item.is_image)
    else {
        return;
    };
    let c = &k.c;
    let id = preview.id.clone();
    let copied = s.feed.copied.as_deref() == Some(id.as_str());

    let (w, h) = chat::image_dimensions(&item.preview);
    let max_w = (width - 40.).max(160.);
    let max_h = (height - 104.).max(120.);
    let scale = (max_w / w).min(max_h / h).min(1.);
    let img_w = (w * scale).max(64.);
    let img_h = (h * scale).max(64.);

    let frame = el()
        .key("lightbox-image")
        .role("image")
        .label(format!("Image preview {}", item.preview))
        .size(img_w, img_h)
        .radius(k.radius.lg)
        .border(hair.max(0.5), k.light(0.14))
        .fill(c.layer_01)
        .on_press(|_: &mut State| {});
    let pixels = preview
        .pixels
        .as_ref()
        .or_else(|| s.feed.thumbnails.get(&preview.id));
    let frame = if let Some(px) = pixels {
        frame.pixels_fit(px, rune::SurfaceFit::Fit)
    } else {
        frame
            .center()
            .child(icon(&icons::OUTLINE_PHOTO, 28.).color(c.icon_muted))
    };

    let copy_id = id.clone();
    let open_id = id;
    let copy_btn = row()
        .key("lightbox-copy")
        .role("button")
        .label(if copied { "Copied" } else { "Copy" })
        .help(if copied { "Copied" } else { "Copy" })
        .help_keys([theme::MOD_KEY, "C"])
        .help_above()
        .size(24., 24.)
        .center()
        .radius(k.radius.sm)
        .focusable(true)
        .focus_ring(1.5, -1., c.border_focus)
        .hover(c.hover)
        .press(c.pressed)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(move |s: &mut State| s.feed.copy(copy_id.clone()))
        .child(chat::copy_glyph(k, copied));

    let open_btn = IconButton::new(&icons::SQUARE_ARROW_TOP_RIGHT)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Open in viewer")
        .help("Open in viewer")
        .on_press(move |s: &mut State, tx: &mut Tx| s.open_image(open_id.clone(), tx))
        .build(k)
        .help_above()
        .key("lightbox-open");

    let close_btn = IconButton::new(&icons::CLOSE_SMALL)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Close preview")
        .help("Close")
        .on_press(State::close_lightbox)
        .build(k)
        .help_above()
        .help_keys(["Esc"])
        .key("lightbox-close");

    let bar = row()
        .key("lightbox-bar")
        .h(32.)
        .pl(10.)
        .pr(4.)
        .gap(4.)
        .center_y()
        .radius(k.radius.lg)
        .fill(c.layer_01)
        .border(hair.max(0.5), c.border_muted)
        .on_press(|_: &mut State| {})
        .child(
            text(&item.preview)
                .key("lightbox-dims")
                .font(k.ty.small)
                .color(c.text_muted)
                .pr(4.),
        )
        .child(
            el().w(hair.max(0.5))
                .h(14.)
                .mr(2.)
                .fill(c.border_muted)
                .a11y_hidden(),
        )
        .child(copy_btn)
        .child(open_btn)
        .child(close_btn);

    let scrim_color = if k.dark {
        Color::BLACK.alpha(0.76)
    } else {
        Color::BLACK.alpha(0.62)
    };
    let scrim = el()
        .key("lightbox-scrim")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .fill(scrim_color)
        .on_press(State::close_lightbox);

    let stage = col()
        .key("lightbox-stage")
        .role("dialog")
        .label("Image preview")
        .center()
        .gap(12.)
        .child(k.elevate(frame, &k.elevation.overlay))
        .child(k.elevate(bar, &k.elevation.overlay));

    let modal = el()
        .key("lightbox-modal")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .center()
        .child(scrim)
        .child(stage);

    layers.push(modal);
}

fn build_toasts(s: &State, k: &Kit, width: f32, layers: &mut Vec<El>) {
    let entries = s.toasts.entries();
    if entries.is_empty() {
        return;
    }
    let toast_w = (width - 36.).clamp(200., 300.);
    let mut region = ToastRegion::new()
        .pin(None, None, Some(16.), Some(16.))
        .gap(8.);
    for entry in entries {
        let id = entry.id;
        // Intentionally omit the countdown progress bar for calm OpenCode toasts.
        let _ = entry.options.duration;
        let toast = Toast::new(format!("toast-{id}"), &entry.options.title)
            .width(toast_w)
            .wrap_title(true)
            .on_hover_change(State::toast_hover)
            .on_focus_within_change(State::toast_focus)
            .on_close(move |s: &mut State| s.dismiss_toast(id))
            .build(k);
        region = region.toast(toast);
    }
    layers.push(region.build(k));
}

pub fn root(s: &State, cx: &mut Cx<State>) -> El {
    let k = theme::kit(cx.system_dark());
    theme::apply_window_defaults(cx, k);
    let c = &k.c;
    let (width, height) = cx.window_size();
    let hair = 1. / cx.env().scale;
    let (leading_inset, trailing_inset, top_inset) = toolbar_insets(cx);

    let body = if s.finding == Some(Page::Note) {
        note_search(s, k, hair)
    } else {
        match s.page {
            Page::Feed => chat::view(s, k, width),
            Page::Note => editor::view(s, k),
            Page::Settings => settings::view(s, k, hair),
        }
    };

    let mut workspace = col()
        .key("workspace")
        .grow(1.)
        .shrink()
        .min_h(0.)
        .child(body);

    if s.page == Page::Note && s.finding.is_none() && s.editor.status() == "Saving…" {
        workspace = workspace.child(
            el().key("saving")
                .pin(None, None, Some(10.), Some(10.))
                .size(4., 4.)
                .radius(2.)
                .fill(c.text_muted),
        );
    }

    let shell = col()
        .key("feral")
        .w_full()
        .h_full()
        .pt(top_inset)
        .fill(c.bg_base)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .child(toolbar(s, k, width, hair, leading_inset, trailing_inset))
        .child(workspace);

    let mut layers = Vec::new();
    build_menu(s, k, &mut layers);
    build_lightbox(s, k, width, height, hair, &mut layers);
    build_delete_dialog(s, k, width, &mut layers);
    build_toasts(s, k, width, &mut layers);
    rune_kit::root(shell, layers)
}
