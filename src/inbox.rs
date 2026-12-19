//! Notifications carry counts only. No clipboard data crosses the system notification boundary.
use crate::{State, platform};
use feral::board::Item;
use rune::{AppHandle, Tx};
use rune_notify::{Identity, Notification};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::mpsc,
};

const ID: &str = "feral.messages";

enum Job {
    Notify(usize),
    PersistMuted {
        path: PathBuf,
        muted: bool,
        handle: AppHandle<State>,
    },
}

pub struct Inbox {
    pub unread: HashSet<String>,
    pub focused: bool,
    pub muted: bool,
    path: PathBuf,
    sender: Option<mpsc::Sender<Job>>,
}

impl Inbox {
    pub fn new(dir: &Path, isolated: bool) -> Self {
        let path = dir.join("muted");
        Self {
            unread: HashSet::new(),
            focused: false,
            muted: path.is_file(),
            path,
            sender: (!isolated).then(notifier),
        }
    }

    fn deliver(&self) {
        if let Some(tx) = &self.sender {
            let count = if self.muted { 0 } else { self.unread.len() };
            let _ = tx.send(Job::Notify(count));
        }
    }

    pub fn reconcile(&mut self, old: &[Item], items: &[Item], reading: bool) -> bool {
        let before = self.unread.len();
        self.unread
            .retain(|id| !reading && items.iter().any(|i| i.id == *id));
        let mut arrived = false;
        if !reading {
            for item in items
                .iter()
                .filter(|i| !i.outgoing && !old.iter().any(|o| o.id == i.id))
            {
                arrived |= self.unread.insert(item.id.clone());
            }
        }
        let changed = arrived || self.unread.len() != before;
        if changed && (!self.focused || self.unread.is_empty()) && !self.muted {
            self.deliver();
        }
        changed
    }
}

fn persist_muted(path: &Path, muted: bool) -> io::Result<()> {
    if muted {
        std::fs::write(path, b"")
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

fn notifier() -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for job in rx {
            match job {
                Job::Notify(0) => rune_notify::remove(&[ID]),
                Job::Notify(count) => {
                    let title = if count == 1 {
                        "New drop".into()
                    } else {
                        format!("{count} new drops")
                    };
                    rune_notify::post(&Notification::new(ID, title).body("Open Feral to view."));
                }
                Job::PersistMuted {
                    path,
                    muted,
                    handle,
                } => {
                    if persist_muted(&path, muted).is_err() {
                        handle.update(move |s, tx| {
                            if s.inbox.muted == muted {
                                s.inbox.muted = !muted;
                            }
                            s.alert("Could not save your notification setting.", tx);
                        });
                    }
                }
            }
        }
    });
    tx
}

pub fn install(app: AppHandle<State>) {
    rune_notify::prepare();
    let _ = rune_notify::register(&Identity::new(platform::APP_ID, "Feral").icon_name("feral"));
    rune_notify::on_click(move |click| {
        let token = click.activation_token().map(str::to_owned);
        app.update(move |s, tx| {
            s.browse(tx);
            if let Some(token) = token {
                s.handle.activate(token)
            } else {
                s.handle.open()
            }
        });
    });
}

impl State {
    pub fn notifications(&mut self, tx: &mut Tx) {
        let muted = !self.inbox.muted;
        if self.isolated {
            if persist_muted(&self.inbox.path, muted).is_err() {
                return self.alert("Could not save your notification setting.", tx);
            }
            self.inbox.muted = muted;
            return;
        }
        self.inbox.muted = muted;
        if let Some(sender) = &self.inbox.sender {
            let _ = sender.send(Job::PersistMuted {
                path: self.inbox.path.clone(),
                muted,
                handle: self.handle.clone(),
            });
        } else if persist_muted(&self.inbox.path, muted).is_err() {
            self.inbox.muted = !muted;
            return self.alert("Could not save your notification setting.", tx);
        }
        if muted {
            self.inbox.deliver();
        } else {
            rune_notify::request_permission(|_| {});
        }
    }

    pub fn read_messages(&mut self) {
        if self.inbox.unread.is_empty() {
            return;
        }
        self.inbox.unread.clear();
        self.inbox.deliver();
    }

    pub fn update_tray(&self) {
        if let Some(tray) = &self.tray {
            tray.set_menu(platform::menu(Some(self)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::slice;

    fn next_count(events: &mpsc::Receiver<Job>) -> usize {
        match events.try_recv().unwrap() {
            Job::Notify(count) => count,
            Job::PersistMuted { .. } => panic!("expected notification count"),
        }
    }

    #[test]
    fn only_new_incoming_messages_notify_and_reading_clears_the_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut inbox = Inbox::new(dir.path(), true);
        let (sender, events) = mpsc::channel();
        inbox.sender = Some(sender);
        let item = |name: &str, outgoing| Item {
            id: name.to_string(),
            outgoing,
            is_image: false,
            created: 0,
            preview: "private content".into(),
        };
        let local = item("this", true);
        let first = item("other", false);
        let second = item("later", false);
        assert!(!inbox.reconcile(&[], slice::from_ref(&local), false));
        assert!(events.try_recv().is_err());
        assert!(inbox.reconcile(slice::from_ref(&local), slice::from_ref(&first), false));
        assert_eq!(next_count(&events), 1);
        assert!(!inbox.reconcile(slice::from_ref(&first), slice::from_ref(&first), false));
        assert!(events.try_recv().is_err());
        let both = [first.clone(), second.clone()];
        assert!(inbox.reconcile(slice::from_ref(&first), &both, false));
        assert_eq!(next_count(&events), 2);
        assert!(inbox.reconcile(&both, slice::from_ref(&second), false));
        assert_eq!(next_count(&events), 1);
        inbox.focused = true;
        assert!(inbox.reconcile(slice::from_ref(&second), &both, true));
        assert!(inbox.unread.is_empty());
        assert_eq!(next_count(&events), 0);
        inbox.focused = false;
        inbox.muted = true;
        assert!(inbox.reconcile(&[], &both, false));
        assert_eq!(inbox.unread.len(), 2);
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn unmuting_ignores_already_removed_marker_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("muted");
        persist_muted(&path, true).unwrap();
        assert!(path.is_file());
        std::fs::remove_file(&path).unwrap();
        // Removing an already-deleted marker must succeed cleanly without NotFound error.
        persist_muted(&path, false).unwrap();
        assert!(!path.exists());
    }
}
