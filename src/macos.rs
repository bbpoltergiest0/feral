use crate::{Page, State};
use rune::{AppHandle, Shortcut, ShortcutError, ShortcutId};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULTS: [&str; 2] = ["super+comma", "super+period"];

pub struct ShortcutSettings {
    path: PathBuf,
    pub keys: [Option<Shortcut>; 2],
    ids: [Option<ShortcutId>; 2],
}

impl ShortcutSettings {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("shortcuts");
        let saved = std::fs::read_to_string(&path).unwrap_or_default();
        let keys = std::array::from_fn(|i| match saved.lines().nth(i) {
            Some("off") => None,
            line => line
                .and_then(|s| s.parse::<Shortcut>().ok())
                .filter(|s| s.require_modifier().is_ok())
                .or_else(|| Some(DEFAULTS[i].parse().expect("valid Feral shortcut"))),
        });
        Self {
            path,
            keys,
            ids: [None, None],
        }
    }

    pub fn active(&self, index: usize) -> bool {
        self.ids[index].is_some()
    }

    pub fn activate(&mut self, app: &AppHandle<State>) -> Result<(), String> {
        let mut failure = None;
        for i in 0..2 {
            if self.ids[i].is_none()
                && let Some(key) = self.keys[i].clone()
            {
                match register(app, i, key) {
                    Ok(id) => self.ids[i] = Some(id),
                    Err(e) => failure = Some(e),
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    pub fn suspend(&mut self, app: &AppHandle<State>, i: usize) -> Result<(), String> {
        if let Some(id) = self.ids[i] {
            app.unregister_shortcut(id).map_err(|e| e.to_string())?;
            self.ids[i] = None;
        }
        Ok(())
    }

    pub fn set(
        &mut self,
        app: &AppHandle<State>,
        i: usize,
        key: Option<Shortcut>,
    ) -> Result<(), String> {
        if key.is_some() && self.keys[1 - i] == key {
            return Err("Choose a different shortcut for each action.".into());
        }
        self.suspend(app, i)?;
        let new_id = key.clone().map(|k| register(app, i, k)).transpose()?;
        let mut next = self.keys.clone();
        next[i] = key;
        let result = (|| -> std::io::Result<()> {
            let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            for binding in &next {
                match binding {
                    Some(k) => writeln!(file, "{k}")?,
                    None => writeln!(file, "off")?,
                }
            }
            file.persist(&self.path)?;
            Ok(())
        })();
        if let Err(e) = result {
            if let Some(id) = new_id {
                let _ = app.unregister_shortcut(id);
            }
            return Err(format!("Could not save your shortcut. {e}"));
        }
        self.keys = next;
        self.ids[i] = new_id;
        Ok(())
    }
}

fn register(app: &AppHandle<State>, index: usize, key: Shortcut) -> Result<ShortcutId, String> {
    key.require_modifier().map_err(|e| e.to_string())?;
    let probe = key.clone();
    app.register_shortcut(key, move |s, tx| {
        s.show(if index == 0 { Page::Note } else { Page::Feed }, tx);
    })
    .map_err(|e| {
        if matches!(e, ShortcutError::Conflict)
            && let Some(owner) = app.shortcut_owner(&probe)
        {
            return format!("{} is already used by {owner}.", probe.menu_display());
        }
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_shortcuts_round_trip_without_registering() {
        let dir = tempfile::tempdir().unwrap();
        let defaults = ShortcutSettings::load(dir.path());
        assert_eq!(defaults.keys[0].as_ref().unwrap().menu_display(), "⌘,");
        assert_eq!(defaults.keys[1].as_ref().unwrap().menu_display(), "⌘.");
        std::fs::write(dir.path().join("shortcuts"), "off\nsuper+period\n").unwrap();
        let custom = ShortcutSettings::load(dir.path());
        assert!(custom.keys[0].is_none());
        assert_eq!(custom.keys[1], defaults.keys[1]);
    }
}
