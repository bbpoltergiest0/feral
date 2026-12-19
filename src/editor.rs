use std::{
    cell::Cell,
    path::PathBuf,
    sync::{Arc, OnceLock, mpsc},
    time::{Duration, Instant},
};

use rune::{AppHandle, El, ScrollSpec, TextEdit, TextStyle, Transition, Tx, WakeKey, col};
use rune_kit::{Button, ButtonVariant, Callout, ControlSize, Kit, ScrollBar, headless::TextField};

use crate::{
    State,
    notes::{Note, Notes},
};

const SAVE_DELAY: f64 = 0.25;
const REPLY_DELAY: f64 = 0.02;
const FLUSH_TIMEOUT: Duration = Duration::from_secs(3);
const SAVE_WAKE: WakeKey = WakeKey::new(0x6775_7069_702d_6e74);
const SCROLL_KEY: &str = "note-scroll";
const WORKER_ERROR: &str = "The note service stopped. Your edits are still open.";

pub struct Editor {
    pub active: usize,
    drafts: Vec<Draft>,
    jobs: mpsc::Sender<Job>,
    replies: mpsc::Receiver<Reply>,
    notify: Arc<OnceLock<AppHandle<State>>>,
    mounted: Cell<bool>,
    restore_scroll: Cell<bool>,
}

struct Draft {
    edit: TextEdit,
    saved: u64,
    has_saved: bool,
    due: Option<f64>,
    busy: bool,
    error: Option<String>,
    error_revision: Option<u64>,
    unreadable: bool,
    reloading: bool,
    confirm_reload: bool,
    discarded: bool,
    scroll: f32,
}

impl From<Note> for Draft {
    fn from(note: Note) -> Self {
        let mut edit = TextEdit::new(note.text);
        edit.set_caret(0);
        let saved = edit.content_revision();
        let unreadable = note.error.is_some();
        Self {
            edit,
            saved,
            has_saved: false,
            due: None,
            busy: false,
            error: note.error,
            error_revision: None,
            unreadable,
            reloading: false,
            confirm_reload: false,
            discarded: false,
            scroll: 0.0,
        }
    }
}

impl Draft {
    fn dirty(&self) -> bool {
        self.saved != self.edit.content_revision()
    }

    fn read_only(&self) -> bool {
        self.unreadable || self.reloading
    }

    fn needs_save(&self) -> bool {
        self.dirty()
            && !self.busy
            && !self.unreadable
            && !self.discarded
            && self.error_revision != Some(self.edit.content_revision())
    }

    fn blocks_close(&self) -> bool {
        self.dirty() && !self.discarded
    }
}

enum Job {
    Save {
        tab: usize,
        revision: u64,
        text: String,
    },
    Reload(usize),
}

enum Reply {
    Saved {
        tab: usize,
        revision: u64,
        result: Result<(), String>,
    },
    Reloaded {
        tab: usize,
        result: Result<Note, String>,
    },
}

impl Editor {
    pub fn with_handle(dir: PathBuf, handle: AppHandle<State>) -> Self {
        let mut notes = Notes::new(dir);
        let drafts = notes.load().into_iter().map(Draft::from).collect();
        let (jobs, receiver) = mpsc::channel();
        let (sender, replies) = mpsc::channel();
        let notify = Arc::new(OnceLock::new());
        let _ = notify.set(handle);
        let worker_notify = Arc::clone(&notify);
        std::thread::spawn(move || {
            while let Ok(job) = receiver.recv() {
                let reply = match job {
                    Job::Save {
                        tab,
                        revision,
                        text,
                    } => Reply::Saved {
                        tab,
                        revision,
                        result: notes.save(tab, text),
                    },
                    Job::Reload(tab) => Reply::Reloaded {
                        tab,
                        result: notes.reload(tab),
                    },
                };
                if sender.send(reply).is_err() {
                    break;
                }
                if let Some(handle) = worker_notify.get() {
                    handle.update_if(|s, tx| s.editor.drain_replies(tx));
                }
            }
        });
        Self {
            active: 0,
            drafts,
            jobs,
            replies,
            notify,
            mounted: Cell::new(false),
            restore_scroll: Cell::new(true),
        }
    }

    pub fn title(&self, tab: usize) -> String {
        let snippet: String = self.drafts[tab]
            .edit
            .text
            .chars()
            .take_while(|c| !matches!(c, '\r' | '\n'))
            .take(60)
            .collect();
        if snippet.trim().is_empty() {
            format!("Note {}", tab + 1)
        } else {
            snippet.trim().to_owned()
        }
    }

    pub fn is_empty(&self, tab: usize) -> bool {
        self.drafts[tab].edit.text.is_empty()
    }

    #[cfg(test)]
    pub fn is_dirty(&self, tab: usize) -> bool {
        self.drafts[tab].dirty()
    }

    #[cfg(test)]
    pub fn has_error(&self, tab: usize) -> bool {
        self.drafts[tab].error.is_some()
    }

    pub fn status(&self) -> &str {
        let draft = &self.drafts[self.active];
        if draft.error.is_some() {
            "Check note"
        } else if draft.dirty() {
            "Saving…"
        } else if draft.has_saved || !draft.edit.text.is_empty() {
            "Saved"
        } else {
            ""
        }
    }

    pub fn select(&mut self, tab: usize) {
        if tab < self.drafts.len() && tab != self.active {
            let previous = self.active;
            self.drafts[previous].confirm_reload = false;
            self.save_or_queue(previous);
            self.active = tab;
            self.restore_scroll.set(true);
        }
    }

    pub fn focus(&self, tx: &mut Tx) {
        tx.focus(field_key(self.active), false);
        if self.restore_scroll.replace(false) {
            tx.scroll_to_y(SCROLL_KEY, self.drafts[self.active].scroll);
        }
    }

    /// Dispatches background saves for all dirty, non-errored notes without
    /// blocking the UI thread (suitable for window blur/hide).
    pub fn save_now(&mut self) {
        for tab in 0..self.drafts.len() {
            self.save_or_queue(tab);
        }
    }

    fn save_or_queue(&mut self, tab: usize) {
        let draft = &mut self.drafts[tab];
        if draft.needs_save() {
            self.save(tab);
        } else if draft.dirty() && draft.busy && !draft.unreadable && !draft.discarded {
            draft.due = Some(0.0);
        }
    }

    fn schedule_now(&mut self, tab: usize, tx: &mut Tx) {
        self.save_or_queue(tab);
        if self.drafts[tab].due == Some(0.0)
            || (self.drafts[tab].busy && self.notify.get().is_none())
        {
            tx.wake_at_key(SAVE_WAKE, tx.clock());
        }
    }

    fn changed(&mut self, tab: usize, tx: &mut Tx) {
        let draft = &mut self.drafts[tab];
        draft.confirm_reload = false;
        draft.discarded = false;
        draft.error_revision = None;
        let deadline = tx.clock() + SAVE_DELAY;
        draft.due = Some(deadline);
        tx.wake_at_key(SAVE_WAKE, deadline);
    }

    fn save(&mut self, tab: usize) {
        let draft = &mut self.drafts[tab];
        draft.due = None;
        if draft.needs_save() {
            let job = Job::Save {
                tab,
                revision: draft.edit.content_revision(),
                text: draft.edit.text.clone(),
            };
            if self.jobs.send(job).is_ok() {
                draft.busy = true;
            } else {
                draft.error = Some(WORKER_ERROR.to_owned());
                draft.error_revision = Some(draft.edit.content_revision());
            }
        }
    }

    fn reload(&mut self, tab: usize) {
        let draft = &mut self.drafts[tab];
        if draft.busy {
            return;
        }
        if draft.dirty() && !draft.discarded && !draft.confirm_reload {
            draft.confirm_reload = true;
            return;
        }
        draft.confirm_reload = false;
        draft.due = None;
        if self.jobs.send(Job::Reload(tab)).is_ok() {
            draft.busy = true;
            draft.reloading = true;
        } else {
            draft.error = Some(WORKER_ERROR.to_owned());
        }
    }

    fn accept_reply(&mut self, reply: Reply) {
        match reply {
            Reply::Saved {
                tab,
                revision,
                result,
            } => {
                let draft = &mut self.drafts[tab];
                draft.busy = false;
                match result {
                    Ok(()) => {
                        draft.saved = revision;
                        draft.has_saved = true;
                        draft.error = None;
                        draft.error_revision = None;
                        draft.discarded = false;
                        if draft.dirty() && draft.due.is_some_and(|d| d <= 0.0) {
                            self.save(tab);
                        }
                    }
                    Err(error) => {
                        draft.error = Some(error);
                        draft.error_revision = Some(revision);
                        draft.due = None;
                    }
                }
            }
            Reply::Reloaded { tab, result } => match result {
                Ok(note) => {
                    self.drafts[tab] = Draft::from(note);
                    if self.active == tab {
                        self.restore_scroll.set(true);
                    }
                }
                Err(error) => {
                    let draft = &mut self.drafts[tab];
                    draft.busy = false;
                    draft.reloading = false;
                    draft.error = Some(error);
                    draft.error_revision = Some(draft.edit.content_revision());
                    // The user already confirmed discarding local edits for this reload;
                    // keep the buffer editable to inspect/copy without locking app quit.
                    if draft.dirty() {
                        draft.discarded = true;
                    }
                }
            },
        }
    }

    fn drain_replies_raw(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.replies.try_recv() {
                Ok(reply) => {
                    self.accept_reply(reply);
                    changed = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => return self.worker_stopped() || changed,
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        changed
    }

    fn drain_replies(&mut self, tx: &mut Tx) -> bool {
        let changed = self.drain_replies_raw();
        if changed {
            tx.instant();
            if self.mounted.get() && self.restore_scroll.replace(false) {
                tx.scroll_to_y(SCROLL_KEY, self.drafts[self.active].scroll);
            }
        }
        changed
    }

    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let mut changed = self.drain_replies(tx);
        let has_push = self.notify.get().is_some();
        let mut next = f64::INFINITY;
        for tab in 0..self.drafts.len() {
            if let Some(deadline) = self.drafts[tab].due
                && !self.drafts[tab].busy
            {
                if deadline <= now {
                    self.save(tab);
                    changed = true;
                } else {
                    next = next.min(deadline);
                }
            }
            if self.drafts[tab].busy && !has_push {
                next = next.min(now + REPLY_DELAY);
            }
        }
        tx.wake_at_key(SAVE_WAKE, next);
        changed
    }

    fn worker_stopped(&mut self) -> bool {
        let mut changed = false;
        for draft in &mut self.drafts {
            let pending = draft.due.take().is_some();
            if draft.busy || pending {
                draft.busy = false;
                draft.reloading = false;
                draft.error = Some(WORKER_ERROR.to_owned());
                draft.error_revision = Some(draft.edit.content_revision());
                changed = true;
            }
        }
        changed
    }

    fn wait_for_replies_bounded(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.drafts.iter().any(|d| d.busy) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            match self.replies.recv_timeout(remaining) {
                Ok(reply) => self.accept_reply(reply),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.worker_stopped();
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
    }

    #[cfg(test)]
    fn wait_for_replies(&mut self) {
        self.wait_for_replies_bounded(FLUSH_TIMEOUT);
    }

    pub fn flush(&mut self) -> bool {
        self.drain_replies_raw();
        if self.drafts.iter().any(|d| d.busy) {
            self.wait_for_replies_bounded(FLUSH_TIMEOUT);
        }
        let mut started = false;
        for tab in 0..self.drafts.len() {
            if self.drafts[tab].needs_save() {
                self.save(tab);
                started = true;
            }
        }
        if started || self.drafts.iter().any(|d| d.busy) {
            self.wait_for_replies_bounded(FLUSH_TIMEOUT);
        }
        if let Some(first) = self.drafts.iter().position(Draft::blocks_close) {
            if self.active != first {
                self.active = first;
                self.restore_scroll.set(true);
            }
            false
        } else {
            true
        }
    }
}

fn field_key(tab: usize) -> String {
    format!("note-edit-{tab}")
}

pub fn view(s: &State, k: &Kit) -> El {
    let tab = s.editor.active;
    let draft = &s.editor.drafts[tab];
    let read_only = draft.read_only();

    // Shape paragraphs independently so editing one line of a long note
    // doesn't force the entire note to be re-shaped.
    let mono = TextStyle {
        size: 13.0,
        line_height: 20.5,
        ..k.ty.mono
    };
    let input = rune::text_input(&draft.edit, mono)
        .key("input")
        .w_full()
        .wrap_anywhere()
        .color(k.c.text_base)
        .caret(k.c.text_base, k.selection())
        .autofocus()
        .dir_by_paragraph()
        .viewport_text_fill(true);
    let field = TextField::wrap(input)
        .label(format!("Note {}", tab + 1))
        .return_inserts_newline(true)
        .read_only(read_only)
        .on_edit(move |s: &mut State| &mut s.editor.drafts[tab].edit)
        .on_change(move |s: &mut State, tx| s.editor.changed(tab, tx))
        .on_blur(move |s: &mut State, tx| s.editor.schedule_now(tab, tx))
        .build();
    let field = col()
        .key(field_key(tab))
        .w_full()
        .transition(Transition::none())
        .instant_changes()
        .child(field);

    let scroller = col()
        .key(SCROLL_KEY)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_margin(24.0)
        .instant_changes()
        // The text field only occupies its lines. Blank space below them is
        // still part of the note, so clicking it must keep typing and paste live.
        .cursor(rune::Cursor::Text)
        .on_press(|s: &mut State, tx: &mut Tx| s.editor.focus(tx))
        .on_mount(|s: &mut State, tx| {
            s.editor.mounted.set(true);
            s.editor.restore_scroll.set(false);
            tx.scroll_to_y(SCROLL_KEY, s.editor.drafts[s.editor.active].scroll);
        })
        .on_unmount(|s: &mut State, _| {
            s.editor.mounted.set(false);
            s.editor.restore_scroll.set(true);
        })
        .on_scroll_offset_state(|s: &mut State, pos, tx| {
            if !s.editor.restore_scroll.get() {
                s.editor.drafts[s.editor.active].scroll = pos.offset[1];
            }
            tx.live_only();
        })
        .child(
            col()
                .key("note-pad")
                .w_full()
                .px(16.0)
                .pt(14.0)
                .pb(24.0)
                .instant_changes()
                .child(field),
        );

    let mut body = col()
        .key("note-editor")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .instant_changes();
    if let Some(error) = &draft.error {
        let reload = if draft.confirm_reload {
            "Discard edits and reload"
        } else {
            "Reload"
        };
        let action = Button::new(reload)
            .variant(if draft.confirm_reload {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Neutral
            })
            .control_size(ControlSize::Small)
            .disabled(draft.busy)
            .on_press(move |s: &mut State| s.editor.reload(tab))
            .build(k);
        body = body.child(
            Callout::danger()
                .banner()
                .role("alert")
                .description(error)
                .description_font(k.ty.text_xsmall)
                .description_color(k.c.danger.fg)
                .trailing(action)
                .build(k)
                .key("note-save-error"),
        );
    }
    body.child(
        scroller
            .scroll_bar_styled(crate::view::scroll_bar_style(k))
            .grow(1.0)
            .shrink()
            .min_h(0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{CloseResponse, Env, Key, KeyEvent, Mods, Runtime};
    use std::{fs, path::Path};

    const FRAME: f64 = 1.0 / 60.0;

    fn runtime(dir: &Path) -> Runtime<State> {
        let mut rt =
            crate::app(dir.to_owned(), true).headless_runtime((980.0, 680.0), Env::new(true, 1.0));
        rt.frame(0.0);
        note(&mut rt, 0);
        rt
    }

    fn note(rt: &mut Runtime<State>, tab: usize) {
        rt.update(|s, tx| s.note(tab, tx));
        rt.frame(FRAME);
    }

    fn press(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent::from(key));
        rt.frame(FRAME);
    }

    #[test]
    fn switching_notes_preserves_caret_and_undo_history() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("tab1.md");
        let second = dir.path().join("tab2.md");
        let mut rt = runtime(dir.path());

        press(&mut rt, Key::Text("One".into()));
        press(&mut rt, Key::Enter);
        press(&mut rt, Key::Text("A second line".into()));
        press(&mut rt, Key::Left);
        note(&mut rt, 1);
        press(&mut rt, Key::Text("Other note".into()));
        note(&mut rt, 0);
        press(&mut rt, Key::Text("!".into()));

        assert!(rt.state.editor.flush());
        assert_eq!(fs::read_to_string(&first).unwrap(), "One\nA second lin!e");
        assert_eq!(fs::read_to_string(&second).unwrap(), "Other note");

        let primary = Mods::CMD
            | if cfg!(target_os = "macos") {
                Mods::LOGO
            } else {
                Mods::CTRL
            };
        rt.key(KeyEvent {
            key: Key::Text("z".into()),
            mods: primary,
        });
        rt.frame(FRAME);
        assert!(rt.state.editor.flush());
        assert_eq!(fs::read_to_string(first).unwrap(), "One\nA second line");
        assert_eq!(fs::read_to_string(second).unwrap(), "Other note");
    }

    #[test]
    fn switching_notes_restores_the_scroll_position() {
        let dir = tempfile::tempdir().unwrap();
        let lines: String = (0..100).map(|i| format!("Line {i}\n")).collect();
        fs::write(dir.path().join("tab1.md"), lines).unwrap();
        let mut rt = runtime(dir.path());
        let editor_top = |rt: &Runtime<State>| {
            rt.elements()
                .into_iter()
                .find(|el| el.path.ends_with("/note-edit-0/input"))
                .unwrap()
                .rect[1]
        };
        let viewport = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(SCROLL_KEY))
            .unwrap()
            .rect;
        let before = editor_top(&rt);
        rt.set_wheel_glide(false);
        rt.wheel(viewport[0] + 36.0, viewport[1] + 48.0, -1000.0);
        rt.frame(FRAME);
        let scrolled = editor_top(&rt);
        assert!(scrolled < before - 100.0);

        note(&mut rt, 1);
        note(&mut rt, 0);
        // Stable scroll viewport restores saved scroll on the very first frame.
        assert!((editor_top(&rt) - scrolled).abs() <= 1.0);
    }

    #[test]
    fn switching_notes_never_leaves_exiting_ghost_even_on_animated_commit() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("tab1.md"), "First note\nline 2").unwrap();
        fs::write(dir.path().join("tab2.md"), "Second note\nline 2").unwrap();
        let mut rt = runtime(dir.path());

        for tab in [1, 0, 1, 0] {
            rt.update(move |s, tx| {
                tx.animated();
                s.editor.select(tab);
                s.editor.focus(tx);
            });
            rt.frame(FRAME);
            let fields: Vec<_> = rt
                .elements()
                .into_iter()
                .filter(|el| el.path.contains("/note-edit-") && el.path.ends_with("/input"))
                .collect();
            assert_eq!(fields.len(), 1, "previous note leaked as exiting ghost");
            assert!(fields[0].path.ends_with(&format!("note-edit-{tab}/input")));
            assert!(!fields[0].exiting && fields[0].opacity == 1.0 && fields[0].focused);
        }
    }

    #[test]
    fn failed_reload_on_dirty_note_never_locks_editor_or_close() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tab1.md");
        fs::write(&file, "original").unwrap();
        let mut rt = runtime(dir.path());

        // Trigger a save conflict first.
        fs::write(&file, "updated elsewhere").unwrap();
        press(&mut rt, Key::Text("local edit ".into()));
        assert!(matches!(rt.request_close(), CloseResponse::Defer));
        rt.frame(FRAME);
        assert_eq!(rt.state.editor.status(), "Check note");
        assert!(rt.state.editor.has_error(0));

        // Corrupt the on-disk file so reload fails after the user confirms discard.
        fs::write(&file, [0xff, 0xfe]).unwrap();
        rt.click_by_role("button", "Reload");
        rt.frame(FRAME);
        rt.click_by_role("button", "Discard edits and reload");
        rt.update(|s, _| s.editor.wait_for_replies());
        rt.frame(FRAME);

        // Editor must stay editable (not permanently read-only) and close must not deadlock.
        assert!(!rt.state.editor.drafts[0].read_only());
        assert_eq!(rt.state.editor.status(), "Check note");
        assert!(matches!(rt.request_close(), CloseResponse::Close));
        assert!(rt.state.editor.flush());

        // Fixing the file on disk lets a single Reload click recover cleanly.
        fs::write(&file, "recovered").unwrap();
        rt.click_by_role("button", "Reload");
        rt.update(|s, _| s.editor.wait_for_replies());
        rt.frame(FRAME);
        assert_eq!(rt.state.editor.drafts[0].edit.text, "recovered");
        assert_eq!(rt.state.editor.status(), "Saved");
        assert!(!rt.state.editor.has_error(0));
    }

    #[test]
    fn save_now_dispatches_non_blocking_background_save_and_wakes_ui() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tab1.md");
        let mut rt = runtime(dir.path());

        press(&mut rt, Key::Text("instant save".into()));
        assert!(rt.state.editor.is_dirty(0));
        rt.update(|s, _| s.editor.save_now());
        rt.update(|s, _| s.editor.wait_for_replies());
        rt.frame(FRAME);

        assert!(!rt.state.editor.is_dirty(0));
        assert_eq!(rt.state.editor.status(), "Saved");
        assert_eq!(fs::read_to_string(&file).unwrap(), "instant save");
    }

    #[test]
    fn switching_all_seven_notes_and_returning_from_chat_preserves_state() {
        let dir = tempfile::tempdir().unwrap();
        let long_note: String = (0..100).map(|i| format!("Row {i}\n")).collect();
        fs::write(dir.path().join("tab1.md"), &long_note).unwrap();
        let mut rt = runtime(dir.path());

        let viewport = rt
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(SCROLL_KEY))
            .unwrap()
            .rect;
        rt.set_wheel_glide(false);
        rt.wheel(viewport[0] + 36.0, viewport[1] + 48.0, -900.0);
        rt.frame(FRAME);
        let editor_top = |rt: &Runtime<State>| {
            rt.elements()
                .into_iter()
                .find(|el| el.path.ends_with("/note-edit-0/input"))
                .unwrap()
                .rect[1]
        };
        let scrolled = editor_top(&rt);

        // Edit tabs 1..=6 and verify each tab switches cleanly without ghosts.
        for tab in 1..7 {
            note(&mut rt, tab);
            press(&mut rt, Key::Text(format!("Tab {tab}")));
            let fields: Vec<_> = rt
                .elements()
                .into_iter()
                .filter(|el| el.path.contains("/note-edit-") && el.path.ends_with("/input"))
                .collect();
            assert_eq!(fields.len(), 1);
            assert!(fields[0].path.ends_with(&format!("note-edit-{tab}/input")));
            assert!(!fields[0].exiting && fields[0].focused);
        }

        // Return to tab 0, leave to Chat while background save finishes, then come back.
        note(&mut rt, 0);
        assert!((editor_top(&rt) - scrolled).abs() <= 1.0);
        rt.update(|s, tx| s.browse(tx));
        rt.frame(FRAME);
        rt.update(|s, _| s.editor.wait_for_replies());
        rt.frame(FRAME);

        note(&mut rt, 0);
        assert!((editor_top(&rt) - scrolled).abs() <= 1.0);
        assert!(rt.state.editor.flush());
        for tab in 1..7 {
            assert_eq!(
                fs::read_to_string(dir.path().join(format!("tab{}.md", tab + 1))).unwrap(),
                format!("Tab {tab}")
            );
        }
    }

    #[test]
    fn push_wakeup_delivers_save_completion_without_polling() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tab1.md");
        let mut rt = runtime(dir.path());
        assert!(rt.state.editor.notify.get().is_some());

        press(&mut rt, Key::Text("push-saved".into()));
        // Trigger save via blur/switch and verify worker pushes reply via AppHandle.
        note(&mut rt, 1);
        let deadline = Instant::now() + Duration::from_secs(3);
        while rt.state.editor.is_dirty(0) && Instant::now() < deadline {
            rt.frame(FRAME);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!rt.state.editor.is_dirty(0));
        assert_eq!(fs::read_to_string(&file).unwrap(), "push-saved");
    }

    #[test]
    fn a_save_conflict_preserves_both_versions_until_reload_is_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tab1.md");
        fs::write(&file, "original").unwrap();
        let mut rt = runtime(dir.path());
        fs::write(&file, "updated elsewhere").unwrap();
        press(&mut rt, Key::Text("Keep my draft: ".into()));

        assert!(matches!(rt.request_close(), CloseResponse::Defer));
        rt.frame(FRAME);
        assert_eq!(
            rt.state.editor.drafts[0].edit.text,
            "Keep my draft: original"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "updated elsewhere");
        assert_eq!(rt.state.editor.status(), "Check note");

        rt.click_by_role("button", "Reload");
        rt.frame(FRAME);
        assert_eq!(
            rt.state.editor.drafts[0].edit.text,
            "Keep my draft: original"
        );
        rt.click_by_role("button", "Discard edits and reload");
        rt.update(|s, _| s.editor.wait_for_replies());
        rt.frame(FRAME);
        assert_eq!(rt.state.editor.drafts[0].edit.text, "updated elsewhere");
        assert_eq!(rt.state.editor.status(), "Saved");
    }
}
