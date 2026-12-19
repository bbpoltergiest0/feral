use crate::{Page, State};
use rune::{
    App, AppHandle, LoginItemOptions, LoginItemStatus, Tray, TrayEvent, TrayIcon, TrayItem,
    TraySpec,
};
use std::sync::OnceLock;

pub const APP_ID: &str = "com.local.feral";

#[cfg(target_os = "linux")]
const LINUX_GLOBAL_DEFAULTS: [&str; 2] = ["ctrl+alt+comma", "ctrl+alt+period"];

const TRAY_PNG: &[u8] = include_bytes!("../assets/tray.png");

// Match the symbolic SVG's fallback when a panel uses the supplied pixels.
#[cfg(not(target_os = "macos"))]
const TRAY_FALLBACK_RGB: [u8; 3] = [0x84, 0x80, 0x7e];

/// Rune forwards subsequent launches to the running window, including KDE's activation token.
///
/// Registers the desktop application id unconditionally so isolated previews and non-tray runs
/// still report `com.local.feral` on Wayland (`app_id`) and X11 (`WM_CLASS`).
pub fn claim_instance(isolated: bool) -> bool {
    rune::set_app_id(APP_ID);
    isolated || rune::single_instance(APP_ID)
}

#[cfg(target_os = "linux")]
fn show_from_shortcut(s: &mut State, page: Page, tx: &mut rune::Tx) {
    match page {
        Page::Note => s.note(s.editor.active, tx),
        Page::Feed => s.browse(tx),
        Page::Settings => s.switch(page, tx),
    }
    if let Some(token) = tx.activation_token().map(str::to_owned) {
        s.handle.activate(token);
    } else {
        s.handle.open();
    }
}

pub fn configure(app: App<State>, isolated: bool, has_tray: bool) -> App<State> {
    // Integrate native OS window controls into Feral's 40pt top bar on both platforms:
    // AppKit traffic lights on macOS and Rune's desktop-layout CSD controls on Linux
    // (preserving interior resize edges, Wayland rounding, and toolbar dragging without
    // adding a second server-side titlebar).
    let mut app = app
        .app_id(APP_ID)
        .titlebar(rune::Titlebar::new(40.).own_frame(true));
    if has_tray {
        app = app.keep_running();
    }
    #[cfg(target_os = "macos")]
    {
        app = app.standard_menus();
    }
    #[cfg(target_os = "linux")]
    {
        if !isolated {
            app = app
                .global_shortcut_named(
                    LINUX_GLOBAL_DEFAULTS[0],
                    "open-notes",
                    "Open Feral Notes",
                    |s, tx| show_from_shortcut(s, Page::Note, tx),
                )
                .global_shortcut_named(
                    LINUX_GLOBAL_DEFAULTS[1],
                    "open-chat",
                    "Open Feral Drop",
                    |s, tx| show_from_shortcut(s, Page::Feed, tx),
                );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = isolated;
    app
}

pub fn menu(state: Option<&State>) -> Vec<TrayItem> {
    #[cfg(not(target_os = "macos"))]
    let _ = state;
    let item = |id: &str, name: &str, index: usize| {
        let entry = TrayItem::action(id, name);
        #[cfg(target_os = "macos")]
        let shortcut = match state {
            Some(s) if s.shortcuts.active(index) => s.shortcuts.keys[index].clone(),
            Some(_) => None,
            None => macos::DEFAULTS[index].parse().ok(),
        };
        #[cfg(target_os = "linux")]
        let shortcut = LINUX_GLOBAL_DEFAULTS[index].parse().ok();
        if let Some(key) = shortcut {
            entry.key_equivalent(key)
        } else {
            entry
        }
    };
    vec![
        item("note", "Open Notes", 0),
        item("messages", "Open Drop", 1),
        TrayItem::Separator,
        TrayItem::action("settings", "Settings…")
            .key_equivalent("mod+shift+comma".parse().expect("valid settings shortcut")),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit Feral")
            .key_equivalent("mod+q".parse().expect("valid quit shortcut")),
    ]
}

fn tray_spec() -> Result<TraySpec, rune::TrayError> {
    Ok(TraySpec::new(APP_ID, "Feral", tray_icon()?)
        .tooltip("Feral")
        .icon_name("com.local.feral.tray-symbolic")
        // macOS menu-bar icons open their menu on left-click; Linux tray icons activate the
        // window on left-click and open the menu on right-click (`ItemIsMenu = false`).
        .menu_on_primary_click(cfg!(target_os = "macos"))
        .menu(menu(None)))
}

pub fn tray(app: AppHandle<State>) -> Result<Tray, rune::TrayError> {
    Tray::new(tray_spec()?, move |event| match event {
        TrayEvent::Activate { token: Some(token) } => {
            #[cfg(target_os = "macos")]
            app.unhide_app();
            app.activate(token);
        }
        TrayEvent::Activate { token: None } => {
            #[cfg(target_os = "macos")]
            app.unhide_app();
            app.open();
        }
        TrayEvent::Menu(id) if id == "quit" => app.request_quit(),
        TrayEvent::Menu(id) => app.update(move |s, tx| match id.as_str() {
            "note" => s.show(Page::Note, tx),
            "messages" => s.show(Page::Feed, tx),
            "settings" => s.show(Page::Settings, tx),
            _ => {}
        }),
        _ => {}
    })
}

#[cfg(not(target_os = "macos"))]
fn halve_premultiplied(width: u32, height: u32, rgba: &[u8]) -> (u32, u32, Vec<u8>) {
    let dst_w = (width / 2).max(1);
    let dst_h = (height / 2).max(1);
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for y in 0..dst_h {
        for x in 0..dst_w {
            let mut sum_a = 0u32;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;
            for dy in 0..2 {
                let sy = (y * 2 + dy).min(height - 1);
                for dx in 0..2 {
                    let sx = (x * 2 + dx).min(width - 1);
                    let idx = ((sy * width + sx) * 4) as usize;
                    let a = u32::from(rgba[idx + 3]);
                    sum_a += a;
                    sum_r += u32::from(rgba[idx]) * a;
                    sum_g += u32::from(rgba[idx + 1]) * a;
                    sum_b += u32::from(rgba[idx + 2]) * a;
                }
            }
            let out_idx = ((y * dst_w + x) * 4) as usize;
            let out_a = ((sum_a + 2) / 4).min(255) as u8;
            let half = sum_a / 2;
            out[out_idx] = (sum_r + half).checked_div(sum_a).unwrap_or(0).min(255) as u8;
            out[out_idx + 1] = (sum_g + half).checked_div(sum_a).unwrap_or(0).min(255) as u8;
            out[out_idx + 2] = (sum_b + half).checked_div(sum_a).unwrap_or(0).min(255) as u8;
            out[out_idx + 3] = out_a;
        }
    }
    (dst_w, dst_h, out)
}

fn decode_tray_icon() -> Result<TrayIcon, rune::TrayError> {
    #[cfg(target_os = "macos")]
    {
        let icon_2x = TrayIcon::from_png(TRAY_PNG)?;
        let icon_1x = TrayIcon::from_png_resized(TRAY_PNG, 18)?;
        Ok(icon_1x
            .with_representation(icon_2x)
            .point_size(18., 18.)
            .template(true))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let decoded = image::load_from_memory_with_format(TRAY_PNG, image::ImageFormat::Png)
            .map_err(|e| rune::TrayError::Backend(format!("invalid tray icon PNG: {e}")))?
            .to_rgba8();
        let (w, h) = decoded.dimensions();
        let mut rgba = decoded.into_raw();
        for px in rgba.as_chunks_mut::<4>().0 {
            if px[3] > 0 && px[0] == 0 && px[1] == 0 && px[2] == 0 {
                px[..3].copy_from_slice(&TRAY_FALLBACK_RGB);
            }
        }
        let (w1, h1, rgba_1x) = halve_premultiplied(w, h, &rgba);
        Ok(TrayIcon::rgba(w1, h1, rgba_1x)
            .with_rgba(w, h, rgba)
            .point_size(18., 18.)
            .template(false))
    }
}

pub fn tray_icon() -> Result<TrayIcon, rune::TrayError> {
    static CACHE: OnceLock<Result<TrayIcon, rune::TrayError>> = OnceLock::new();
    CACHE.get_or_init(decode_tray_icon).clone()
}

fn login_options() -> LoginItemOptions {
    LoginItemOptions::new().app_id(APP_ID).display_name("Feral")
}

pub fn login_status() -> LoginItemStatus {
    rune::login_item::status_with(&login_options())
}

pub fn set_login(enabled: bool) -> Result<LoginItemStatus, String> {
    let status = rune::login_item::set_enabled_with(enabled, &login_options())
        .map_err(|error| error.to_string())?;
    #[cfg(target_os = "macos")]
    if enabled && status == LoginItemStatus::RequiresApproval {
        rune::login_item::open_settings().map_err(|error| error.to_string())?;
    }
    Ok(status)
}

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::ShortcutSettings;

#[cfg(test)]
mod tests {
    use super::*;

    fn item_id(item: &TrayItem) -> Option<&str> {
        match item {
            TrayItem::Action { id, .. } | TrayItem::Check { id, .. } => Some(id.as_str()),
            TrayItem::KeyEquivalent { item, .. } => item_id(item),
            _ => None,
        }
    }

    #[test]
    fn tray_menu_omits_paste_and_keeps_core_actions() {
        let items = menu(None);
        let ids: Vec<&str> = items.iter().filter_map(item_id).collect();
        assert_eq!(ids, ["note", "messages", "settings", "quit"]);
    }

    #[test]
    fn linux_tray_activates_on_primary_click_and_macos_opens_menu() {
        let spec = tray_spec().expect("tray spec");
        assert_eq!(spec.menu_on_primary_click, cfg!(target_os = "macos"));
    }

    #[test]
    fn tray_icon_is_cached() {
        let normal = tray_icon().expect("tray icon");
        let normal_again = tray_icon().expect("cached tray icon");
        assert_eq!(normal, normal_again);
    }

    #[test]
    fn tray_preserves_the_monochrome_mask_at_both_scales() {
        let icon = tray_icon().unwrap();
        assert_eq!(icon.template, cfg!(target_os = "macos"));
        assert_eq!(icon.bitmap_count(), 2);
        #[cfg(target_os = "macos")]
        let ink = [0, 0, 0];
        #[cfg(not(target_os = "macos"))]
        let ink = TRAY_FALLBACK_RGB;
        for (bitmap, size) in icon.bitmaps().zip([18, 36]) {
            assert_eq!((bitmap.width, bitmap.height), (size, size));
            let pixels = bitmap.rgba.as_chunks::<4>().0;
            assert!(pixels.iter().any(|pixel| pixel[3] == 255));
            assert!(pixels.iter().any(|pixel| pixel[3] == 0));
            assert!(
                pixels
                    .iter()
                    .all(|pixel| pixel[3] == 0 || pixel[..3] == ink)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_global_shortcut_defaults_are_valid() {
        for chord in LINUX_GLOBAL_DEFAULTS {
            let shortcut: rune::Shortcut = chord.parse().expect("valid Linux global shortcut");
            shortcut.require_modifier().expect("requires modifier");
        }
    }
}
