use crate::{
    Page, State,
    clipboard::{self, Clip},
};
use feral::board::{Board, Item, PREVIEW_CHARS};
use rune::{AppHandle, Pixels, TextEdit, Tx};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, mpsc},
    time::{Duration, Instant},
};

const FLUSH_TIMEOUT: Duration = Duration::from_millis(75);
const CARD_THUMBNAIL_SIDE: u32 = 560;
const LIGHTBOX_THUMBNAIL_SIDE: u32 = 2048;

enum Job {
    Load,
    Expand(String),
    Copy(String),
    Post(Clip, Option<u64>),
    Delete(String),
}

enum ThumbJob {
    Card(String),
    Lightbox(String),
}

pub struct ImagePreview {
    pub id: String,
    pub pixels: Option<Pixels>,
}

struct WriteTracker {
    in_flight: Mutex<usize>,
    done: Condvar,
}

impl WriteTracker {
    fn new() -> Self {
        Self {
            in_flight: Mutex::new(0),
            done: Condvar::new(),
        }
    }

    fn begin(&self) {
        let mut n = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
    }

    fn end(&self) {
        let mut n = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        if *n == 0 {
            self.done.notify_all();
        }
    }

    fn wait_bounded(&self, timeout: Duration) {
        let mut n = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if *n == 0 {
            return;
        }
        let deadline = Instant::now() + timeout;
        while *n > 0 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, result) = self
                .done
                .wait_timeout(n, remaining)
                .unwrap_or_else(|e| e.into_inner());
            n = guard;
            if result.timed_out() {
                break;
            }
        }
    }
}

struct WriteGuard<'a>(&'a WriteTracker);

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

pub struct Feed {
    dir: PathBuf,
    pub items: Vec<Item>,
    pub thumbnails: HashMap<String, Pixels>,
    pub lightbox: Option<ImagePreview>,
    pub search: TextEdit,
    pub search_match: usize,
    pub draft: TextEdit,
    pub sending: bool,
    pub expanded: Option<(String, String)>,
    pub confirm: Option<String>,
    pub copied: Option<String>,
    pub loaded: bool,
    jobs: mpsc::Sender<Job>,
    thumb_jobs: mpsc::Sender<ThumbJob>,
    writes: Arc<WriteTracker>,
}

impl Feed {
    pub fn new(dir: PathBuf, app: AppHandle<State>) -> Self {
        let (jobs, rx) = mpsc::channel();
        let writes = Arc::new(WriteTracker::new());
        let worker_writes = Arc::clone(&writes);
        let feed_dir = dir.clone();
        let thumbnails = thumbnail_worker(dir.clone(), app.clone());
        let thumb_jobs = thumbnails.clone();
        std::thread::spawn(move || {
            let mut board = Board::new(dir);
            for job in rx {
                let mut draft = None;
                let posted = matches!(job, Job::Post(..));
                let changed = posted || matches!(job, Job::Delete(_));
                let result = match job {
                    Job::Load => Ok(()),
                    Job::Expand(id) => {
                        let text = board
                            .read(&id)
                            .and_then(|b| String::from_utf8(b).map_err(|_| "Invalid text.".into()));
                        app.update(move |s, tx| match text {
                            Ok(value) if s.feed.items.iter().any(|i| i.id == id) => {
                                s.feed.expanded = Some((id, value));
                                tx.instant();
                            }
                            Err(e) => s.alert(e, tx),
                            _ => {}
                        });
                        continue;
                    }
                    Job::Copy(id) => {
                        let clip = board.read(&id).and_then(|b| Clip::from_item(&id, b));
                        app.update(move |s, tx| match clip {
                            Ok(clip) => s.copy_to_clipboard(id, clip, tx),
                            Err(err) => s.alert(err, tx),
                        });
                        continue;
                    }
                    Job::Post(clip, revision) => {
                        let _guard = WriteGuard(&worker_writes);
                        draft = revision;
                        match clip {
                            Clip::Text(t) => board.add(t.as_bytes(), false),
                            Clip::Png(p) => board.add(&p, true),
                        }
                        .map(|_| ())
                    }
                    Job::Delete(id) => {
                        let _guard = WriteGuard(&worker_writes);
                        board.remove(&id)
                    }
                };
                let saved = result.is_ok();
                let result = result.and_then(|_| board.items());
                let thumbnails = thumbnails.clone();
                app.update(move |s, tx| {
                    #[cfg(feature = "preview")]
                    if s.preview.is_some() {
                        return;
                    }
                    let f = &mut s.feed;
                    let initial = !f.loaded;
                    f.loaded = true;
                    if posted {
                        f.sending = false;
                        if let Some(revision) = draft
                            && saved
                            && revision == f.draft.content_revision()
                        {
                            f.draft.replace_text("");
                        }
                    }
                    if saved && changed {
                        s.sync.changed();
                    }
                    match result {
                        Err(e) => s.alert(e, tx),
                        Ok(items) => {
                            f.thumbnails
                                .retain(|id, _| items.iter().any(|i| &i.id == id));
                            if f.expanded
                                .as_ref()
                                .is_some_and(|(id, _)| !items.iter().any(|i| &i.id == id))
                            {
                                f.expanded = None;
                            }
                            if f.confirm
                                .as_ref()
                                .is_some_and(|id| !items.iter().any(|i| &i.id == id))
                            {
                                f.confirm = None;
                            }
                            if f.lightbox
                                .as_ref()
                                .is_some_and(|p| !items.iter().any(|i| i.id == p.id && i.is_image))
                            {
                                f.lightbox = None;
                            }
                            // Queue only new images and publish their rows before the worker
                            // can deliver a result. PNG decoding never blocks a post or copy.
                            for item in items
                                .iter()
                                .filter(|i| i.is_image && !f.items.iter().any(|old| old.id == i.id))
                            {
                                let _ = thumbnails.send(ThumbJob::Card(item.id.clone()));
                            }
                            let reading =
                                s.page == Page::Feed && s.finding.is_none() && s.inbox.focused;
                            if !initial {
                                s.inbox.reconcile(&f.items, &items, reading);
                            }
                            let incoming = !initial
                                && items
                                    .first()
                                    .is_some_and(|i| !f.items.iter().any(|old| old.id == i.id));
                            f.items = items;
                            if s.finding.is_none() && incoming && s.page == Page::Feed {
                                tx.animated();
                                tx.motion(rune::Spring::new(0.2, 0.0));
                            } else {
                                tx.instant();
                            }
                            if posted && s.page == Page::Feed {
                                f.search.replace_text("");
                                f.search_match = 0;
                                tx.scroll_to_bottom_instant("feed-scroll");
                            }
                        }
                    }
                });
            }
        });
        let result = Self {
            dir: feed_dir,
            thumbnails: HashMap::new(),
            lightbox: None,
            items: vec![],
            search: TextEdit::new(""),
            search_match: 0,
            draft: TextEdit::new(""),
            sending: false,
            expanded: None,
            confirm: None,
            copied: None,
            loaded: false,
            jobs,
            thumb_jobs,
            writes,
        };
        result.refresh();
        result
    }

    fn enqueue_write(&self, job: Job) -> bool {
        self.writes.begin();
        if self.jobs.send(job).is_ok() {
            true
        } else {
            self.writes.end();
            false
        }
    }

    pub fn refresh(&self) {
        let _ = self.jobs.send(Job::Load);
    }

    /// Waits briefly only if a message post or delete is actively writing to disk;
    /// returns immediately when idle and never stalls the UI thread behind PNG work.
    pub fn flush(&self) {
        self.writes.wait_bounded(FLUSH_TIMEOUT);
    }

    pub fn matches(&self) -> impl Iterator<Item = &Item> {
        let needle = self.search.text.trim().to_lowercase();
        self.items.iter().rev().filter(move |item| {
            needle.is_empty() || (!item.is_image && item.preview.to_lowercase().contains(&needle))
        })
    }

    pub fn step_search(&mut self, forward: bool) -> Option<String> {
        let ids: Vec<String> = self.matches().map(|item| item.id.clone()).collect();
        if ids.is_empty() {
            self.search_match = 0;
            return None;
        }
        let current = self.search_match.min(ids.len() - 1);
        self.search_match = if forward {
            (current + 1) % ids.len()
        } else if current == 0 {
            ids.len() - 1
        } else {
            current - 1
        };
        Some(ids[self.search_match].clone())
    }

    pub fn text<'a>(&'a self, item: &'a Item) -> (&'a str, Option<&'static str>) {
        if let Some((id, full)) = &self.expanded
            && id == &item.id
        {
            return (full, Some("Show less"));
        }
        let mut lines = 1;
        for (n, (offset, ch)) in item.preview.char_indices().enumerate() {
            if ch == '\n' {
                lines += 1
            }
            if n == PREVIEW_CHARS || lines > 10 {
                return (&item.preview[..offset], Some("Show more"));
            }
        }
        (&item.preview, None)
    }

    pub fn expand(&mut self, id: String) {
        if self
            .expanded
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            self.expanded = None;
        } else {
            let _ = self.jobs.send(Job::Expand(id));
        }
    }

    pub fn delete(&mut self) {
        if let Some(id) = self.confirm.take() {
            let _ = self.enqueue_write(Job::Delete(id));
        }
    }

    pub fn copy(&self, id: String) {
        let _ = self.jobs.send(Job::Copy(id));
    }

    pub fn image_path(&self, id: &str) -> Option<PathBuf> {
        if !self.items.iter().any(|item| item.id == id && item.is_image) {
            return None;
        }
        Board::item_path(&self.dir, id)
    }

    pub fn request_lightbox_pixels(&self, id: String) {
        let _ = self.thumb_jobs.send(ThumbJob::Lightbox(id));
    }
}

fn thumbnail_worker(dir: PathBuf, app: AppHandle<State>) -> mpsc::Sender<ThumbJob> {
    let (tx, rx) = mpsc::channel::<ThumbJob>();
    std::thread::spawn(move || {
        let board = Board::new(dir);
        for job in rx {
            match job {
                ThumbJob::Card(id) => {
                    if let Ok(p) = board.thumbnail(&id, CARD_THUMBNAIL_SIDE) {
                        let pixels = Pixels::from_rgba(p.width(), p.height(), p.into_raw());
                        app.update_if(move |s, tx| {
                            #[cfg(feature = "preview")]
                            if s.preview.is_some() {
                                return false;
                            }
                            if !s.feed.items.iter().any(|i| i.id == id) {
                                return false;
                            }
                            tx.instant();
                            s.feed.thumbnails.insert(id, pixels);
                            true
                        });
                    }
                }
                ThumbJob::Lightbox(id) => {
                    if let Ok(p) = board.thumbnail(&id, LIGHTBOX_THUMBNAIL_SIDE) {
                        let pixels = Pixels::from_rgba(p.width(), p.height(), p.into_raw());
                        app.update_if(move |s, tx| {
                            #[cfg(feature = "preview")]
                            if s.preview.is_some() {
                                return false;
                            }
                            let Some(lightbox) = s.feed.lightbox.as_mut() else {
                                return false;
                            };
                            if lightbox.id != id {
                                return false;
                            }
                            tx.instant();
                            lightbox.pixels = Some(pixels);
                            true
                        });
                    }
                }
            }
        }
    });
    tx
}

impl State {
    fn post(&mut self, clip: Result<Clip, String>, tx: &mut Tx) {
        if self.page != Page::Feed
            || self.feed.confirm.is_some()
            || self.feed.lightbox.is_some()
            || self.feed.sending
        {
            return;
        }
        match clip {
            Ok(clip) => {
                self.feed.sending = self.feed.enqueue_write(Job::Post(clip, None));
                if !self.feed.sending {
                    self.alert("Could not save this message.", tx);
                }
            }
            Err(err) => self.alert(err, tx),
        }
    }

    pub fn send_message(&mut self, tx: &mut Tx) {
        let f = &mut self.feed;
        if self.page != Page::Feed
            || f.confirm.is_some()
            || f.lightbox.is_some()
            || f.sending
            || f.draft.text.trim().is_empty()
        {
            return;
        }
        let msg = Clip::Text(f.draft.text.clone());
        let revision = f.draft.content_revision();
        f.sending = f.enqueue_write(Job::Post(msg, Some(revision)));
        if !f.sending {
            self.alert("Could not send this message.", tx);
        }
        tx.focus("composer", false);
    }

    /// Intercepts pastes inside the chat composer: rejects private clipboard markers,
    /// validates and sends image pastes as image messages, inserts URL-only clipboards,
    /// and returns `false` so plain text pastes naturally into the message box.
    pub fn paste_in_composer(&mut self, content: &rune::ClipboardContent, tx: &mut Tx) -> bool {
        if self.page != Page::Feed || self.feed.confirm.is_some() || self.feed.lightbox.is_some() {
            return true;
        }
        if clipboard::private(content.offered_types()) {
            self.alert(clipboard::PRIVATE, tx);
            return true;
        }
        if content.text().is_empty() {
            if let Some(image) = content.image() {
                self.post(clipboard::from_image(image), tx);
                return true;
            }
            if let Some(url) = content.url() {
                self.feed.draft.insert(url);
                return true;
            }
        }
        false
    }

    fn copy_to_clipboard(&mut self, id: String, clip: Clip, tx: &mut Tx) {
        #[cfg(test)]
        if self.isolated {
            self.test_clip = Some(clip);
            return self.copied(id, tx);
        }
        match clipboard::offer(clip) {
            Ok(data) => tx.copy_rich_then(data, move |s: &mut State, result, tx| {
                if result.is_ok() {
                    s.copied(id, tx)
                } else {
                    s.alert("Could not copy this item.", tx)
                }
            }),
            Err(e) => self.alert(e, tx),
        }
    }

    fn copied(&mut self, id: String, tx: &mut Tx) {
        self.feed.copied = Some(id);
        self.clear_at = tx.clock() + 2.0;
        tx.wake_at(self.clear_at);
    }

    pub fn preview_image(&mut self, id: String, tx: &mut Tx) {
        if !self
            .feed
            .items
            .iter()
            .any(|item| item.id == id && item.is_image)
        {
            self.alert("This image is no longer available.", tx);
            return;
        }
        self.actions = None;
        self.feed.confirm = None;
        self.feed.lightbox = Some(ImagePreview {
            id: id.clone(),
            pixels: None,
        });
        self.feed.request_lightbox_pixels(id);
        tx.blur();
        tx.instant();
    }

    pub fn close_lightbox(&mut self, tx: &mut Tx) {
        if self.feed.lightbox.take().is_some() {
            tx.instant();
        }
    }

    pub fn open_image(&mut self, id: String, tx: &mut Tx) {
        let Some(path) = self.feed.image_path(&id) else {
            self.alert("This image is no longer available.", tx);
            return;
        };
        if tx.open_path(path).is_err() {
            self.alert("Could not open this image.", tx);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Page, State, app};
    use rune::{ClipboardContent, ClipboardImage, Env, Key, KeyEvent, Runtime};
    use std::time::{Duration, Instant};

    fn tiny_png() -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(8, 6)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    fn wait_for(rt: &mut Runtime<State>, pred: impl Fn(&State) -> bool) {
        let start = Instant::now();
        while !pred(&rt.state) {
            assert!(start.elapsed() < Duration::from_secs(5), "worker timed out");
            rt.frame(1. / 60.);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn double_return_debounces_in_flight_send_and_idle_flush_is_immediate() {
        let dir = tempfile::tempdir().unwrap();
        let mut rt =
            app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
        wait_for(&mut rt, |s| s.feed.loaded);

        let t0 = Instant::now();
        rt.state.feed.flush();
        assert!(t0.elapsed() < Duration::from_millis(20));

        rt.key(KeyEvent::from(Key::Text("hello once".into())));
        rt.frame(1. / 60.);
        // Fire two Returns back-to-back before the background post completes.
        rt.key(KeyEvent::from(Key::Enter));
        rt.key(KeyEvent::from(Key::Enter));
        wait_for(&mut rt, |s| !s.feed.items.is_empty() && !s.feed.sending);
        rt.frame(0.1);
        assert_eq!(rt.state.feed.items.len(), 1);
        assert_eq!(rt.state.feed.items[0].preview, "hello once");
    }

    #[test]
    fn composer_paste_sends_images_blocks_private_and_keeps_text_and_urls_in_draft() {
        let dir = tempfile::tempdir().unwrap();
        let mut rt =
            app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
        wait_for(&mut rt, |s| s.feed.loaded);

        // Plain text delegates to TextArea without posting.
        let mut consumed = true;
        rt.update(|s, tx| {
            consumed = s.paste_in_composer(&ClipboardContent::new("plain text"), tx);
        });
        assert!(!consumed);
        assert!(rt.state.feed.items.is_empty());

        // Private clipboard items are rejected and never reach the feed or draft.
        rt.update(|s, tx| {
            let secret = ClipboardContent::new("top-secret")
                .with_offered_types(vec!["com.agilebits.onepassword".into()]);
            consumed = s.paste_in_composer(&secret, tx);
        });
        assert!(consumed);
        assert!(rt.state.feed.items.is_empty());
        assert!(rt.state.feed.draft.text.is_empty());
        assert_eq!(
            rt.state.message.as_deref(),
            Some("This clipboard item is marked private.")
        );

        // URL clipboard populates text and delegates to TextArea without auto-sending.
        rt.update(|s, tx| {
            let url = ClipboardContent::new("").with_url("https://example.org");
            consumed = s.paste_in_composer(&url, tx);
        });
        assert!(!consumed);
        assert!(rt.state.feed.items.is_empty());

        // Image-only clipboard validates and posts cleanly as an image message.
        let img = ClipboardImage::from_png(tiny_png()).unwrap();
        let img_consumed = std::rc::Rc::new(std::cell::Cell::new(false));
        let img_consumed_ref = std::rc::Rc::clone(&img_consumed);
        rt.update(move |s, tx| {
            let content = ClipboardContent::new("").with_image(img);
            img_consumed_ref.set(s.paste_in_composer(&content, tx));
        });
        assert!(img_consumed.get());
        wait_for(&mut rt, |s| {
            s.feed.items.len() == 1 && !s.feed.sending && s.feed.items[0].is_image
        });
        assert_eq!(rt.state.page, Page::Feed);
    }

    #[test]
    fn step_search_cycles_across_filtered_matches() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = feral::board::Board::new(dir.path().join("feed"));
        let first = store.add(b"alpha one", false).unwrap().id;
        let second = store.add(b"beta skip", false).unwrap().id;
        let third = store.add(b"alpha two", false).unwrap().id;
        let mut rt =
            app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
        wait_for(&mut rt, |s| s.feed.loaded && s.feed.items.len() == 3);
        let _ = second;

        rt.update(|s, _| s.feed.search.replace_text("alpha"));
        assert_eq!(rt.state.feed.matches().count(), 2);
        // Matches are chronological: [first, third]; stepping forward from 0 lands on 1 (third).
        assert_eq!(
            rt.state.feed.step_search(true).as_deref(),
            Some(third.as_str())
        );
        assert_eq!(
            rt.state.feed.step_search(true).as_deref(),
            Some(first.as_str())
        );
        assert_eq!(
            rt.state.feed.step_search(false).as_deref(),
            Some(third.as_str())
        );
    }
}
