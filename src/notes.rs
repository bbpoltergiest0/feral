use std::fs::{DirBuilder, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use tempfile::NamedTempFile;

const TAB_COUNT: usize = 7;
pub const MAX_NOTE_BYTES: usize = 1024 * 1024;
const SIZE_LIMIT_ERROR: &str = "note exceeds the 1 MiB size limit";

pub struct Note {
    pub text: String,
    pub error: Option<String>,
}

#[derive(PartialEq, Eq)]
enum Snapshot {
    Missing,
    Present(String),
}

impl Snapshot {
    fn read(path: &Path) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let file = match open(path, flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(Self::Missing),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        if metadata.len() > MAX_NOTE_BYTES as u64 {
            return Err(io::Error::other(SIZE_LIMIT_ERROR));
        }

        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_NOTE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_NOTE_BYTES {
            return Err(io::Error::other(SIZE_LIMIT_ERROR));
        }
        let text = String::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self::Present(text))
    }

    fn text(&self) -> &str {
        match self {
            Self::Missing => "",
            Self::Present(text) => text,
        }
    }
}

pub struct Notes {
    dir: PathBuf,
    snapshots: [Option<Snapshot>; TAB_COUNT],
}

impl Notes {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            snapshots: Default::default(),
        }
    }

    pub fn load(&mut self) -> Vec<Note> {
        (0..TAB_COUNT)
            .map(|tab| {
                self.reload(tab).unwrap_or_else(|error| Note {
                    text: String::new(),
                    error: Some(error),
                })
            })
            .collect()
    }

    pub fn reload(&mut self, tab: usize) -> Result<Note, String> {
        let snapshot = self.snapshots.get_mut(tab).ok_or("Invalid note tab")?;
        let filename = format!("tab{}.md", tab + 1);
        match Snapshot::read(&self.dir.join(&filename)) {
            Ok(on_disk) => {
                let text = on_disk.text().to_owned();
                *snapshot = Some(on_disk);
                Ok(Note { text, error: None })
            }
            Err(error) => {
                *snapshot = None;
                Err(format!("Could not read {filename}: {error}"))
            }
        }
    }

    pub fn save(&mut self, tab: usize, text: String) -> Result<(), String> {
        let snapshot = self.snapshots.get_mut(tab).ok_or("Invalid note tab")?;
        let expected = snapshot
            .as_ref()
            .ok_or("Load the note successfully before editing it.")?;
        if expected.text() == text {
            return Ok(());
        }

        let filename = format!("tab{}.md", tab + 1);
        let path = self.dir.join(&filename);
        let save_error = |error| format!("Could not save {filename}: {error}");
        let changed = || format!("{filename} changed on disk. Reload it before saving.");
        if text.len() > MAX_NOTE_BYTES {
            return Err(save_error(io::Error::other(SIZE_LIMIT_ERROR)));
        }

        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(save_error)?;
        let mut staged = NamedTempFile::new_in(&self.dir).map_err(save_error)?;
        staged.write_all(text.as_bytes()).map_err(save_error)?;
        staged.as_file().sync_all().map_err(save_error)?;

        // Check for external edits after staging to keep the interval before
        // replacement short. Older versions of the app do not share a lock.
        if Snapshot::read(&path).map_err(save_error)? != *expected {
            return Err(changed());
        }
        let saved = if *expected == Snapshot::Missing {
            staged.persist_noclobber(&path)
        } else {
            staged.persist(&path)
        };
        saved.map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                changed()
            } else {
                save_error(error.error)
            }
        })?;
        sync_dir(&self.dir).map_err(save_error)?;

        *snapshot = Some(Snapshot::Present(text));
        Ok(())
    }
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let fd = open(dir, flags, Mode::empty()).map_err(io::Error::from)?;
    match File::from(fd).sync_all() {
        Ok(()) => Ok(()),
        // Some virtual/network filesystems do not support fsync on directory fds.
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};

    #[test]
    fn loads_existing_notes_and_saves_exact_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tab7.md");
        let original = "a\u{301}\u{323}\r\n";
        let edited = "a\u{323}\u{301}\r\n";
        fs::write(&path, original).unwrap();
        let mut notes = Notes::new(dir.path().into());

        let loaded = notes.load();
        assert_eq!(loaded.len(), 7);
        assert_eq!(loaded[6].text, original);
        assert_eq!(loaded[0].text, "");
        assert!(loaded[0].error.is_none());

        notes.save(6, edited.into()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), edited.as_bytes());
        let saved = fs::metadata(&path).unwrap();
        assert_eq!(saved.mode() & 0o077, 0);
        notes.save(6, edited.into()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), saved.ino());
        notes.save(0, String::new()).unwrap();
        assert!(!dir.path().join("tab1.md").exists());
    }

    #[test]
    fn isolates_unreadable_or_indirect_notes() {
        let dir = tempfile::tempdir().unwrap();
        let invalid = dir.path().join("tab1.md");
        let indirect = dir.path().join("tab2.md");
        fs::write(&invalid, [0xff]).unwrap();
        symlink(&invalid, &indirect).unwrap();
        let mut notes = Notes::new(dir.path().into());

        let loaded = notes.load();
        assert!(loaded[0].error.is_some());
        assert!(loaded[1].error.is_some());
        assert!(loaded[2].error.is_none());
        assert!(notes.save(0, "edit".into()).is_err());
        assert!(notes.save(1, "edit".into()).is_err());
        notes.save(2, "independent note".into()).unwrap();
        assert_eq!(fs::read(invalid).unwrap(), [0xff]);
        assert!(fs::symlink_metadata(indirect).unwrap().is_symlink());
    }

    #[test]
    fn preserves_notes_created_or_updated_externally() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("tab1.md");
        let second = dir.path().join("tab2.md");
        fs::write(&first, "original").unwrap();
        let mut notes = Notes::new(dir.path().into());
        notes.load();

        fs::write(&first, "edited elsewhere").unwrap();
        fs::write(&second, "created elsewhere").unwrap();
        assert!(
            notes
                .save(0, "my edit".into())
                .unwrap_err()
                .contains("changed")
        );
        assert!(
            notes
                .save(1, "my note".into())
                .unwrap_err()
                .contains("changed")
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "edited elsewhere");
        assert_eq!(fs::read_to_string(second).unwrap(), "created elsewhere");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

        assert_eq!(notes.reload(0).unwrap().text, "edited elsewhere");
        notes.save(0, "edit after reload".into()).unwrap();
        assert_eq!(fs::read_to_string(first).unwrap(), "edit after reload");
        assert!(
            notes
                .save(1, "unreloaded edit".into())
                .unwrap_err()
                .contains("changed")
        );
        assert!(notes.reload(7).is_err());
    }

    #[test]
    fn enforces_max_note_size_on_load_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let oversized = vec![b'a'; MAX_NOTE_BYTES + 1];
        fs::write(dir.path().join("tab1.md"), &oversized).unwrap();
        fs::write(dir.path().join("tab2.md"), "healthy").unwrap();
        let mut notes = Notes::new(dir.path().into());

        let loaded = notes.load();
        assert!(
            loaded[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("1 MiB"))
        );
        assert!(loaded[0].text.is_empty());
        assert!(loaded[1].error.is_none());
        assert_eq!(loaded[1].text, "healthy");

        let err = notes.save(1, "b".repeat(MAX_NOTE_BYTES + 1)).unwrap_err();
        assert!(err.contains("1 MiB"));
        assert_eq!(
            fs::read_to_string(dir.path().join("tab2.md")).unwrap(),
            "healthy"
        );

        let exact = "c".repeat(MAX_NOTE_BYTES);
        notes.save(2, exact.clone()).unwrap();
        assert_eq!(notes.reload(2).unwrap().text, exact);
    }
}
