//! Authentic Hex Settings view (adapted from Hex's `controls.rs` and `controls/keycaps.rs`).

use crate::{State, theme, view};
use rune::{El, Icon, LoginItemStatus, Shadow, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Switch, glyphs};
#[cfg(target_os = "macos")]
use rune_kit::{IconButton, IconButtonVariant};
use rune_theme_opencode::icons;

fn section_label(k: &Kit, title: &str) -> El {
    text(title)
        .pl(16.)
        .role("heading")
        .level(2)
        .font(k.ty.ui_medium)
        .color(k.c.text_muted)
}

fn card(k: &Kit, hair: f32, key: &str, rows: Vec<El>) -> El {
    let mut group = col()
        .key(key)
        .radius(k.radius.lg)
        .fill(k.c.surface_base)
        .border(hair, k.c.border_muted)
        .clip_rounded(k.radius.lg);
    for (index, item) in rows.into_iter().enumerate() {
        if index > 0 {
            group = group.child(
                el().key(format!("sep-{index}"))
                    .h(hair)
                    .fill(k.c.border_muted)
                    .a11y_hidden(),
            );
        }
        group = group.child(item);
    }
    group
}

fn setting_row(
    k: &Kit,
    key: impl Into<String>,
    glyph: &'static Icon,
    title: &str,
    description: &str,
    enabled: bool,
    trailing: Option<El>,
) -> El {
    let described = !description.is_empty();
    let icon_color = if enabled {
        k.c.icon_muted
    } else {
        k.c.icon_faint
    };
    let title_color = if enabled {
        k.c.text_base
    } else {
        k.c.text_muted
    };
    let desc_color = if enabled {
        k.c.text_muted
    } else {
        k.c.text_faint
    };

    let mut copy = col().key("copy").grow(1.).shrink().min_w(0.).gap(2.).child(
        text(title)
            .key("label")
            .font(k.ty.ui_medium)
            .color(title_color)
            .wrap()
            .a11y_hidden(),
    );
    if described {
        copy = copy.child(
            text(description)
                .key("description")
                .font(k.ty.text_xsmall)
                .color(desc_color)
                .wrap(),
        );
    }

    let lead = row()
        .key("lead")
        .grow(1.)
        .shrink()
        .min_w(0.)
        .gap(12.)
        .items_start()
        .child(
            icon(glyph, 15.)
                .key("icon")
                .mt((k.ty.ui_medium.line_px() - 15.) / 2.)
                .color(icon_color)
                .a11y_hidden(),
        )
        .child(copy);

    let mut item = row()
        .key(key.into())
        .label(title)
        .min_h(if described { 56. } else { 44. })
        .px(16.)
        .py(if described { 10. } else { 8. })
        .gap(16.)
        .center_y()
        .justify_between()
        .child(lead);
    if let Some(end) = trailing {
        item = item.child(end);
    }
    item
}

fn toggle_row(
    k: &Kit,
    (row_key, switch_key): (&'static str, &'static str),
    glyph: &'static Icon,
    title: &str,
    description: &str,
    on: bool,
    enabled: bool,
) -> El {
    let control = Switch::new(on)
        .web()
        .disabled(!enabled)
        .build(k)
        .key(switch_key)
        .focusable(false)
        .a11y_hidden();

    setting_row(
        k,
        row_key,
        glyph,
        title,
        description,
        enabled,
        Some(control),
    )
    .role("switch")
    .checked(on)
    .focusable(enabled)
    .disabled(!enabled)
    .focus_ring(1.5, -1.5, k.c.border_focus)
}

fn sync_status(k: &Kit, status: &str) -> El {
    let dot_color = match status {
        "Up to date" => k.c.success.icon,
        "Local only" => k.c.icon_muted,
        _ => k.c.warning.icon,
    };
    row()
        .key("sync-status")
        .center_y()
        .gap(6.)
        .shrink()
        .child(
            el().key("dot")
                .size(6., 6.)
                .radius(3.)
                .fill(dot_color)
                .a11y_hidden(),
        )
        .child(
            text(status)
                .font(k.ty.ui_compact)
                .color(k.c.text_muted)
                .shrink()
                .truncate(),
        )
}

fn tray_well(k: &Kit, recording: bool, px: f32) -> El {
    let c = &k.c;
    let (top, bottom, rim, well) = if k.dark {
        (
            c.bg_deep,
            c.bg_base.mix(c.layer_01, 0.7),
            k.light(0.07),
            0.6,
        )
    } else {
        (
            c.layer_04.mix(c.layer_03, 0.35),
            c.layer_03.mix(c.layer_02, 0.6),
            k.dark_a(0.08),
            0.14,
        )
    };
    let (fill_top, fill_bottom, border_w, border_color) = if recording {
        let tint = if k.dark { 0.14 } else { 0.08 };
        (
            top.mix(c.bg_accent, tint),
            bottom.mix(c.bg_accent, tint),
            1.,
            c.bg_accent.mix(c.border_strong, 0.25),
        )
    } else {
        (top, bottom, 0.5, rim)
    };

    row()
        .min_h(28.)
        .px(px)
        .py(3.)
        .gap(3.)
        .center_y()
        .shrink()
        .radius(7.5)
        .continuous_corners()
        .fill(fill_bottom)
        .gradient(fill_top, fill_bottom)
        .border(border_w, border_color)
        .box_shadow(Shadow {
            y: 1.,
            blur: 2.5,
            color: k.dark_a(well),
            inset: true,
            ..Default::default()
        })
}

fn keycap(k: &Kit, key: &str) -> El {
    let c = &k.c;
    let (cap_top, cap_bottom, face_fill, ink, contact, cast) = if k.dark {
        (
            c.layer_03.mix(c.layer_04, 0.35),
            c.bg_deep,
            c.bg_base.mix(c.layer_01, 0.6),
            c.text_base.mix(c.text_faint, 0.15),
            0.8,
            0.5,
        )
    } else {
        (
            c.white,
            c.layer_04.mix(c.text_faint, 0.22),
            c.white.mix(c.layer_01, 0.45),
            c.text_base.mix(c.text_muted, 0.15),
            0.2,
            0.12,
        )
    };
    let single = key.chars().count() == 1;
    let font = TextStyle {
        size: 11.,
        weight: 450.,
        line_height: 14.,
        tracking: 0.,
        features: "'tnum' 1",
        ..k.ty.small
    };
    let face = row()
        .min_w(21.)
        .h(20.)
        .px(if single { 5. } else { 6. })
        .center()
        .radius(4.)
        .continuous_corners()
        .fill(face_fill)
        .gradient(k.light(0.03), k.dark_a(0.02))
        .child(text(key).font(font).color(ink).a11y_hidden());

    col()
        .h(22.)
        .px(0.5)
        .pt(0.5)
        .pb(1.5)
        .radius(4.5)
        .continuous_corners()
        .fill(cap_bottom)
        .gradient(cap_top, cap_bottom)
        .shadow(0.5, 0.5, k.dark_a(contact))
        .box_shadow(Shadow {
            y: 1.5,
            blur: 3.,
            color: k.dark_a(cast),
            ..Default::default()
        })
        .child(face)
}

fn key_tray<S: AsRef<str>>(k: &Kit, keys: &[S]) -> El {
    tray_well(k, false, 3.).children(
        keys.iter()
            .enumerate()
            .map(|(i, key)| keycap(k, key.as_ref()).key(format!("cap-{i}"))),
    )
}

#[cfg(target_os = "macos")]
fn global_shortcut_rows(s: &State, k: &Kit) -> Vec<El> {
    [
        ("Open Notes", &icons::FILE_DOCUMENT),
        ("Open Drop", &icons::OUTLINE_SHARE),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (title, glyph))| {
        let shortcut = &s.shortcuts.keys[index];
        let recording = s.recording == Some(index);
        let description = if recording {
            "Press a shortcut with a modifier · Esc to cancel"
        } else if shortcut.is_some() && !s.isolated && !s.shortcuts.active(index) {
            "Unavailable. Choose another shortcut."
        } else {
            "System-wide shortcut"
        };

        let tray = if recording {
            tray_well(k, true, 10.).child(
                text("Press shortcut…")
                    .font(k.ty.text_xsmall_medium)
                    .color(k.c.text_base)
                    .a11y_hidden(),
            )
        } else if let Some(binding) = shortcut {
            let caps = binding.menu_keycaps();
            key_tray(k, &caps)
        } else {
            tray_well(k, false, 10.).child(
                text("Set shortcut")
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted)
                    .a11y_hidden(),
            )
        };

        let tray_label = if recording {
            format!("Cancel recording {title} shortcut")
        } else if shortcut.is_some() {
            format!("Change {title} shortcut")
        } else {
            format!("Set {title} shortcut")
        };
        let tray_help = if recording {
            "Esc to cancel"
        } else if shortcut.is_some() {
            "Click to change shortcut"
        } else {
            "Click to set shortcut"
        };

        let record_tray = tray
            .key(format!("shortcut-{index}"))
            .role("button")
            .label(tray_label)
            .help(tray_help)
            .focusable(true)
            .focus_ring(1.5, 1., k.c.border_focus)
            .hover(k.c.hover)
            .press(k.c.pressed)
            .on_press(move |s: &mut State, tx: &mut Tx| s.record(index, tx));

        let mut trailing = row()
            .key("controls")
            .center_y()
            .gap(8.)
            .shrink()
            .child(record_tray);

        if shortcut.is_some() {
            let clear = IconButton::new(&icons::CLOSE_SMALL)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Clear {title} shortcut"))
                .help("Clear shortcut")
                .on_press(move |s: &mut State, tx: &mut Tx| s.set_shortcut(index, None, tx))
                .build(k)
                .key(format!("disable-{index}"));
            trailing = trailing.child(clear);
        }

        setting_row(
            k,
            format!("global-shortcut-{index}"),
            glyph,
            title,
            description,
            true,
            Some(trailing),
        )
    })
    .collect()
}

#[cfg(target_os = "linux")]
fn global_shortcut_rows(_s: &State, k: &Kit) -> Vec<El> {
    [
        (
            "global-shortcut-0",
            &icons::FILE_DOCUMENT,
            "Open Notes",
            "System-wide via XDG Global Shortcuts or X11.",
            &["Ctrl", "Alt", ","][..],
        ),
        (
            "global-shortcut-1",
            &icons::OUTLINE_SHARE,
            "Open Drop",
            "Customize triggers in your desktop Shortcuts settings.",
            &["Ctrl", "Alt", "."][..],
        ),
    ]
    .into_iter()
    .map(|(key, glyph, title, desc, keys)| {
        setting_row(k, key, glyph, title, desc, true, Some(key_tray(k, keys)))
    })
    .collect()
}

pub(crate) fn view(s: &State, k: &Kit, hair: f32) -> El {
    let login_enabled = s.login.is_some_and(|v| v.is_enabled());
    let login_supported = s.login.is_some_and(|v| v.is_supported());
    let login_description = match s.login {
        Some(LoginItemStatus::RequiresApproval) => {
            "Approve Feral in System Settings › Login Items."
        }
        _ => "Start automatically when you sign in.",
    };

    let notifications_row = toggle_row(
        k,
        ("notifications", "switch"),
        &icons::NOTIFICATIONS,
        "Notifications",
        "System alerts for incoming drops.",
        !s.inbox.muted,
        true,
    )
    .on_press(State::notifications);

    let login_row = {
        let base = toggle_row(
            k,
            ("login", "login-switch"),
            &icons::MONITOR,
            "Open Feral at login",
            login_description,
            login_enabled,
            login_supported,
        );
        if login_supported {
            base.on_press(State::login)
        } else {
            base
        }
    };

    let general_rows = vec![notifications_row, login_row];

    let relay = s.sync.address.as_deref().unwrap_or("No relay paired");
    let sync_rows = vec![
        setting_row(
            k,
            "relay",
            &icons::SERVER,
            "Relay",
            relay,
            true,
            Some(sync_status(k, s.sync.status)),
        ),
        setting_row(
            k,
            "history",
            &glyphs::CLOCK,
            "History",
            "Keep the latest 30 drops. Deletions sync across devices.",
            true,
            None,
        ),
        setting_row(
            k,
            "private-notes",
            &icons::LOCK,
            "Private notes",
            "Your seven notes stay on this computer.",
            true,
            None,
        ),
    ];

    let settings_keys: &[&str] = if cfg!(target_os = "macos") {
        &["⌘", "⇧", ","]
    } else {
        &["Ctrl", "Shift", ","]
    };
    let shortcut_rows: Vec<El> = [
        (
            "Open Notes",
            &icons::FILE_DOCUMENT,
            &[theme::MOD_KEY, ","][..],
        ),
        (
            "Open Drop",
            &icons::OUTLINE_SHARE,
            &[theme::MOD_KEY, "."][..],
        ),
        (
            "Select note",
            &icons::BULLET_LIST,
            &[theme::MOD_KEY, "1–7"][..],
        ),
        ("Search", k.glyph.search, &[theme::MOD_KEY, "F"][..]),
        (
            "Switch note",
            &icons::ARROW_RIGHT,
            &[theme::MOD_KEY, "K"][..],
        ),
        ("Settings", &icons::SLIDERS, settings_keys),
        ("Hide", &glyphs::EYE_OFF, &["Esc"][..]),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (title, glyph, keys))| {
        setting_row(
            k,
            format!("key-{index}"),
            glyph,
            title,
            "",
            true,
            Some(key_tray(k, keys)),
        )
    })
    .collect();

    let footer = row()
        .key("settings-footer")
        .pl(4.)
        .pt(20.)
        .center_y()
        .child(
            text(concat!("Feral ", env!("CARGO_PKG_VERSION")))
                .font(k.ty.small)
                .color(k.c.text_faint),
        )
        .child(spacer())
        .child(
            Button::new("Quit Feral")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(|_: &mut State, tx: &mut Tx| tx.request_quit())
                .build(k)
                .key("quit"),
        );

    view::scroll(
        k,
        "settings-scroll",
        col()
            .key("settings-sections")
            .px(20.)
            .child(section_label(k, "General").mb(8.))
            .child(card(k, hair, "general", general_rows))
            .child(section_label(k, "Sync").mt(20.).mb(8.))
            .child(card(k, hair, "sharing", sync_rows))
            .child(section_label(k, "Global shortcuts").mt(20.).mb(8.))
            .child(card(
                k,
                hair,
                "global-shortcuts",
                global_shortcut_rows(s, k),
            ))
            .child(section_label(k, "Shortcuts").mt(20.).mb(8.))
            .child(card(k, hair, "keys", shortcut_rows))
            .child(footer),
        12.,
    )
}
