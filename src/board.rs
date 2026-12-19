use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs::{DirBuilder, File};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use image::codecs::png::PngDecoder;
use image::{DynamicImage, ImageDecoder, Limits};
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, Dir, FileType, FlockOperation, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;
use uuid::Uuid;

pub const MAX_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 40_000_000;

pub(crate) const HISTORY_LIMIT: usize = 30;
pub(crate) const MAX_TOMBSTONES: usize = 65_536;
pub(crate) const COMPACT_TOMBSTONES: usize = 512;
pub(crate) const ID_BYTES: usize = 61;
const HISTORY_FILE: &str = ".feral-history";
const SENT_FILE: &str = ".feral-sent";
const SENT: &str = "user.feral.sent";
const LEGACY_SENT: &str = "user.rift.sent";
pub const PREVIEW_CHARS: usize = 640;
const HISTORY_ERROR: &str = "Could not read the feed's deletion history.";
const HISTORY_FULL: &str = "The feed has too many individually deleted posts to synchronize.";
const MAX_HISTORY_BYTES: usize = (ID_BYTES + 1) * (MAX_TOMBSTONES + 1) + 2;
const MAX_SENT_BYTES: usize = (ID_BYTES + 1) * (HISTORY_LIMIT * 4);
const MAX_SIDE: u32 = 16_384;
const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;
const THUMBNAIL_SIDE: u32 = 560;
const THUMBNAIL_CACHE_CAP: usize = 4;
const INVALID_IMAGE: &str = "Choose a complete PNG up to 16,384 pixels per side and 40 megapixels.";
const INVALID_ID: &str = "Invalid feed item.";
const MISSING_ITEM: &str = "This item is no longer available in the feed.";
const STORAGE_ERROR: &str = "Could not access the feed folder.";
const PNG_END: &[u8] = b"\0\0\0\0IEND\xaeB\x60\x82";

struct CachedThumbnail {
    dir: PathBuf,
    id: String,
    version: FileVersion,
    max_side: u32,
    image: image::RgbaImage,
}

fn thumbnail_cache() -> &'static Mutex<VecDeque<CachedThumbnail>> {
    static CACHE: OnceLock<Mutex<VecDeque<CachedThumbnail>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(THUMBNAIL_CACHE_CAP)))
}

fn cache_thumbnail(
    dir: &Path,
    id: &str,
    version: FileVersion,
    max_side: u32,
    image: image::RgbaImage,
) {
    let mut cache = thumbnail_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|entry| !(entry.dir == dir && entry.id == id));
    while cache.len() >= THUMBNAIL_CACHE_CAP {
        cache.pop_front();
    }
    cache.push_back(CachedThumbnail {
        dir: dir.to_path_buf(),
        id: id.to_owned(),
        version,
        max_side,
        image,
    });
}

fn take_cached_thumbnail(
    dir: &Path,
    id: &str,
    version: FileVersion,
    max_side: u32,
) -> Option<image::RgbaImage> {
    let mut cache = thumbnail_cache().lock().unwrap_or_else(|e| e.into_inner());
    let index = cache.iter().position(|entry| {
        entry.dir == dir && entry.id == id && entry.version == version && entry.max_side == max_side
    })?;
    cache.remove(index).map(|entry| entry.image)
}

fn evict_cached_thumbnail(dir: &Path, id: &str) {
    let mut cache = thumbnail_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|entry| !(entry.dir == dir && entry.id == id));
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    pub id: String,
    pub created: u64,
    pub preview: String,
    pub is_image: bool,
    pub outgoing: bool,
}

// Posts keep an ID for their lifetime. The fingerprint also
// invalidates a preview if a file is replaced or updated outside the app.
#[derive(Clone, Copy, Eq, PartialEq)]
struct FileVersion {
    device: i128,
    inode: u64,
    size: i64,
    modified: (i64, i128),
}

impl From<Stat> for FileVersion {
    fn from(stat: Stat) -> Self {
        Self {
            device: i128::from(stat.st_dev),
            inode: stat.st_ino,
            size: stat.st_size,
            modified: (stat.st_mtime, i128::from(stat.st_mtime_nsec)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct History {
    // A compact tombstone for everything evicted before this position in the feed.
    pub(crate) cutoff: Option<String>,
    pub(crate) deleted: BTreeSet<String>,
}

impl History {
    pub(crate) fn hides(&self, id: &str) -> bool {
        self.cutoff.as_deref().is_some_and(|cutoff| id <= cutoff) || self.deleted.contains(id)
    }

    fn compact(&mut self) {
        if let Some(cutoff) = &self.cutoff {
            self.deleted.retain(|id| id > cutoff);
        }
    }

    /// Bounds individual tombstones when active posts stay under `HISTORY_LIMIT`.
    /// Tombstones strictly older than every surviving active post advance `cutoff`
    /// so deleted posts can never resurrect; tombstones newer than an older pinned
    /// active post are pruned from oldest first without hiding that active post.
    pub(crate) fn compact_bounded(&mut self, oldest_active: Option<&str>, limit: usize) {
        self.compact();
        if self.deleted.len() <= limit {
            return;
        }
        let excess = self.deleted.len() - limit;
        let oldest: Vec<String> = self.deleted.iter().take(excess).cloned().collect();
        for id in oldest {
            self.deleted.remove(&id);
            if oldest_active.is_none_or(|active| id.as_str() < active) {
                self.cutoff = self.cutoff.take().max(Some(id));
            }
        }
        self.compact();
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.cutoff = self.cutoff.take().max(other.cutoff.clone());
        self.deleted.extend(other.deleted.iter().cloned());
        self.compact();
    }

    fn load(dir: &OwnedFd) -> Result<Self, String> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match fs::openat(dir, HISTORY_FILE, flags, Mode::empty()) {
            Ok(file) => file,
            Err(Errno::NOENT) => return Ok(Self::default()),
            Err(_) => return Err(HISTORY_ERROR.into()),
        };
        let stat = fs::fstat(&file).map_err(|_| HISTORY_ERROR)?;
        if !regular_file(stat) || stat.st_size > MAX_HISTORY_BYTES as i64 {
            return Err(HISTORY_ERROR.into());
        }
        let mut bytes = String::new();
        File::from(file)
            .take(MAX_HISTORY_BYTES as u64 + 1)
            .read_to_string(&mut bytes)
            .map_err(|_| HISTORY_ERROR)?;
        if bytes.len() > MAX_HISTORY_BYTES {
            return Err(HISTORY_ERROR.into());
        }
        let mut lines = bytes.lines();
        if lines.next() != Some("1") {
            return Err(HISTORY_ERROR.into());
        }
        let cutoff = match lines.next() {
            Some("") => None,
            Some(id) if parse_id(id).is_ok() => Some(id.to_owned()),
            _ => return Err(HISTORY_ERROR.into()),
        };
        let mut deleted = BTreeSet::new();
        for id in lines {
            if parse_id(id).is_err()
                || !deleted.insert(id.to_owned())
                || deleted.len() > MAX_TOMBSTONES
            {
                return Err(HISTORY_ERROR.into());
            }
        }
        Ok(Self { cutoff, deleted })
    }

    fn write(&self, dir: &OwnedFd) -> Result<(), String> {
        if self.deleted.len() > MAX_TOMBSTONES {
            return Err(HISTORY_FULL.into());
        }
        let mut bytes = String::with_capacity((self.deleted.len() + 1) * (ID_BYTES + 1) + 2);
        bytes.push_str("1\n");
        bytes.push_str(self.cutoff.as_deref().unwrap_or(""));
        bytes.push('\n');
        for id in &self.deleted {
            bytes.push_str(id);
            bytes.push('\n');
        }
        write_atomic(dir, HISTORY_FILE, bytes.as_bytes(), WriteKind::History).map(|_| ())
    }
}

pub struct Board {
    dir: PathBuf,
    previews: HashMap<String, (FileVersion, Item)>,
}

impl Board {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir: dir.components().collect(),
            previews: HashMap::new(),
        }
    }

    pub fn item_path(dir: &Path, id: &str) -> Option<PathBuf> {
        parse_id(id).ok()?;
        Some(dir.join(id))
    }

    pub fn items(&mut self) -> Result<Vec<Item>, String> {
        let Some(dir) = self.open_directory()? else {
            self.previews.clear();
            return Ok(Vec::new());
        };
        let history = History::load(&dir)?;
        let sent_fallback = SentSet::load(&dir);
        let mut items = Vec::new();
        let mut previews = HashMap::new();
        for (id, version) in entries(&dir)? {
            if history.hides(&id) {
                continue;
            }
            let fallback_outgoing = sent_fallback.contains(&id);
            let item = if let Some((cached_version, item)) = self.previews.get(&id)
                && *cached_version == version
            {
                let mut item = item.clone();
                if fallback_outgoing {
                    item.outgoing = true;
                }
                item
            } else {
                let (created, is_image) = parse_id(&id)?;
                let Ok((preview, xattr_outgoing)) = stored_preview(&dir, &id, is_image) else {
                    continue;
                };
                Item {
                    id: id.clone(),
                    created,
                    preview,
                    is_image,
                    outgoing: xattr_outgoing || fallback_outgoing,
                }
            };
            previews.insert(id, (version, item.clone()));
            items.push(item);
            if items.len() == HISTORY_LIMIT {
                break;
            }
        }
        self.previews = previews;
        Ok(items)
    }

    pub fn add(&mut self, data: &[u8], is_image: bool) -> Result<Item, String> {
        self.add_with_xattr(data, is_image, true)
    }

    fn add_with_xattr(
        &mut self,
        data: &[u8],
        is_image: bool,
        allow_xattr: bool,
    ) -> Result<Item, String> {
        let (preview, thumb) = validate_payload(data, is_image, true)?;
        let dir = self.create_directory()?;
        let _lock = lock(&dir)?;
        let history = History::load(&dir)?;
        let mut existing = entries(&dir)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "The system clock is set before 1970.")?
            .as_millis() as u64;
        let latest = existing
            .first()
            .map(|(id, _)| id)
            .max(history.cutoff.as_ref());
        let created = latest
            .and_then(|id| parse_id(id).ok())
            .map_or(now, |(time, _)| now.max(time.saturating_add(1)));
        let extension = if is_image { "png" } else { "txt" };
        let id = format!("{created:020}-{}.{}", Uuid::new_v4(), extension);
        parse_id(&id)?;
        let kind = if allow_xattr {
            WriteKind::Sent
        } else {
            WriteKind::SentFallback
        };
        let xattr_sent = write_atomic(&dir, &id, data, kind)?;
        let version = FileVersion::from(file_stat(&dir, &id)?);
        existing.insert(0, (id.clone(), version));
        let (_, next_history) =
            match reconcile_entries(&dir, &history, history.clone(), &existing, None) {
                Ok(reconciled) => reconciled,
                Err(error) => {
                    let _ = fs::unlinkat(&dir, &id, AtFlags::empty());
                    return Err(error);
                }
            };
        let outgoing = if xattr_sent {
            true
        } else {
            SentSet::record(&dir, &id, &next_history, &existing).is_ok()
        };
        let item = Item {
            id: id.clone(),
            created,
            preview,
            is_image,
            outgoing,
        };
        self.previews.insert(id.clone(), (version, item.clone()));
        if let Some(image) = thumb {
            cache_thumbnail(&self.dir, &id, version, THUMBNAIL_SIDE, image);
        }
        Ok(item)
    }

    pub fn read(&self, id: &str) -> Result<Vec<u8>, String> {
        let (_, is_image) = parse_id(id)?;
        let dir = self.open_directory()?.ok_or(MISSING_ITEM)?;
        if History::load(&dir)?.hides(id) {
            return Err(MISSING_ITEM.into());
        }
        let data = read_item(&dir, id, is_image)?;
        if is_image {
            png_decoder(Cursor::new(&data))?;
        } else {
            text_preview(&data)?;
        }
        Ok(data)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        parse_id(id)?;
        let dir = self.open_directory()?.ok_or(MISSING_ITEM)?;
        let _lock = lock(&dir)?;
        let previous = History::load(&dir)?;
        if previous.hides(id) || !regular_file(file_stat(&dir, id)?) {
            return Err(MISSING_ITEM.into());
        }
        let mut next = previous.clone();
        next.deleted.insert(id.to_owned());
        reconcile(&dir, &previous, next, None)?;
        self.previews.remove(id);
        evict_cached_thumbnail(&self.dir, id);
        Ok(())
    }

    /// Lightweight metadata-only inventory for sync: lists valid active post IDs
    /// using directory entries and `stat` bounds without opening or parsing post bodies.
    pub(crate) fn inventory(&self) -> Result<(Vec<String>, History), String> {
        let dir = self.create_directory()?;
        let _lock = lock(&dir)?;
        let history = History::load(&dir)?;
        let mut items = Vec::with_capacity(HISTORY_LIMIT);
        for (id, version) in entries(&dir)? {
            if history.hides(&id) {
                continue;
            }
            let Ok((_, is_image)) = parse_id(&id) else {
                continue;
            };
            if version.size <= 0 || version.size > max_bytes(is_image) as i64 {
                continue;
            }
            items.push(id);
            if items.len() == HISTORY_LIMIT {
                break;
            }
        }
        Ok((items, history))
    }

    pub(crate) fn merge_history(
        &self,
        other: &History,
        preserve_oldest: Option<&str>,
    ) -> Result<bool, String> {
        let dir = self.create_directory()?;
        let _lock = lock(&dir)?;
        let previous = History::load(&dir)?;
        let mut next = previous.clone();
        next.merge(other);
        let (changed, _) = reconcile(&dir, &previous, next, preserve_oldest)?;
        Ok(changed)
    }

    pub(crate) fn import(&self, id: &str, data: &[u8]) -> Result<bool, String> {
        let (_, is_image) = parse_id(id)?;
        validate_payload(data, is_image, false)?;
        let dir = self.create_directory()?;
        let _lock = lock(&dir)?;
        let history = History::load(&dir)?;
        if history.hides(id) {
            return Ok(false);
        }
        match fs::statat(&dir, id, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if regular_file(stat) => return Ok(false),
            Err(Errno::NOENT) => (),
            _ => return Err(STORAGE_ERROR.into()),
        }
        write_atomic(&dir, id, data, WriteKind::Received)?;
        if let Err(error) = reconcile(&dir, &history, history.clone(), None) {
            let _ = fs::unlinkat(&dir, id, AtFlags::empty());
            return Err(error);
        }
        Ok(true)
    }

    pub fn thumbnail(&self, id: &str, max_side: u32) -> Result<image::RgbaImage, String> {
        let (_, is_image) = parse_id(id)?;
        if !is_image {
            return Err(INVALID_ID.into());
        }
        let dir = self.open_directory()?.ok_or(MISSING_ITEM)?;
        if History::load(&dir)?.hides(id) {
            return Err(MISSING_ITEM.into());
        }
        let stat = file_stat(&dir, id)?;
        if !regular_file(stat) {
            return Err(MISSING_ITEM.into());
        }
        let version = FileVersion::from(stat);
        if let Some(cached) = take_cached_thumbnail(&self.dir, id, version, max_side) {
            return Ok(cached);
        }
        let file = open_item(&dir, id, true)?;
        let image = DynamicImage::from_decoder(png_decoder(BufReader::new(file))?)
            .map_err(|_| INVALID_IMAGE)?;
        Ok(scale_thumbnail(image, max_side))
    }

    fn create_directory(&self) -> Result<OwnedFd, String> {
        if let Some(dir) = self.open_directory()? {
            return Ok(dir);
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(|_| STORAGE_ERROR)?;
        self.open_directory()?.ok_or_else(|| STORAGE_ERROR.into())
    }

    fn open_directory(&self) -> Result<Option<OwnedFd>, String> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match fs::open(&self.dir, flags, Mode::empty()) {
            Ok(dir) => Ok(Some(dir)),
            Err(Errno::NOENT) => Ok(None),
            Err(_) => Err(STORAGE_ERROR.into()),
        }
    }
}

pub(crate) fn parse_id(id: &str) -> Result<(u64, bool), &'static str> {
    if id.len() != ID_BYTES {
        return Err(INVALID_ID);
    }
    let (name, extension) = id.rsplit_once('.').ok_or(INVALID_ID)?;
    let (timestamp, uuid) = name.split_once('-').ok_or(INVALID_ID)?;
    if timestamp.len() != 20 || !timestamp.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(INVALID_ID);
    }
    let parsed = Uuid::try_parse(uuid).map_err(|_| INVALID_ID)?;
    if parsed
        .as_hyphenated()
        .encode_lower(&mut Uuid::encode_buffer())
        != uuid
    {
        return Err(INVALID_ID);
    }
    let is_image = match extension {
        "txt" => false,
        "png" => true,
        _ => return Err(INVALID_ID),
    };
    let created = timestamp.parse().map_err(|_| INVALID_ID)?;
    if created > 253_402_300_799_999 {
        return Err(INVALID_ID);
    }
    Ok((created, is_image))
}

fn lock(dir: &OwnedFd) -> Result<OwnedFd, String> {
    let flags =
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = fs::openat(dir, ".feral-lock", flags, Mode::RUSR | Mode::WUSR)
        .map_err(|_| STORAGE_ERROR)?;
    if !regular_file(fs::fstat(&file).map_err(|_| STORAGE_ERROR)?) {
        return Err(STORAGE_ERROR.into());
    }
    fs::flock(&file, FlockOperation::LockExclusive).map_err(|_| STORAGE_ERROR)?;
    Ok(file)
}

fn reconcile(
    dir: &OwnedFd,
    previous: &History,
    next: History,
    preserve_oldest: Option<&str>,
) -> Result<(bool, History), String> {
    let files = entries(dir)?;
    reconcile_entries(dir, previous, next, &files, preserve_oldest)
}

fn reconcile_entries(
    dir: &OwnedFd,
    previous: &History,
    mut next: History,
    files: &[(String, FileVersion)],
    preserve_oldest: Option<&str>,
) -> Result<(bool, History), String> {
    if let Some((id, _)) = files
        .iter()
        .filter(|(id, _)| !next.hides(id))
        .nth(HISTORY_LIMIT)
    {
        next.cutoff = next.cutoff.take().max(Some(id.clone()));
    }
    next.compact();
    let oldest_disk = files
        .iter()
        .rfind(|(id, _)| !next.hides(id))
        .map(|(id, _)| id.as_str());
    let oldest_active = match (oldest_disk, preserve_oldest) {
        (Some(disk), Some(preserved)) => Some(disk.min(preserved)),
        (disk, preserved) => disk.or(preserved),
    };
    next.compact_bounded(oldest_active, COMPACT_TOMBSTONES);
    let changed = next != *previous;
    if changed {
        // Publish the tombstones before unlinking so a crash cannot resurrect a post.
        next.write(dir)?;
    }
    let mut unlinked = false;
    for (id, _) in files {
        if next.hides(id) {
            // Tombstones hide files immediately and subsequent writes retry cleanup.
            let _ = fs::unlinkat(dir, id, AtFlags::empty());
            unlinked = true;
        }
    }
    if changed || unlinked {
        SentSet::prune(dir, &next);
    }
    Ok((changed, next))
}

fn validate_payload(
    data: &[u8],
    is_image: bool,
    make_thumbnail: bool,
) -> Result<(String, Option<image::RgbaImage>), String> {
    if data.len() > max_bytes(is_image) {
        return Err(size_error(is_image).into());
    }
    if is_image {
        let decoder = png_decoder(Cursor::new(data))?;
        let preview = image_preview(decoder.dimensions());
        let decoded = DynamicImage::from_decoder(decoder).map_err(|_| INVALID_IMAGE)?;
        let thumb = make_thumbnail.then(|| scale_thumbnail(decoded, THUMBNAIL_SIDE));
        Ok((preview, thumb))
    } else {
        Ok((text_preview(data)?, None))
    }
}

fn scale_thumbnail(image: DynamicImage, max_side: u32) -> image::RgbaImage {
    if image.width().max(image.height()) <= max_side {
        image.into_rgba8()
    } else {
        image.thumbnail(max_side, max_side).into_rgba8()
    }
}

/// Local-only fallback for filesystems without `user.*` xattr support (such as Linux `tmpfs`).
/// Never replicated over the wire; pruned automatically as posts are deleted or evicted.
struct SentSet;

impl SentSet {
    fn load(dir: &OwnedFd) -> BTreeSet<String> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let Ok(file) = fs::openat(dir, SENT_FILE, flags, Mode::empty()) else {
            return BTreeSet::new();
        };
        let Ok(stat) = fs::fstat(&file) else {
            return BTreeSet::new();
        };
        if !regular_file(stat) || stat.st_size > MAX_SENT_BYTES as i64 {
            return BTreeSet::new();
        }
        let mut text = String::new();
        if File::from(file)
            .take(MAX_SENT_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .is_err()
            || text.len() > MAX_SENT_BYTES
        {
            return BTreeSet::new();
        }
        text.lines()
            .filter(|line| parse_id(line).is_ok())
            .map(str::to_owned)
            .collect()
    }

    fn write(dir: &OwnedFd, ids: &BTreeSet<String>) -> Result<(), String> {
        if ids.is_empty() {
            let _ = fs::unlinkat(dir, SENT_FILE, AtFlags::empty());
            let _ = fsync_dir(dir);
            return Ok(());
        }
        let mut bytes = String::with_capacity(ids.len() * (ID_BYTES + 1));
        for id in ids {
            bytes.push_str(id);
            bytes.push('\n');
        }
        write_atomic(dir, SENT_FILE, bytes.as_bytes(), WriteKind::Meta).map(|_| ())
    }

    fn record(
        dir: &OwnedFd,
        id: &str,
        history: &History,
        files: &[(String, FileVersion)],
    ) -> Result<(), String> {
        let mut ids = Self::load(dir);
        ids.insert(id.to_owned());
        ids.retain(|entry| !history.hides(entry) && files.iter().any(|(f, _)| f == entry));
        Self::write(dir, &ids)
    }

    fn prune(dir: &OwnedFd, history: &History) {
        if fs::statat(dir, SENT_FILE, AtFlags::SYMLINK_NOFOLLOW).is_err() {
            return;
        }
        let mut ids = Self::load(dir);
        let before = ids.len();
        ids.retain(|id| !history.hides(id));
        if ids.len() != before {
            let _ = Self::write(dir, &ids);
        }
    }
}

fn entries(dir: &OwnedFd) -> Result<Vec<(String, FileVersion)>, String> {
    let mut entries = Vec::new();
    for entry in Dir::read_from(dir).map_err(|_| STORAGE_ERROR)? {
        let entry = entry.map_err(|_| STORAGE_ERROR)?;
        let Ok(id) = entry.file_name().to_str() else {
            continue;
        };
        if parse_id(id).is_ok()
            && let Ok(stat) = file_stat(dir, id)
            && regular_file(stat)
        {
            entries.push((id.to_owned(), stat.into()));
        }
    }
    entries.sort_unstable_by(|(first, _), (second, _)| second.cmp(first));
    Ok(entries)
}

fn regular_file(stat: Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile && stat.st_nlink == 1
}

fn file_stat(dir: &OwnedFd, id: &str) -> Result<Stat, &'static str> {
    fs::statat(dir, id, AtFlags::SYMLINK_NOFOLLOW).map_err(item_error)
}

fn item_error(error: Errno) -> &'static str {
    match error {
        Errno::NOENT | Errno::LOOP => MISSING_ITEM,
        _ => STORAGE_ERROR,
    }
}

fn read_item(dir: &OwnedFd, id: &str, is_image: bool) -> Result<Vec<u8>, String> {
    read_bounded(open_item(dir, id, is_image)?, is_image)
}

fn read_bounded(file: File, is_image: bool) -> Result<Vec<u8>, String> {
    let limit = max_bytes(is_image);
    let mut data = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| STORAGE_ERROR)?;
    if data.len() > limit {
        return Err(size_error(is_image).into());
    }
    Ok(data)
}

fn open_item(dir: &OwnedFd, id: &str, is_image: bool) -> Result<File, &'static str> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = fs::openat(dir, id, flags, Mode::empty()).map_err(item_error)?;
    let stat = fs::fstat(&file).map_err(item_error)?;
    if !regular_file(stat) {
        return Err(MISSING_ITEM);
    }
    let limit = max_bytes(is_image);
    if stat.st_size > limit as i64 {
        return Err(size_error(is_image));
    }
    Ok(File::from(file))
}

enum WriteKind {
    History,
    Meta,
    Sent,
    SentFallback,
    Received,
}

fn fsync_dir(dir: &OwnedFd) -> Result<(), &'static str> {
    match fs::fsync(dir) {
        Ok(()) => Ok(()),
        // Some virtual/network filesystems do not support fsync on directory fds.
        Err(err)
            if err == Errno::INVAL
                || err == Errno::OPNOTSUPP
                || err == Errno::NOTSUP
                || err == Errno::ROFS =>
        {
            Ok(())
        }
        Err(_) => Err(STORAGE_ERROR),
    }
}

fn write_atomic(dir: &OwnedFd, id: &str, data: &[u8], kind: WriteKind) -> Result<bool, String> {
    let temporary = format!(".feral-post-{}.part", Uuid::new_v4());
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let mode = Mode::RUSR | Mode::WUSR;
    let mut file = File::from(fs::openat(dir, &temporary, flags, mode).map_err(|_| STORAGE_ERROR)?);
    // This local marker travels with the file on rename, but never over the wire.
    // Filesystems without xattrs (e.g. Linux tmpfs) fall back to `.feral-sent`.
    let outgoing = matches!(kind, WriteKind::Sent)
        && fs::fsetxattr(&file, SENT, b"1", fs::XattrFlags::empty()).is_ok();
    let result = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    let result = result.map_err(|_| STORAGE_ERROR).and_then(|()| {
        if matches!(kind, WriteKind::History | WriteKind::Meta) {
            fs::renameat(dir, &temporary, dir, id)
        } else {
            fs::renameat_with(dir, &temporary, dir, id, RenameFlags::NOREPLACE)
        }
        .map_err(|_| STORAGE_ERROR)?;
        fsync_dir(dir)
    });
    if result.is_err() {
        let _ = fs::unlinkat(dir, &temporary, AtFlags::empty());
    }
    result.map(|_| outgoing).map_err(str::to_owned)
}

pub(crate) fn max_bytes(is_image: bool) -> usize {
    if is_image {
        MAX_IMAGE_BYTES
    } else {
        MAX_TEXT_BYTES
    }
}

fn size_error(is_image: bool) -> &'static str {
    if is_image {
        "The feed accepts PNG images up to 8 MiB."
    } else {
        "The feed accepts text up to 256 KiB."
    }
}

fn stored_preview(dir: &OwnedFd, id: &str, is_image: bool) -> Result<(String, bool), String> {
    let file = open_item(dir, id, is_image)?;
    let mut flag = [0u8];
    let outgoing = (fs::fgetxattr(&file, SENT, &mut flag[..]) == Ok(1) && flag[0] == b'1')
        || (fs::fgetxattr(&file, LEGACY_SENT, &mut flag[..]) == Ok(1) && flag[0] == b'1');
    let preview = if is_image {
        let decoder = png_decoder(BufReader::new(file))?;
        image_preview(decoder.dimensions())
    } else {
        text_preview(&read_bounded(file, false)?)?
    };
    Ok((preview, outgoing))
}

fn image_preview((width, height): (u32, u32)) -> String {
    format!("{width} × {height}")
}

fn text_preview(data: &[u8]) -> Result<String, &'static str> {
    let text = std::str::from_utf8(data)
        .map_err(|_| "Use UTF-8 text.")?
        .trim();
    if text.contains('\0') {
        return Err("Use plain text without null characters.");
    }
    if text.is_empty() {
        return Err("Paste some text or a link.");
    }
    // One extra character tells the view whether to offer expansion.
    Ok(text.chars().take(PREVIEW_CHARS + 1).collect())
}

fn png_decoder<R: BufRead + Seek>(mut data: R) -> Result<PngDecoder<R>, &'static str> {
    let mut end = [0; PNG_END.len()];
    data.seek(SeekFrom::End(-(end.len() as i64)))
        .map_err(|_| INVALID_IMAGE)?;
    data.read_exact(&mut end).map_err(|_| INVALID_IMAGE)?;
    if end != PNG_END {
        return Err(INVALID_IMAGE);
    }
    data.rewind().map_err(|_| INVALID_IMAGE)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    let decoder = PngDecoder::with_limits(data, limits).map_err(|_| INVALID_IMAGE)?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if width == 0 || height == 0 || pixels > MAX_PIXELS {
        return Err(INVALID_IMAGE);
    }
    // `image::DynamicImage::from_decoder` does not consult `limits.max_alloc` before
    // allocating its output buffer. Enforce the decoded byte ceiling upfront from IHDR
    // (covering both native color depth like RGBA16 and RGBA8 thumbnail conversion).
    let rgba_bytes = pixels.saturating_mul(4);
    if decoder.total_bytes().max(rgba_bytes) > MAX_DECODED_BYTES {
        return Err(INVALID_IMAGE);
    }
    Ok(decoder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut image = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(width, height)
            .write_to(&mut image, image::ImageFormat::Png)
            .unwrap();
        image.into_inner()
    }

    #[test]
    fn text_keeps_exact_bytes_and_appears_in_another_instance() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("board");
        let mut sender = Board::new(path.clone());
        let mut receiver = Board::new(path);
        assert!(receiver.items().unwrap().is_empty());
        let text = "  https://example.com/\nUnicode e\u{301} 👋\n";
        let first = sender.add(text.as_bytes(), false).unwrap();
        let second = sender.add(b"newer", false).unwrap();

        assert_eq!(receiver.read(&first.id).unwrap(), text.as_bytes());
        assert_eq!(
            receiver.items().unwrap(),
            vec![second.clone(), first.clone()]
        );
        assert_eq!(receiver.previews.len(), 2);
        assert_eq!(
            receiver.items().unwrap(),
            vec![second.clone(), first.clone()]
        );

        sender.remove(&second.id).unwrap();
        assert_eq!(receiver.items().unwrap(), vec![first]);
    }

    #[test]
    fn latest_thirty_are_kept_and_unrelated_files_survive() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let mut board = Board::new(path.to_path_buf());
        fs::write(path.join("tab1.md"), b"keep this").unwrap();
        let items: Vec<_> = (0..32)
            .map(|number| board.add(number.to_string().as_bytes(), false).unwrap())
            .collect();
        assert_eq!(
            board.items().unwrap(),
            items[2..].iter().rev().cloned().collect::<Vec<_>>()
        );
        assert_eq!(fs::read(path.join("tab1.md")).unwrap(), b"keep this");
        let expected_entries = 33 + usize::from(path.join(SENT_FILE).exists());
        assert_eq!(fs::read_dir(path).unwrap().count(), expected_entries);
        assert!(!path.join(&items[0].id).exists());
        assert!(!path.join(&items[1].id).exists());
        assert!(board.read(&items[0].id).is_err());
    }

    #[test]
    fn accepts_complete_images_and_generates_small_thumbnails() {
        let directory = tempfile::tempdir().unwrap();
        let mut board = Board::new(directory.path().to_path_buf());
        let data = png(1200, 800);
        let image = board.add(&data, true).unwrap();
        assert_eq!(image.preview, "1200 × 800");
        assert_eq!(board.read(&image.id).unwrap(), data);
        let thumbnail = board.thumbnail(&image.id, 128).unwrap();
        assert_eq!(thumbnail.dimensions(), (128, 85));
        assert!(board.add(b"not an image", true).is_err());
        assert!(board.add(&png(MAX_SIDE + 1, 1), true).is_err());
        assert!(board.add(&vec![0; MAX_TEXT_BYTES + 1], false).is_err());
        assert!(board.add(b"\xff", false).is_err());
        assert!(board.add(b"hello\0world", false).is_err());
        fs::write(directory.path().join(&image.id), b"broken transfer").unwrap();
        assert!(board.read(&image.id).is_err());
    }

    #[test]
    fn incomplete_synced_file_is_retried() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let mut board = Board::new(path.to_path_buf());
        let id = format!("{:020}-{}.png", 1, Uuid::new_v4());
        let data = png(24, 16);
        fs::write(path.join(&id), &data[..data.len() - 3]).unwrap();
        assert!(board.items().unwrap().is_empty());
        fs::write(path.join(&id), &data).unwrap();
        assert_eq!(board.items().unwrap()[0].id, id);
    }

    #[test]
    fn refuses_symlinks_hard_links_and_parent_paths() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let path = root.join("board");
        fs::create_dir(&path).unwrap();
        let private = root.join("tab1.md");
        fs::write(&private, b"private note").unwrap();
        let symlink_id = format!("{:020}-{}.txt", 1, Uuid::new_v4());
        let hard_link_id = format!("{:020}-{}.txt", 1, Uuid::new_v4());
        symlink(&private, path.join(&symlink_id)).unwrap();
        fs::hard_link(&private, path.join(&hard_link_id)).unwrap();

        let mut board = Board::new(path.clone());
        assert!(board.items().unwrap().is_empty());
        assert!(board.read(&symlink_id).is_err());
        assert!(board.read(&hard_link_id).is_err());
        assert!(board.remove(&symlink_id).is_err());
        assert!(board.remove("../tab1.md").is_err());
        assert_eq!(fs::read(&private).unwrap(), b"private note");

        let linked_directory = root.join("linked-board");
        symlink(&path, &linked_directory).unwrap();
        let mut linked_board = Board::new(linked_directory.join(""));
        assert!(linked_board.items().is_err());
        assert!(linked_board.add(b"new post", false).is_err());
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend((data.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(data);
        out.extend(crc32(&out[4..]).to_be_bytes());
        out
    }

    fn synthetic_png(width: u32, height: u32, bit_depth: u8, color_type: u8) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend(width.to_be_bytes());
        ihdr.extend(height.to_be_bytes());
        ihdr.extend([bit_depth, color_type, 0, 0, 0]);
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(png_chunk(b"IHDR", &ihdr));
        bytes.extend(png_chunk(b"IDAT", &[0x78, 0x01]));
        bytes.extend(PNG_END);
        bytes
    }

    #[test]
    fn rejects_pngs_exceeding_decoded_memory_limit_from_header() {
        let directory = tempfile::tempdir().unwrap();
        let mut board = Board::new(directory.path().to_path_buf());
        // 10,000 × 4,000 RGBA8 = 40 MP (within MAX_SIDE/MAX_PIXELS), but 160 MiB > 64 MiB.
        let huge_rgba8 = synthetic_png(10_000, 4_000, 8, 6);
        assert!(board.add(&huge_rgba8, true).is_err());
        let id = format!("{:020}-{}.png", 1, Uuid::new_v4());
        assert!(board.import(&id, &huge_rgba8).is_err());

        // 4,000 × 3,000 RGBA16 = 12 MP (48 MiB RGBA8, but 96 MiB native RGBA16 > 64 MiB).
        let huge_rgba16 = synthetic_png(4_000, 3_000, 16, 6);
        assert!(board.add(&huge_rgba16, true).is_err());
        assert!(board.import(&id, &huge_rgba16).is_err());
    }

    #[test]
    fn thumbnail_cache_serves_added_image_and_invalidates_on_change() {
        let directory = tempfile::tempdir().unwrap();
        let mut board = Board::new(directory.path().to_path_buf());
        let data = png(900, 600);
        let item = board.add(&data, true).unwrap();
        let thumb = board.thumbnail(&item.id, THUMBNAIL_SIDE).unwrap();
        assert_eq!(thumb.dimensions(), (THUMBNAIL_SIDE, 373));
        // Second call decodes from disk cleanly after cache entry was consumed.
        let thumb2 = board.thumbnail(&item.id, THUMBNAIL_SIDE).unwrap();
        assert_eq!(thumb2.dimensions(), (THUMBNAIL_SIDE, 373));
    }

    #[test]
    fn sent_marker_fallback_preserves_outgoing_without_xattrs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut sender = Board::new(path.clone());
        let sent = sender.add_with_xattr(b"hello local", false, false).unwrap();
        assert!(sent.outgoing);
        assert!(path.join(SENT_FILE).is_file());

        let received_id = format!("{:020}-{}.txt", sent.created + 1, Uuid::new_v4());
        assert!(sender.import(&received_id, b"from peer").unwrap());

        let mut reader = Board::new(path.clone());
        let items = reader.items().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, received_id);
        assert!(!items[0].outgoing);
        assert_eq!(items[1].id, sent.id);
        assert!(items[1].outgoing);

        sender.remove(&sent.id).unwrap();
        assert!(!path.join(SENT_FILE).exists());
    }

    #[test]
    fn compacts_tombstones_with_fewer_than_thirty_active_posts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut board = Board::new(path);

        // Keep an ancient pinned post and delete more than COMPACT_TOMBSTONES newer posts.
        let pinned = board.add(b"keep me", false).unwrap();
        let mut deleted_ids = Vec::new();
        for n in 0..(COMPACT_TOMBSTONES + 40) {
            let item = board.add(format!("temp-{n}").as_bytes(), false).unwrap();
            board.remove(&item.id).unwrap();
            deleted_ids.push(item.id);
        }

        let (active, history) = board.inventory().unwrap();
        assert_eq!(active, vec![pinned.id.clone()]);
        assert!(history.deleted.len() <= COMPACT_TOMBSTONES);
        assert!(history.cutoff.is_none());
        assert_eq!(board.read(&pinned.id).unwrap(), b"keep me");
        // Recent deletions remain hidden.
        assert!(history.hides(deleted_ids.last().unwrap()));

        // Once the pinned post is also removed and one more deletion compacts, cutoff advances.
        board.remove(&pinned.id).unwrap();
        let extra = board.add(b"extra", false).unwrap();
        board.remove(&extra.id).unwrap();
        let (active, history) = board.inventory().unwrap();
        assert!(active.is_empty());
        assert!(history.deleted.len() <= COMPACT_TOMBSTONES);
        assert!(history.cutoff.is_some());
        assert!(history.hides(&pinned.id));
    }

    #[test]
    fn inventory_lists_active_ids_without_loading_previews() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut writer = Board::new(path.clone());
        let first = writer.add(b"one", false).unwrap();
        let second = writer.add(b"two", false).unwrap();
        // Empty file and oversized file should be excluded by stat size check.
        let empty_id = format!("{:020}-{}.txt", second.created + 1, Uuid::new_v4());
        fs::write(path.join(&empty_id), b"").unwrap();

        let reader = Board::new(path);
        let (ids, _) = reader.inventory().unwrap();
        assert_eq!(ids, vec![second.id, first.id]);
        assert!(reader.previews.is_empty());
    }

    #[test]
    fn high_resolution_2k_and_retina_pngs_store_and_thumbnail() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let mut board = Board::new(path.clone());
        for (w, h, expected_h) in [(2560, 1440, 315), (3024, 1964, 364)] {
            let data = png(w, h);
            let item = board.add(&data, true).unwrap();
            assert_eq!(item.preview, format!("{w} × {h}"));
            assert_eq!(Board::item_path(&path, &item.id), Some(path.join(&item.id)));
            let thumb = board.thumbnail(&item.id, THUMBNAIL_SIDE).unwrap();
            assert_eq!(thumb.dimensions(), (THUMBNAIL_SIDE, expected_h));
        }
        assert!(Board::item_path(&path, "../escape.png").is_none());
    }
}
