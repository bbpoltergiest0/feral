#[cfg(test)]
mod check;
mod clipboard;
mod editor;
mod feed;
mod inbox;
mod notes;
mod platform;
mod sync;
mod theme;
mod view;

use feral::board;
use rune::{
    App, AppHandle, AppSpec, CloseResponse, ColorScheme, Key, KeyEvent, QuitResponse, TextEdit, Tx,
    WakeKey, WindowGeometry,
};
use rune_kit::{ToastEffect, ToastEvent, ToastPage, ToastStack};
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

const DEFAULT_WINDOW_SIZE: (f32, f32) = (640., 520.);
const MIN_WINDOW_SIZE: (f32, f32) = (380., 302.);
const MAX_SAVED_WINDOW_SIZE: (f32, f32) = (3840., 2160.);
const WINDOW_SIZE_FILE: &str = "window-size";
const WINDOW_SIZE_DEBOUNCE_SECS: f64 = 0.4;
const WINDOW_SIZE_WAKE: WakeKey = WakeKey::new(0x7269_6674_2d77_737a);
const TOAST_SECS: f64 = 4.0;
const TOAST_WAKE: WakeKey = WakeKey::new(0x7269_6674_2d74_7374);

fn sanitize_window_size((w, h): (f32, f32)) -> Option<(f32, f32)> {
    if !w.is_finite() || !h.is_finite() || w <= 0. || h <= 0. {
        return None;
    }
    Some((
        w.round().clamp(MIN_WINDOW_SIZE.0, MAX_SAVED_WINDOW_SIZE.0),
        h.round().clamp(MIN_WINDOW_SIZE.1, MAX_SAVED_WINDOW_SIZE.1),
    ))
}

fn logical_window_size(physical_size: (u32, u32), scale_factor: f64) -> Option<(f32, f32)> {
    if physical_size.0 == 0
        || physical_size.1 == 0
        || !scale_factor.is_finite()
        || scale_factor <= 0.
    {
        return None;
    }
    sanitize_window_size((
        (f64::from(physical_size.0) / scale_factor) as f32,
        (f64::from(physical_size.1) / scale_factor) as f32,
    ))
}

fn parse_window_size(raw: &str) -> Option<(f32, f32)> {
    let mut parts = raw.split_whitespace();
    let w: f32 = parts.next()?.parse().ok()?;
    let h: f32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    sanitize_window_size((w, h))
}

fn load_window_size(dir: &Path) -> (f32, f32) {
    fs::read_to_string(dir.join(WINDOW_SIZE_FILE))
        .ok()
        .and_then(|raw| parse_window_size(&raw))
        .unwrap_or(DEFAULT_WINDOW_SIZE)
}

fn write_window_size(path: &Path, (w, h): (f32, f32)) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(file, "{} {}", w.round() as u32, h.round() as u32)?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Page {
    Feed,
    Note,
    Settings,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ContextMenu {
    Toolbar(rune::PointerPress),
    Message { id: String, at: rune::PointerPress },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToastNotice {
    pub(crate) title: String,
    pub(crate) duration: f64,
}

#[cfg(feature = "preview")]
pub(crate) struct PreviewFixture {
    _dir: tempfile::TempDir,
    items: Vec<feral::board::Item>,
    thumbnails: std::collections::HashMap<String, rune::Pixels>,
}

pub(crate) struct State {
    pub(crate) handle: AppHandle<State>,
    pub(crate) page: Page,
    pub(crate) previous: Page,
    pub(crate) actions: Option<ContextMenu>,
    pub(crate) editor: editor::Editor,
    pub(crate) feed: feed::Feed,
    pub(crate) sync: sync::Client,
    pub(crate) search: TextEdit,
    pub(crate) search_index: usize,
    pub(crate) finding: Option<Page>,
    pub(crate) inbox: inbox::Inbox,
    pub(crate) tray: Option<rune::Tray>,
    pub(crate) toasts: ToastStack<ToastNotice>,
    pub(crate) toast_clock: f64,
    pub(crate) message: Option<String>,
    pub(crate) clear_at: f64,
    next_age: f64,
    pending_paste: u8,
    pub(crate) isolated: bool,
    #[cfg(feature = "preview")]
    pub(crate) preview: Option<PreviewFixture>,
    #[cfg(test)]
    pub(crate) test_clip: Option<clipboard::Clip>,
    pub(crate) login: Option<rune::LoginItemStatus>,
    #[cfg(target_os = "macos")]
    pub(crate) shortcuts: platform::ShortcutSettings,
    pub(crate) recording: Option<usize>,
    window_size_path: PathBuf,
    window_size_saved: (f32, f32),
    window_size_pending: Option<(f32, f32)>,
    window_size_save_at: f64,
}

impl State {
    fn new(
        dir: PathBuf,
        initial_size: (f32, f32),
        handle: AppHandle<Self>,
        isolated: bool,
    ) -> Self {
        let window_size_path = dir.join(WINDOW_SIZE_FILE);
        Self {
            editor: editor::Editor::with_handle(dir.clone(), handle.clone()),
            feed: feed::Feed::new(dir.join("feed"), handle.clone()),
            sync: sync::Client::new(&dir, handle.clone(), isolated),
            search: TextEdit::new(""),
            search_index: 0,
            finding: None,
            inbox: inbox::Inbox::new(&dir, isolated),
            tray: None,
            toasts: ToastStack::default(),
            toast_clock: 0.,
            message: None,
            clear_at: 0.,
            next_age: 0.,
            pending_paste: 0,
            page: Page::Feed,
            previous: Page::Feed,
            actions: None,
            handle,
            isolated,
            #[cfg(feature = "preview")]
            preview: None,
            #[cfg(test)]
            test_clip: None,
            login: None,
            #[cfg(target_os = "macos")]
            shortcuts: platform::ShortcutSettings::load(&dir),
            recording: None,
            window_size_path,
            window_size_saved: initial_size,
            window_size_pending: None,
            window_size_save_at: 0.,
        }
    }

    fn window_geometry(&mut self, geometry: WindowGeometry, tx: &mut Tx) -> bool {
        if geometry.maximized || geometry.full_screen {
            return false;
        }
        let Some(size) = logical_window_size(geometry.physical_size, geometry.scale_factor) else {
            return false;
        };
        if size == self.window_size_saved {
            self.window_size_pending = None;
            self.window_size_save_at = 0.;
            tx.wake_at_key(WINDOW_SIZE_WAKE, f64::INFINITY);
        } else if self.window_size_pending != Some(size) {
            self.window_size_pending = Some(size);
            self.window_size_save_at = tx.clock() + WINDOW_SIZE_DEBOUNCE_SECS;
            tx.wake_at_key(WINDOW_SIZE_WAKE, self.window_size_save_at);
        }
        false
    }

    fn save_window_size_now(&mut self) {
        let Some(size) = self.window_size_pending.take() else {
            return;
        };
        self.window_size_save_at = 0.;
        if write_window_size(&self.window_size_path, size).is_ok() {
            self.window_size_saved = size;
        }
    }

    fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = self.editor.poll(now, tx);
        self.toast_clock = now;
        if self.pending_paste > 0 {
            if tx.text_focused() {
                self.pending_paste = 0;
                tx.request_paste();
            } else {
                self.pending_paste -= 1;
                if self.pending_paste > 0 {
                    tx.wake_at(now);
                }
            }
        }
        #[cfg(feature = "preview")]
        if let Some(fixture) = &self.preview
            && self.feed.items.is_empty()
        {
            self.feed.items = fixture.items.clone();
            self.feed.thumbnails = fixture.thumbnails.clone();
            self.feed.loaded = true;
            changed = true;
        }
        if !self.toasts.entries().is_empty() {
            let effects = self.toasts.step(ToastEvent::Tick { now });
            changed |= self.apply_toast_effects(effects, tx);
        }
        if self.page == Page::Feed
            && self.inbox.focused
            && !self.feed.items.is_empty()
            && now >= self.next_age
        {
            self.next_age = now + 60.;
            tx.wake_at(self.next_age);
            changed = true;
        }
        if self.clear_at > 0. && now >= self.clear_at {
            self.clear_at = 0.;
            self.feed.copied = None;
            changed = true;
        }
        if self.window_size_pending.is_some() && now >= self.window_size_save_at {
            self.save_window_size_now();
        }
        changed
    }

    fn apply_toast_effects(
        &mut self,
        effects: rune::machine::Effects<ToastEffect>,
        tx: &mut Tx,
    ) -> bool {
        let mut changed = false;
        let mut next_wake = f64::INFINITY;
        for effect in effects {
            match effect {
                ToastEffect::WakeAt(due) => next_wake = next_wake.min(due),
                ToastEffect::Closed(_) | ToastEffect::Pulse(_) => changed = true,
            }
        }
        tx.wake_at_key(TOAST_WAKE, next_wake);
        self.message = self.toasts.front().map(|e| e.options.title.clone());
        changed
    }

    fn toast_step(&mut self, event: ToastEvent<ToastNotice>, tx: &mut Tx) {
        self.toast_clock = tx.clock();
        let effects = self.toasts.step(event);
        let _ = self.apply_toast_effects(effects, tx);
    }

    pub(crate) fn dismiss_toast(&mut self, id: u64) {
        let _ = self.toasts.step(ToastEvent::Dismissed {
            id: Some(id),
            now: self.toast_clock,
        });
        self.message = self.toasts.front().map(|e| e.options.title.clone());
    }

    pub(crate) fn toast_hover(&mut self, over: bool, tx: &mut Tx) {
        let now = tx.clock();
        let event = if over {
            ToastEvent::PointerOver { now }
        } else {
            ToastEvent::PointerLeft { now }
        };
        self.toast_step(event, tx);
    }

    pub(crate) fn toast_focus(&mut self, focused: bool, tx: &mut Tx) {
        let now = tx.clock();
        let event = if focused {
            ToastEvent::PointerOver { now }
        } else {
            ToastEvent::PointerLeft { now }
        };
        self.toast_step(event, tx);
    }

    pub(crate) fn alert(&mut self, message: impl Into<String>, tx: &mut Tx) {
        let title = message.into();
        let now = tx.clock();
        self.toast_step(
            ToastEvent::Shown {
                key: title.clone(),
                options: ToastNotice {
                    title,
                    duration: TOAST_SECS,
                },
                secs: Some(TOAST_SECS),
                now,
            },
            tx,
        );
    }

    pub(crate) fn switch(&mut self, page: Page, tx: &mut Tx) {
        // Settle running exit tracks so an outgoing note can never ghost over the new view.
        tx.settle();
        self.stop_recording(tx);
        if self.page != Page::Settings {
            self.previous = self.page;
        }
        self.actions = None;
        self.page = page;
        self.finding = None;
        self.search_index = 0;
        self.feed.search.replace_text("");
        self.feed.confirm = None;
        self.feed.lightbox = None;
        self.search.replace_text("");
        tx.blur();
        if page == Page::Note {
            self.editor.focus(tx);
        } else if page == Page::Feed {
            self.read_messages();
            tx.focus("composer", false);
        }
    }

    pub(crate) fn toggle_settings(&mut self, tx: &mut Tx) {
        if self.page == Page::Settings {
            self.switch(self.previous, tx);
        } else {
            self.switch(Page::Settings, tx);
        }
    }

    pub(crate) fn note(&mut self, tab: usize, tx: &mut Tx) {
        if self.page == Page::Note
            && self.editor.active == tab
            && self.finding.is_none()
            && self.actions.is_none()
        {
            return;
        }
        self.editor.select(tab);
        self.switch(Page::Note, tx);
    }

    pub(crate) fn browse(&mut self, tx: &mut Tx) {
        self.switch(Page::Feed, tx);
        tx.scroll_to_bottom_instant("feed-scroll");
    }

    fn flush(&mut self, tx: &mut Tx) -> bool {
        self.stop_recording(tx);
        self.save_window_size_now();
        self.feed.flush();
        if self.editor.flush() {
            return true;
        }
        self.switch(Page::Note, tx);
        self.alert("Resolve the note’s save error before closing.", tx);
        false
    }

    pub(crate) fn hide(&mut self, tx: &mut Tx) {
        self.actions = None;
        self.stop_recording(tx);
        self.save_window_size_now();
        if self.tray.is_none() {
            // Without a tray icon, hiding would strand the user with an unrecoverable window;
            // flush cleanly and quit instead.
            if self.flush(tx) {
                tx.quit();
            }
            return;
        }
        self.editor.save_now();
        self.inbox.focused = false;
        self.sync.set_active(false);
        self.toast_step(
            ToastEvent::Page {
                page: ToastPage::Hidden,
                now: tx.clock(),
            },
            tx,
        );
        #[cfg(target_os = "macos")]
        tx.hide_app();
        #[cfg(not(target_os = "macos"))]
        self.handle.hide();
    }

    pub(crate) fn show(&mut self, page: Page, tx: &mut Tx) {
        match page {
            Page::Note => self.note(self.editor.active, tx),
            Page::Feed => self.browse(tx),
            Page::Settings => self.switch(page, tx),
        }
        #[cfg(target_os = "macos")]
        tx.unhide_app();
        self.handle.open();
    }

    pub(crate) fn find(&mut self, scope: Page, tx: &mut Tx) {
        self.actions = None;
        self.finding = Some(scope);
        self.search_index = 0;
        self.feed.confirm = None;
        self.feed.lightbox = None;
        self.search.replace_text("");
        self.feed.search.replace_text("");
        tx.instant();
        tx.focus(
            if scope == Page::Note {
                "note-search"
            } else {
                "feed-search"
            },
            false,
        );
    }

    pub(crate) fn dismiss_search(&mut self, tx: &mut Tx) {
        self.switch(self.page, tx);
    }

    fn stop_recording(&mut self, _tx: &mut Tx) {
        if self.recording.take().is_some() {
            #[cfg(target_os = "macos")]
            if !self.isolated {
                if let Err(error) = self.shortcuts.activate(&self.handle) {
                    self.alert(error, _tx);
                }
                self.update_tray();
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn record(&mut self, index: usize, tx: &mut Tx) {
        let was = self.recording;
        self.stop_recording(tx);
        if was == Some(index) {
            return;
        }
        if !self.isolated
            && let Err(err) = self.shortcuts.suspend(&self.handle, index)
        {
            return self.alert(err, tx);
        }
        self.recording = Some(index);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_shortcut(
        &mut self,
        index: usize,
        binding: Option<rune::Shortcut>,
        tx: &mut Tx,
    ) {
        if !self.isolated
            && let Err(e) = self.shortcuts.set(&self.handle, index, binding)
        {
            self.alert(e, tx);
        }
        self.recording = Some(index);
        self.stop_recording(tx);
    }

    fn key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.actions.is_some() {
            return false; // Let Rune's menu own arrows, Enter, and Escape.
        }
        let key = &event.key;
        #[cfg(target_os = "macos")]
        if let Some(index) = self.recording {
            if *key == Key::Escape {
                self.stop_recording(tx);
                return true;
            }
            if let Some(code) = tx.physical_key() {
                let shortcut = rune::Shortcut::from_physical_key(code, event.mods);
                if let Ok(value) = shortcut
                    && value.require_modifier().is_ok()
                {
                    self.set_shortcut(index, Some(value), tx);
                } else {
                    self.alert("Include a modifier such as Command or Option.", tx);
                }
            }
            return true;
        }
        if *key == Key::Escape {
            if self.feed.lightbox.is_some() {
                self.close_lightbox(tx);
            } else if self.feed.confirm.is_some() {
                self.feed.confirm = None;
            } else if self.finding.is_some() {
                self.dismiss_search(tx);
            } else if self.page == Page::Settings {
                self.switch(self.previous, tx);
            } else {
                self.hide(tx);
            }
            return true;
        }
        // US keyboards emit '<' when Shift is held with ','.
        if event.mods.cmd && event.mods.shift && (event.is_command(',') || event.is_command('<')) {
            self.toggle_settings(tx);
            return true;
        }
        // Plain-text paste (Cmd/Ctrl+Shift+V) routes straight into the active field.
        if event.mods.cmd && event.mods.shift && event.is_command('v') {
            return self.paste_into_active_field(tx, true);
        }
        // App shortcuts remain active even while a delete confirmation or image preview is open.
        if let Some(command) = event.edit_command() {
            if command == 'c'
                && let Some(preview) = &self.feed.lightbox
            {
                self.feed.copy(preview.id.clone());
                return true;
            }
            match command {
                '1'..='7' => self.note(command as usize - '1' as usize, tx),
                '8' | '.' => self.browse(tx),
                ',' => self.note(self.editor.active, tx),
                'k' => self.find(Page::Note, tx),
                'f' => self.find(
                    if self.page == Page::Feed {
                        Page::Feed
                    } else {
                        Page::Note
                    },
                    tx,
                ),
                'q' => tx.request_quit(),
                'w' => self.hide(tx),
                'v' => return self.paste_into_active_field(tx, false),
                _ => return false,
            }
            return true;
        }
        if (self.feed.confirm.is_some() || self.feed.lightbox.is_some())
            && *key != Key::Tab
            && *key != Key::Enter
            && !matches!(key, Key::Text(c) if c == " ")
        {
            return true;
        }
        if self.finding == Some(Page::Note) {
            match key {
                Key::Down => {
                    let count = self.matching_notes().len();
                    if count > 0 {
                        self.search_index = (self.search_index + 1) % count;
                    }
                    return true;
                }
                Key::Up => {
                    let count = self.matching_notes().len();
                    if count > 0 {
                        self.search_index = if self.search_index == 0 {
                            count - 1
                        } else {
                            self.search_index - 1
                        };
                    }
                    return true;
                }
                Key::Enter => {
                    let matches = self.matching_notes();
                    if !matches.is_empty() {
                        let tab = matches[self.search_index.min(matches.len() - 1)];
                        self.note(tab, tx);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if self.page == Page::Feed && self.feed.search.focused && *key == Key::Enter {
            // Keep the filtered results active instead of clearing the search box.
            tx.blur();
            return true;
        }
        false
    }

    fn paste_into_active_field(&mut self, tx: &mut Tx, force_request: bool) -> bool {
        if tx.text_focused() {
            if force_request {
                if !tx.key_repeat() {
                    tx.request_paste();
                }
                return true;
            }
            return false; // Let Rune's focused TextInput/TextArea paste directly.
        }
        if self.finding.is_none() && self.feed.confirm.is_none() && self.feed.lightbox.is_none() {
            match self.page {
                Page::Note => {
                    self.editor.focus(tx);
                    if !tx.key_repeat() {
                        // Wait until focus commits before requesting paste so the focus change
                        // does not cancel the pending paste request.
                        self.pending_paste = 2;
                        tx.wake_at(tx.clock());
                    }
                    return true;
                }
                Page::Feed => {
                    tx.focus("composer", false);
                    if !tx.key_repeat() {
                        self.pending_paste = 2;
                        tx.wake_at(tx.clock());
                    }
                    return true;
                }
                Page::Settings => {}
            }
        }
        false
    }

    pub(crate) fn note_matches(&self, tab: usize) -> bool {
        let title = self.editor.title(tab);
        title
            .to_lowercase()
            .contains(&self.search.text.trim().to_lowercase())
            && (!self.editor.is_empty(tab) || self.page == Page::Note && self.editor.active == tab)
    }

    pub(crate) fn matching_notes(&self) -> Vec<usize> {
        (0..7).filter(|&tab| self.note_matches(tab)).collect()
    }

    pub(crate) fn login(&mut self) {
        if self.isolated {
            return;
        }
        let Some(enabled) = self.login.take().map(|value| value.is_enabled()) else {
            return;
        };
        let handle = self.handle.clone();
        std::thread::spawn(move || {
            let result = platform::set_login(!enabled);
            let status = platform::login_status();
            handle.update(move |s, tx| {
                s.login = Some(status);
                if let Err(e) = result {
                    s.alert(e, tx);
                }
            });
        });
    }
}

#[cfg(feature = "preview")]
mod preview_scenes {
    use super::*;
    use feral::board::Item;
    use rune::Pixels;
    use std::{
        collections::HashMap,
        time::{SystemTime, UNIX_EPOCH},
    };

    pub(super) type SceneEntry = (&'static str, fn(&mut State));

    fn seed_preview(s: &mut State) {
        if s.preview.is_some() {
            return;
        }
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let sample_notes = [
            (
                "tab1.md",
                "Feral icon\n\n- Sketch the ears\n- Try a lilac background\n- Check the silhouette at 16 px\n- Export the tray icon",
            ),
            (
                "tab2.md",
                "Photo walk\n\n08:15  Ferry to the island\n09:00  Coffee on the pier\n10:30  Lighthouse trail\n\nPack the 35 mm lens and a spare roll.",
            ),
            (
                "tab3.md",
                "Reading list\n\nThe Dispossessed\nThe Left Hand of Darkness\nA Wizard of Earthsea",
            ),
            (
                "tab4.md",
                "Palette\n\nIris       #9141DF\nLilac      #D99CFF\nMist       #F8E6FF\nInk        #030306",
            ),
            (
                "tab5.md",
                "Market list\n\n- Espresso beans\n- Oat milk\n- Sourdough loaf\n- Dark chocolate",
            ),
        ];
        for (name, body) in sample_notes {
            let _ = fs::write(dir.path().join(name), body);
        }
        s.editor = editor::Editor::with_handle(dir.path().to_path_buf(), s.handle.clone());

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let img_id = format!(
            "{:020}-00000000-0000-4000-8000-000000000003.png",
            now_ms - 180_000
        );
        // Crisp 96x60 synthetic preview card bitmap (warm dark graphite + ember mark, zero blue).
        let (w, h) = (96u32, 60u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let dx = x as i32 - 48;
                let dy = y as i32 - 30;
                let in_dot = dx * dx + dy * dy <= 12 * 12;
                let (r, g, b) = if in_dot {
                    (0xfc, 0x53, 0x3a)
                } else {
                    let shade = 0x26 + ((y * 16) / h) as u8;
                    (shade, shade, shade)
                };
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 0xff;
            }
        }
        let mut thumbnails = HashMap::new();
        thumbnails.insert(img_id.clone(), Pixels::from_rgba(w, h, rgba));

        // Board order is newest-first; `Feed::matches()` reverses to chronological bottom-up.
        let items = vec![
            Item {
                id: format!(
                    "{:020}-00000000-0000-4000-8000-000000000004.txt",
                    now_ms - 20_000
                ),
                created: now_ms - 20_000,
                preview: "Sunset study, first pass".into(),
                is_image: false,
                outgoing: true,
            },
            Item {
                id: img_id,
                created: now_ms - 180_000,
                preview: "960 × 600".into(),
                is_image: true,
                outgoing: false,
            },
            Item {
                id: format!(
                    "{:020}-00000000-0000-4000-8000-000000000002.txt",
                    now_ms - 420_000
                ),
                created: now_ms - 420_000,
                preview: "https://github.com/anomalyco/rune".into(),
                is_image: false,
                outgoing: true,
            },
            Item {
                id: format!(
                    "{:020}-00000000-0000-4000-8000-000000000001.txt",
                    now_ms - 900_000
                ),
                created: now_ms - 900_000,
                preview: "Try the smaller version in the menu bar.".into(),
                is_image: false,
                outgoing: false,
            },
        ];

        s.feed.items = items.clone();
        s.feed.thumbnails = thumbnails.clone();
        s.feed.loaded = true;
        s.sync.address = Some("192.0.2.1:43157".into());
        s.sync.status = "Up to date";
        s.preview = Some(PreviewFixture {
            _dir: dir,
            items,
            thumbnails,
        });
    }

    fn scene_notes(s: &mut State) {
        seed_preview(s);
        s.page = Page::Note;
        s.previous = Page::Note;
        s.finding = None;
        s.actions = None;
        s.editor.select(0);
    }

    fn scene_chat(s: &mut State) {
        seed_preview(s);
        s.page = Page::Feed;
        s.previous = Page::Feed;
        s.finding = None;
        s.actions = None;
        s.feed.copied = None;
        s.feed.confirm = None;
    }

    fn scene_chat_hover(s: &mut State) {
        scene_chat(s);
        if let Some(first) = s.feed.items.first() {
            s.feed.copied = Some(first.id.clone());
        }
    }

    fn scene_chat_confirm(s: &mut State) {
        scene_chat(s);
        if let Some(first) = s.feed.items.first() {
            s.feed.confirm = Some(first.id.clone());
        }
    }

    fn scene_settings(s: &mut State) {
        seed_preview(s);
        s.previous = Page::Note;
        s.page = Page::Settings;
        s.finding = None;
        s.actions = None;
    }

    fn scene_search(s: &mut State) {
        seed_preview(s);
        s.page = Page::Note;
        s.previous = Page::Note;
        s.finding = Some(Page::Note);
        s.actions = None;
        s.search.replace_text("e");
        s.search_index = 1;
    }

    pub(super) const SCENES: &[SceneEntry] = &[
        ("notes", scene_notes),
        ("chat", scene_chat),
        ("chat-hover", scene_chat_hover),
        ("chat-confirm", scene_chat_confirm),
        ("settings", scene_settings),
        ("search", scene_search),
    ];
}

#[cfg(all(test, feature = "preview"))]
mod preview_tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::time::Duration;

    fn settle_frames(rt: &mut Runtime<State>) {
        for _ in 0..20 {
            rt.frame(1. / 60.);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn preview_scenes_preserve_fixture_items_after_background_load() {
        let dir = tempfile::tempdir().unwrap();
        let mut board = feral::board::Board::new(dir.path().join("feed"));
        board
            .add(b"disk item that must not overwrite scene", false)
            .unwrap();

        let mut rt =
            app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
        let notes = SCENES.iter().find(|(n, _)| *n == "notes").unwrap().1;
        rt.update(|s, _| notes(s));
        settle_frames(&mut rt);

        assert_eq!(rt.state.page, Page::Note);
        assert!(
            rt.find("unread").is_none(),
            "Drop button must not render an unread dot"
        );
        assert_eq!(rt.state.feed.items.len(), 4);
        assert!(rt.state.feed.items.iter().any(|i| i.is_image));
        assert_eq!(rt.state.feed.thumbnails.len(), 1);

        let chat_hover = SCENES.iter().find(|(n, _)| *n == "chat-hover").unwrap().1;
        rt.update(|s, _| chat_hover(s));
        rt.state.feed.refresh();
        settle_frames(&mut rt);

        assert_eq!(rt.state.page, Page::Feed);
        assert_eq!(rt.state.feed.items.len(), 4);
        assert!(rt.state.feed.items.iter().any(|i| i.is_image));
        assert_eq!(rt.state.feed.thumbnails.len(), 1);
        assert_eq!(
            rt.state.feed.copied.as_deref(),
            Some(rt.state.feed.items[0].id.as_str())
        );
    }
}

#[cfg(feature = "preview")]
use preview_scenes::SCENES;

#[cfg(not(feature = "preview"))]
type SceneEntry = (&'static str, fn(&mut State));
#[cfg(not(feature = "preview"))]
const SCENES: &[SceneEntry] = &[];

fn app(dir: PathBuf, isolated: bool) -> App<State> {
    let initial_size = load_window_size(&dir);
    let spec = AppSpec {
        scenes: SCENES,
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        min_size: Some(MIN_WINDOW_SIZE),
        poll: Some(State::poll),
        ..AppSpec::without_init("Feral", initial_size, view::root)
    };
    let app = App::new(spec)
        .font_smoothing(rune::FontSmoothing::Off)
        .color_scheme(ColorScheme::System)
        .on_key_capture(State::key)
        .on_window_geometry(State::window_geometry)
        .on_close_request(|s, tx| {
            if s.tray.is_some() {
                s.hide(tx);
                CloseResponse::Defer
            } else if s.flush(tx) {
                CloseResponse::Close
            } else {
                CloseResponse::Defer
            }
        })
        .on_quit_request(|s, tx| {
            if s.flush(tx) {
                QuitResponse::Quit
            } else {
                QuitResponse::Defer
            }
        })
        .on_quit(|s, _| s.save_window_size_now())
        .on_focus(|s, focused, tx| {
            let was_focused = s.inbox.focused;
            s.inbox.focused = focused;
            s.sync.set_active(focused);
            s.toast_step(
                ToastEvent::Page {
                    page: if focused {
                        ToastPage::Shown
                    } else {
                        ToastPage::Hidden
                    },
                    now: tx.clock(),
                },
                tx,
            );
            if focused {
                if s.finding.is_none()
                    && s.actions.is_none()
                    && s.feed.confirm.is_none()
                    && s.feed.lightbox.is_none()
                {
                    match s.page {
                        Page::Note if !tx.text_focused() => s.editor.focus(tx),
                        Page::Feed => {
                            s.read_messages();
                            if !was_focused && tx.focused().is_none() && !s.feed.draft.focused {
                                tx.focus("composer", false);
                            }
                        }
                        _ => {}
                    }
                }
            } else {
                s.stop_recording(tx);
                s.save_window_size_now();
                s.editor.save_now();
            }
        });
    let app = app.window_options(
        rune::WindowOptions::default()
            .visible(true)
            .min_size(MIN_WINDOW_SIZE)
            .resizable(true),
    );
    #[cfg(target_os = "macos")]
    let app = app.on_reopen(|s, _, tx| {
        tx.unhide_app();
        s.handle.open();
        true
    });
    let handle = app.handle();
    let ready = handle.clone();
    let tray = (!isolated)
        .then(|| platform::tray(handle.clone()).ok())
        .flatten();
    let app = platform::configure(app, isolated, tray.is_some());
    if !isolated {
        inbox::install(handle.clone());
    }
    app.init(move || {
        let mut state = State::new(dir, initial_size, handle, isolated);
        state.tray = tray;
        state
    })
    .on_ready(move |_| {
        if isolated {
            return;
        }
        ready.update(|s, tx| {
            #[cfg(target_os = "macos")]
            if let Err(err) = s.shortcuts.activate(&s.handle) {
                s.alert(err, tx);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = tx;
            s.update_tray();
        });
        let handle = ready.clone();
        std::thread::spawn(move || {
            let status = platform::login_status();
            handle.update(move |s, _| s.login = Some(status));
        });
    })
}

fn storage_override() -> Option<PathBuf> {
    env::var_os("FERAL_STORAGE_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn local_dir() -> PathBuf {
    if let Some(dir) = storage_override() {
        return dir;
    }
    let home = env::home_dir().expect("No home directory");
    #[cfg(target_os = "macos")]
    return home.join("Library/Application Support/Feral");
    #[cfg(target_os = "linux")]
    return env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("feral");
}

#[cfg(feature = "preview")]
fn is_tooling_invocation() -> bool {
    env::args().skip(1).any(|arg| {
        matches!(
            arg.as_str(),
            "--snap"
                | "--strip"
                | "--video"
                | "--tree"
                | "--html"
                | "--list-scenes"
                | "--list-stories"
        )
    })
}

#[cfg(not(feature = "preview"))]
fn is_tooling_invocation() -> bool {
    false
}

fn main() -> io::Result<()> {
    let arg = env::args().nth(1);

    if arg.as_deref() == Some("--enable-login") {
        return platform::set_login(true)
            .map(|_| ())
            .map_err(io::Error::other);
    }
    let override_dir = storage_override();
    let tooling = is_tooling_invocation();
    let _tooling_tmp = (tooling && override_dir.is_none())
        .then(tempfile::tempdir)
        .transpose()?;
    let dir = if let Some(tmp) = &_tooling_tmp {
        tmp.path().to_path_buf()
    } else {
        local_dir()
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    if let Some(cmd @ ("--export-device" | "--pair" | "--sync-once")) = arg.as_deref() {
        return sync::command(&dir, cmd);
    }
    let isolated = override_dir.is_some() || tooling;
    if !platform::claim_instance(isolated) {
        return Ok(());
    }
    app(dir, isolated).run();
    Ok(())
}
