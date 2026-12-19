//! Authentic OpenCode / Hex design tokens and window defaults for Feral.

use rune::{Anim, Cx};
use rune_kit::{Kit, SwitchLook, TooltipAppearance, TooltipStyle};
use rune_theme_opencode as opencode;
use std::sync::OnceLock;

pub const MOD_KEY: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl"
};

/// Cached OpenCode / Hex `Kit` per appearance and Rune blend mode.
///
/// Preserves stock OpenCode surfaces, elevations, typography, and white-knob switches
/// faithfully, adding only Hex's light-mode off-track switch border and instant hover motion.
pub fn kit(dark: bool) -> &'static Kit {
    static KITS: [OnceLock<Kit>; 4] = [const { OnceLock::new() }; 4];
    let index = 2 * usize::from(rune::theme::blends_srgb()) + usize::from(dark);
    KITS[index].get_or_init(|| {
        let mut k = opencode::kit(dark).clone();
        // Hex controls.rs:285-291 — keep light-mode off/disabled switch tracks legible on light cards.
        if !dark {
            k.metrics.switch_look = Some(SwitchLook {
                track_border: 1.0,
                track_border_off: k.c.icon_muted,
                ..SwitchLook::kit(&k)
            });
        }
        // Hex & OpenCode Desktop hover feedback is immediate, never laggy fades.
        k.motion = k.motion.hover_motion(Anim::INSTANT, Anim::INSTANT);
        k
    })
}

/// Applies authentic OpenCode compact tooltip styling, timing, keycaps, and
/// pointer cursor defaults to the current view pass.
pub fn apply_window_defaults<S>(cx: &mut Cx<S>, k: &Kit) {
    cx.help_look(TooltipStyle::from_kit(k, TooltipAppearance::Compact).help_look());
    cx.press_cursor(rune::Cursor::Pointer);
    cx.caption_color(k.c.icon_base);
}
