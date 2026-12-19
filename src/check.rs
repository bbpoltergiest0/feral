use crate::{
    DEFAULT_WINDOW_SIZE, MAX_SAVED_WINDOW_SIZE, MIN_WINDOW_SIZE, Page, State,
    WINDOW_SIZE_DEBOUNCE_SECS, WINDOW_SIZE_FILE, app, clipboard::Clip, load_window_size,
    parse_window_size,
};
use rune::{Env, Key, KeyEvent, Mods, Runtime, WindowGeometry};
use std::{
    io,
    time::{Duration, Instant},
};

#[track_caller]
fn until(rt: &mut Runtime<State>, test: impl Fn(&State) -> bool) {
    let start = Instant::now();
    loop {
        rt.frame(1. / 60.);
        if test(&rt.state) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "No response from app worker. Loaded {} count {} error {:?} focus {:?} confirm {:?}",
            rt.state.feed.loaded,
            rt.state.feed.items.len(),
            rt.state.message,
            rt.state.feed.search.focused,
            rt.state.feed.confirm
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn press(rt: &mut Runtime<State>, key: &str) {
    rt.frame(0.5);
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("Missing UI control: {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1. / 60.);
}

fn cmd(rt: &mut Runtime<State>, value: &str) {
    rt.key(KeyEvent {
        key: Key::Command(value.chars().next().unwrap()),
        mods: Mods::CMD
            | if cfg!(target_os = "macos") {
                Mods::LOGO
            } else {
                Mods::CTRL
            },
    });
    rt.frame(1. / 60.);
}

#[test]
fn desktop_round_trip() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut rt = app(temp.path().into(), true).headless_runtime((980., 680.), Env::new(true, 2.));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    until(&mut rt, |s| s.feed.loaded);
    assert!(rt.state.feed.items.is_empty());
    let link = "https://example.org/";
    clip.set_text(link);
    cmd(&mut rt, "v");
    rt.frame(0.);
    assert_eq!(rt.state.feed.draft.text, link);
    assert!(rt.state.feed.items.is_empty());
    rt.key(KeyEvent::from(Key::Enter));
    until(&mut rt, |s| !s.feed.items.is_empty());
    assert_eq!(rt.state.feed.items[0].preview, link);
    let id = rt.state.feed.items[0].id.clone();
    press(&mut rt, &format!("copy-{id}"));
    until(&mut rt, |s| s.test_clip.is_some());
    assert!(matches!(rt.state.test_clip.take(),Some(Clip::Text(t)) if t==link));
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(12, 9)
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    let image = rune::ClipboardImage::from_png(png.get_ref().clone()).expect("valid PNG");
    clip.set_content(rune::ClipboardContent::new("").with_image(image));
    cmd(&mut rt, "v");
    until(&mut rt, |s| {
        s.feed.items.len() == 2 && s.feed.thumbnails.len() == 1
    });
    let id = rt.state.feed.items[0].id.clone();
    press(&mut rt, &format!("copy-{id}"));
    until(&mut rt, |s| s.test_clip.is_some());
    assert!(matches!(rt.state.test_clip.take(),Some(Clip::Png(bytes)) if bytes==*png.get_ref()));
    let id = rt.state.feed.items[1].id.clone();
    press(&mut rt, &format!("trash-{id}"));
    press(&mut rt, "confirm");
    until(&mut rt, |s| s.feed.items.len() == 1);
    assert!(rt.state.feed.items[0].is_image);
    rt.secondary_down(10., 10.);
    rt.secondary_up(10., 10.);
    rt.frame(0.);
    press(&mut rt, "menu-settings");
    assert!(rt.state.page == Page::Settings);
    cmd(&mut rt, "1");
    assert!(rt.state.page == Page::Note);
    rt.key(KeyEvent {
        key: Key::Text("Привет 🌍".into()),
        mods: Mods::NONE,
    });
    rt.frame(1. / 60.);
    cmd(&mut rt, "8");
    assert!(rt.state.page == Page::Feed);
    assert!(rt.state.editor.flush());
    assert_eq!(
        std::fs::read_to_string(temp.path().join("tab1.md"))?,
        "Привет 🌍"
    );
    Ok(())
}

#[test]
fn search_shortcuts_focus_their_fields_and_switch_without_posting() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = feral::board::Board::new(temp.path().join("feed"));
    store.add(b"Red", false).unwrap();
    store.add(b"Blue", false).unwrap();
    std::fs::write(temp.path().join("tab2.md"), "Green").unwrap();
    let mut rt = app(temp.path().into(), true).headless_runtime((600., 420.), Env::new(false, 1.));
    until(&mut rt, |s| s.feed.loaded);
    cmd(&mut rt, "f");
    assert!(rt.state.feed.search.focused);
    rt.key(KeyEvent {
        key: Key::Text("red".into()),
        mods: Mods::NONE,
    });
    rt.frame(1. / 60.);
    assert_eq!(rt.state.feed.matches().count(), 1);
    cmd(&mut rt, "k");
    assert!(rt.state.search.focused);
    rt.key(KeyEvent {
        key: Key::Text("Green".into()),
        mods: Mods::NONE,
    });
    rt.frame(1. / 60.);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::NONE,
    });
    rt.frame(1. / 60.);
    assert!(rt.state.page == Page::Note);
    assert_eq!(rt.state.editor.active, 1);
    assert_eq!(store.items().unwrap().len(), 2);
}

#[test]
fn no_overlap_on_switch() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("tab1.md"),
        "A blue notebook\nAnother line\nVery long first note",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tab2.md"),
        "B orange folder\nShort second note",
    )
    .unwrap();
    let mut rt = app(dir.path().into(), true).headless_runtime((980., 680.), Env::new(true, 1.));
    until(&mut rt, |s| s.feed.loaded);
    cmd(&mut rt, ",");
    rt.frame(1.);
    for (tab, click) in [(1, true), (0, false), (1, false), (0, true)] {
        if click {
            press(&mut rt, &format!("dot-{tab}"));
        } else {
            cmd(&mut rt, &(tab + 1).to_string());
        }
        let fields: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| e.path.contains("/note-edit-") && e.path.ends_with("/input"))
            .map(|e| (e.path, e.exiting, e.opacity, e.focused, e.text))
            .collect();
        assert_eq!(rt.state.editor.active, tab);
        assert_eq!(
            fields.len(),
            1,
            "Previous editor still visible on the first frame"
        );
        assert!(fields[0].0.ends_with(&format!("note-edit-{tab}/input")));
        assert!(!fields[0].1 && fields[0].2 == 1. && fields[0].3);
    }
}

#[test]
fn native_paste_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = app(dir.path().into(), true).headless_runtime((980., 680.), Env::new(true, 1.));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    until(&mut rt, |s| s.feed.loaded);
    cmd(&mut rt, "1");
    rt.paste("Test note");
    rt.frame(1. / 60.);
    assert_eq!(rt.state.editor.title(0), "Test note");
    // Unfocused note still routes Cmd+V into the active note.
    rt.update(|_, tx| tx.blur());
    rt.frame(1. / 60.);
    clip.set_text(" + more");
    cmd(&mut rt, "v");
    rt.frame(1. / 60.);
    rt.frame(0.);
    assert_eq!(rt.state.editor.title(0), "Test note + more");
    // Chat paste always enters the message box without auto-sending.
    cmd(&mut rt, "8");
    rt.update(|_, tx| tx.blur());
    rt.frame(1. / 60.);
    clip.set_text("Test draft");
    cmd(&mut rt, "v");
    rt.frame(1. / 60.);
    rt.frame(0.);
    assert_eq!(rt.state.feed.draft.text, "Test draft");
    assert!(rt.state.feed.items.is_empty());
}

#[test]
fn send_and_paste_go_through_message_box_and_search_stays_private() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = app(dir.path().into(), true).headless_runtime((512., 400.), Env::new(false, 1.));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    until(&mut rt, |s| s.feed.loaded);
    assert!(rt.state.feed.draft.focused);
    rt.key(KeyEvent::from(Key::Text("Typed 🌍".into())));
    rt.frame(1. / 60.);
    rt.key(KeyEvent::from(Key::Enter));
    until(&mut rt, |s| s.feed.items.len() == 1);
    assert!(rt.state.feed.draft.text.is_empty());
    assert_eq!(rt.state.feed.items[0].preview, "Typed 🌍");
    clip.set_text("pasted into box");
    cmd(&mut rt, "v");
    rt.frame(0.);
    assert_eq!(rt.state.feed.draft.text, "pasted into box");
    assert_eq!(rt.state.feed.items.len(), 1);
    rt.key(KeyEvent::from(Key::Enter));
    until(&mut rt, |s| s.feed.items.len() == 2);
    assert_eq!(rt.state.feed.items[0].preview, "pasted into box");
    cmd(&mut rt, "f");
    rt.paste("Typed");
    rt.frame(1. / 60.);
    // Enter in chat search keeps the filtered query active instead of clearing it.
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1. / 60.);
    assert_eq!(rt.state.finding, Some(Page::Feed));
    assert_eq!(rt.state.feed.search.text, "Typed");
    assert_eq!(rt.state.feed.matches().count(), 1);
    assert_eq!(rt.state.feed.items.len(), 2);
    cmd(&mut rt, "1");
    assert_eq!(rt.state.editor.active, 0);
    cmd(&mut rt, "8");
    assert!(rt.state.feed.draft.focused);
}

#[test]
fn keyboard_paste_reaches_notes_and_drafts_without_sharing() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 2.));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    until(&mut rt, |s| s.feed.loaded);
    cmd(&mut rt, ",");
    clip.set_text("Private note");
    cmd(&mut rt, "v");
    rt.frame(0.);
    assert_eq!(rt.state.editor.title(0), "Private note");
    press(&mut rt, "dot-1");
    rt.pointer_down(120., 264.);
    rt.pointer_up(120., 264.);
    rt.frame(0.);
    clip.set_text("Second note");
    cmd(&mut rt, "v");
    rt.frame(0.);
    assert_eq!(rt.state.editor.title(1), "Second note");
    cmd(&mut rt, ".");
    rt.key(KeyEvent::from(Key::Text("draft ".into())));
    rt.frame(0.);
    clip.set_text("with paste");
    cmd(&mut rt, "v");
    rt.frame(0.);
    assert_eq!(rt.state.feed.draft.text, "draft with paste");
    cmd(&mut rt, ",");
    assert_eq!(rt.state.editor.active, 1);
    press(&mut rt, "drop");
    assert_eq!(rt.state.feed.draft.text, "draft with paste");
    assert!(rt.state.feed.items.is_empty());
}

#[test]
fn compact_navigation_and_menu_return_to_the_same_note() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = app(dir.path().into(), true).headless_runtime((380., 302.), Env::new(false, 2.));
    until(&mut rt, |s| s.feed.loaded);
    for key in ["more", "paste", "back-to-notes"] {
        assert!(rt.find(key).is_none());
    }
    assert!(rt.find("composer").is_some() && rt.find("send").is_some());
    assert!(rt.find("mode-switch").is_none());
    assert!(rt.find("nav").is_some() && rt.find("notes").is_some() && rt.find("drop").is_some());
    rt.secondary_down(10., 10.);
    rt.secondary_up(10., 10.);
    rt.frame(0.);
    assert!(rt.state.actions.is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.);
    assert!(rt.state.actions.is_none());
    press(&mut rt, "dot-5");
    assert!(rt.state.page == Page::Note);
    assert_eq!(rt.state.editor.active, 5);
    assert!(rt.find("toolbar").is_some() && rt.find("nav").is_some());
    rt.secondary_down(10., 20.);
    rt.secondary_up(10., 20.);
    rt.frame(0.);
    assert!(rt.state.actions.is_some());
    press(&mut rt, "menu-settings");
    assert!(rt.state.page == Page::Settings);
    assert!(rt.find("toolbar").is_some());
    assert!(rt.find("nav").is_none());
    assert!(rt.find("notes").is_none() && rt.find("drop").is_none());
    press(&mut rt, "notifications");
    assert!(rt.state.inbox.muted);
    assert!(dir.path().join("muted").is_file());
    press(&mut rt, "switch");
    assert!(!rt.state.inbox.muted);
    press(&mut rt, "back");
    assert!(rt.state.page == Page::Note);
    assert_eq!(rt.state.editor.active, 5);
    assert!(rt.find("toolbar").is_some() && rt.find("nav").is_some());
}

#[test]
fn settings_shortcut_note_search_arrows_and_confirm_shortcuts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("tab1.md"), "Alpha note").unwrap();
    std::fs::write(dir.path().join("tab3.md"), "Alpha second").unwrap();
    let mut store = feral::board::Board::new(dir.path().join("feed"));
    let id = store.add(b"Hello", false).unwrap().id;
    let mut rt = app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
    until(&mut rt, |s| s.feed.loaded);

    // Cmd+Shift+, arrives as '<' on US layouts and toggles Settings.
    let primary = Mods::CMD
        | Mods::SHIFT
        | if cfg!(target_os = "macos") {
            Mods::LOGO
        } else {
            Mods::CTRL
        };
    rt.key(KeyEvent {
        key: Key::Command('<'),
        mods: primary,
    });
    rt.frame(1. / 60.);
    assert_eq!(rt.state.page, Page::Settings);
    rt.key(KeyEvent {
        key: Key::Command('<'),
        mods: primary,
    });
    rt.frame(1. / 60.);
    assert_eq!(rt.state.page, Page::Feed);

    // Note search supports Down/Up arrow navigation before Enter.
    cmd(&mut rt, "k");
    rt.key(KeyEvent::from(Key::Text("Alpha".into())));
    rt.frame(1. / 60.);
    rt.key(KeyEvent::from(Key::Down));
    rt.frame(1. / 60.);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(1. / 60.);
    assert_eq!(rt.state.page, Page::Note);
    assert_eq!(rt.state.editor.active, 2);

    // Delete confirmation does not swallow app shortcuts like Cmd+1.
    cmd(&mut rt, ".");
    press(&mut rt, &format!("trash-{id}"));
    assert!(rt.state.feed.confirm.is_some());
    cmd(&mut rt, "1");
    assert_eq!(rt.state.page, Page::Note);
    assert_eq!(rt.state.editor.active, 0);
}

/// Measures the headless input → first layout path; excludes GPU presentation,
/// the OS frame scheduler, and network transfers. Run in an optimized build.
#[test]
#[ignore = "timing sample, run with --release --ignored --nocapture"]
fn interaction_timings() {
    fn report(name: &str, mut samples: Vec<Duration>) {
        samples.sort_unstable();
        let n = samples.len();
        println!(
            "{name} ({n} samples)  median {:?}  p95 {:?}",
            samples[n / 2],
            samples[(n * 95).div_ceil(100) - 1]
        );
    }
    for (lines, word) in [(50, "—"), (1000, "—"), (1000, "-")] {
        let dir = tempfile::tempdir().unwrap();
        for tab in 1..=7 {
            let note = (0..lines)
                .map(|i| {
                    format!(
                        "Note {tab}, line {i} {word} text with several words and punctuation.\n"
                    )
                })
                .collect::<String>();
            std::fs::write(dir.path().join(format!("tab{tab}.md")), note).unwrap();
        }
        let mut rt =
            app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 2.));
        until(&mut rt, |s| s.feed.loaded);
        let mut switches = Vec::new();
        for i in 0..107 {
            let key = (i % 7 + 1).to_string();
            let start = Instant::now();
            cmd(&mut rt, &key);
            if i >= 7 {
                switches.push(start.elapsed());
            }
            assert_eq!(rt.state.editor.active, i % 7);
        }
        report(&format!("Note switch / {lines} lines ({word})"), switches);
        if lines == 50 {
            let clip = rune::clipboard::memory();
            rt.use_clipboard(&clip);
            cmd(&mut rt, ".");
            let mut pastes = Vec::new();
            for i in 1..=30 {
                clip.set_text(&format!("Message {i}"));
                let start = Instant::now();
                cmd(&mut rt, "v");
                rt.frame(0.);
                rt.key(KeyEvent::from(Key::Enter));
                while rt.state.feed.items.len() != i {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    rt.frame(1. / 120.);
                    std::thread::yield_now();
                }
                pastes.push(start.elapsed());
            }
            report("Paste to local message list", pastes);
        }
    }
}

#[test]
fn message_actions_align_in_below_bubble_footer_with_instant_scoped_hover() {
    let rect_of = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("Missing element: {key}"))
    };

    for (width, scale, text) in [
        (544., 2., "Short"),
        (
            320.,
            1.,
            "Longer text that wraps over several lines in a narrow window",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut store = feral::board::Board::new(temp.path().join("feed"));
        let id = store.add(text.as_bytes(), false).unwrap().id;
        let mut rt =
            app(temp.path().into(), true).headless_runtime((width, 434.), Env::new(true, scale));
        until(&mut rt, |s| s.feed.loaded);
        let copy_key = format!("copy-{id}");
        let trash_key = format!("trash-{id}");
        for outgoing in [true, false] {
            rt.update(move |s, tx| {
                s.feed.items[0].outgoing = outgoing;
                s.feed.copied = None;
                s.feed.confirm = None;
                tx.instant();
            });
            rt.pointer_move(1., 1.);
            rt.frame(1. / 60.);

            let bubble = rect_of(&rt, "bubble");
            let footer = rect_of(&rt, "prompt-footer");
            let copy = rect_of(&rt, &copy_key);
            let trash = rect_of(&rt, &trash_key);
            let stamp = rect_of(&rt, "stamp");
            let b_bottom = bubble.rect[1] + bubble.rect[3];
            let copy_cy = copy.rect[1] + copy.rect[3] * 0.5;
            let trash_cy = trash.rect[1] + trash.rect[3] * 0.5;

            // OpenCode `prompt_footer`: flat 20×20 action controls + faint timestamp pinned in the
            // natural 24pt gap right beneath the bubble (zero pill box, hidden at rest).
            assert!(
                (copy.rect[2] - 20.).abs() <= 0.5
                    && (copy.rect[3] - 20.).abs() <= 0.5
                    && (trash.rect[2] - 20.).abs() <= 0.5
                    && (trash.rect[3] - 20.).abs() <= 0.5,
                "actions should be flat 20×20 controls: copy={:?} trash={:?}",
                copy.rect,
                trash.rect
            );
            assert!(
                (footer.rect[1] - b_bottom).abs() <= 0.5 && (footer.rect[3] - 24.).abs() <= 0.5,
                "prompt-footer should sit cleanly in the 24pt gap below bubble: bubble={:?} footer={:?}",
                bubble.rect,
                footer.rect
            );
            assert!(
                copy.rect[1] >= b_bottom - 0.5
                    && trash.rect[1] >= b_bottom - 0.5
                    && (copy_cy - trash_cy).abs() <= 0.5,
                "action buttons should align horizontally below bubble: bubble={:?} copy={:?} trash={:?}",
                bubble.rect,
                copy.rect,
                trash.rect
            );

            // Exact OpenCode `prompt_footer` order on both sides: [Copy] [Delete] [time].
            assert!(
                copy.rect[0] + copy.rect[2] < trash.rect[0]
                    && trash.rect[0] + trash.rect[2] < stamp.rect[0],
                "footer should order [Copy] [Delete] [time]: copy={:?} trash={:?} stamp={:?}",
                copy.rect,
                trash.rect,
                stamp.rect
            );
            if outgoing {
                let b_right = bubble.rect[0] + bubble.rect[2];
                let f_right = footer.rect[0] + footer.rect[2];
                assert!(
                    (f_right - b_right).abs() <= 1.0,
                    "sent footer should right-align to bubble: bubble={:?} footer={:?}",
                    bubble.rect,
                    footer.rect
                );
            } else {
                assert!(
                    (footer.rect[0] - bubble.rect[0]).abs() <= 1.0,
                    "received footer should left-align to bubble: bubble={:?} footer={:?}",
                    bubble.rect,
                    footer.rect
                );
            }
            assert!(
                footer.rect[0] >= 0. && footer.rect[0] + footer.rect[2] <= width + 0.5,
                "prompt-footer should stay within viewport [0, {width}]: footer={:?}",
                footer.rect
            );

            // Hidden at rest (whole prompt-footer-items row) and when hovering far-side whitespace.
            assert!(rect_of(&rt, "prompt-footer-items").opacity < 0.01);
            let far_x = if outgoing { 4. } else { width - 4. };
            rt.pointer_move(far_x, bubble.rect[1] + bubble.rect[3] * 0.5);
            rt.frame(1. / 60.);
            assert!(rect_of(&rt, "prompt-footer-items").opacity < 0.01);

            // Hovering the bubble reveals the whole footer row immediately (Anim::INSTANT).
            rt.pointer_move(
                bubble.rect[0] + bubble.rect[2] * 0.5,
                bubble.rect[1] + bubble.rect[3] * 0.5,
            );
            rt.frame(1. / 60.);
            assert!(rect_of(&rt, "prompt-footer-items").opacity > 0.99);

            // Moving down into the gap-pinned footer keeps it revealed with no dead hover gap.
            rt.pointer_move(copy.rect[0] + copy.rect[2] * 0.5, copy_cy);
            rt.frame(1. / 60.);
            assert!(rect_of(&rt, "prompt-footer-items").opacity > 0.99);

            // Copied feedback keeps the unified footer row calmly visible (monochrome tick, no lone
            // detached icon floating without its siblings) until the 2s feedback window ends.
            rt.update({
                let id = id.clone();
                move |s, _| s.feed.copied = Some(id)
            });
            rt.pointer_move(1., 1.);
            rt.frame(1. / 60.);
            assert!(rect_of(&rt, "prompt-footer-items").opacity > 0.99);
            assert!(rt.find("tick").is_some());

            // Right-clicking the bubble opens the bubble context menu (timestamp + Copy / Delete).
            let bx = bubble.rect[0] + bubble.rect[2] * 0.5;
            let by = bubble.rect[1] + bubble.rect[3] * 0.5;
            rt.pointer_move(bx, by);
            rt.secondary_down(bx, by);
            rt.secondary_up(bx, by);
            rt.frame(1. / 60.);
            assert!(matches!(
                rt.state.actions,
                Some(crate::ContextMenu::Message { .. })
            ));
            assert!(rt.find("menu-copy").is_some());
            assert!(rt.find("menu-delete").is_some());
            rt.update(|s, _| s.actions = None);
            rt.frame(1. / 60.);

            // Delete confirmation opens OpenCode's centered `<Dialog fit>` overlay with zero bubble reflow.
            rt.update({
                let id = id.clone();
                move |s, tx| {
                    s.feed.confirm = Some(id);
                    tx.instant();
                }
            });
            rt.frame(1. / 60.);
            let confirm = rect_of(&rt, "delete-question");
            let bubble_after = rect_of(&rt, "bubble");
            assert!(confirm.opacity > 0.99);
            assert!(rt.find("cancel").is_some() && rt.find("confirm").is_some());
            assert!(
                confirm.rect[0] >= 0. && confirm.rect[0] + confirm.rect[2] <= width + 0.5,
                "delete dialog should stay within viewport [0, {width}]: confirm={:?}",
                confirm.rect
            );
            assert_eq!(
                bubble_after.rect, bubble.rect,
                "delete confirmation must not reflow bubble"
            );
        }
    }

    // Floating FindBar is compact and pinned top-right (never a full-width slab).
    let temp = tempfile::tempdir().unwrap();
    let mut store = feral::board::Board::new(temp.path().join("feed"));
    store.add(b"First message", false).unwrap();
    store.add(b"Second message", false).unwrap();
    let mut rt = app(temp.path().into(), true).headless_runtime((544., 434.), Env::new(true, 2.));
    until(&mut rt, |s| s.feed.loaded);
    cmd(&mut rt, "f");
    let bar = rect_of(&rt, "feed-search");
    assert!(
        bar.rect[2] <= 253. && bar.rect[0] > 200. && bar.rect[0] + bar.rect[2] <= 544.,
        "find bar should float compactly at top-right: {:?}",
        bar.rect
    );
    assert!(rt.state.feed.search.focused);
}

#[test]
fn trayless_escape_and_close_quit_cleanly_and_blur_saves_in_background() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = app(dir.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
    until(&mut rt, |s| s.feed.loaded);
    assert!(rt.state.tray.is_none());

    // Blur dispatches non-blocking background note saves without quitting or hiding.
    cmd(&mut rt, "1");
    rt.key(KeyEvent::from(Key::Text("Saved on blur".into())));
    rt.frame(1. / 60.);
    rt.window_focus(false);
    until(&mut rt, |s| !s.editor.is_dirty(0));
    assert_eq!(rt.take_shell_request(), None);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tab1.md")).unwrap(),
        "Saved on blur"
    );

    // Esc without a tray flushes and requests quit instead of stranding a hidden window.
    rt.window_focus(true);
    rt.key(KeyEvent::from(Key::Text(" + Esc".into())));
    rt.frame(1. / 60.);
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1. / 60.);
    assert_eq!(
        rt.take_shell_request(),
        Some(rune::Shell::Quit),
        "Esc without a tray should quit cleanly instead of hiding"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tab1.md")).unwrap(),
        "Saved on blur + Esc"
    );

    // Custom fake close controls are removed in favor of native OS window chrome.
    assert!(rt.find("close").is_none());
    assert!(rt.find("traffic-light-close").is_none());

    // Native window close request without a tray flushes and allows close.
    let dir2 = tempfile::tempdir().unwrap();
    let mut rt2 = app(dir2.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
    until(&mut rt2, |s| s.feed.loaded);
    cmd(&mut rt2, "2");
    rt2.key(KeyEvent::from(Key::Text("Saved on native close".into())));
    rt2.frame(1. / 60.);
    assert_eq!(
        rt2.request_close(),
        rune::CloseResponse::Close,
        "Native close without a tray should flush and allow closing"
    );
    assert_eq!(
        std::fs::read_to_string(dir2.path().join("tab2.md")).unwrap(),
        "Saved on native close"
    );

    // Cmd/Ctrl+W without a tray flushes and requests quit.
    let dir3 = tempfile::tempdir().unwrap();
    let mut rt3 = app(dir3.path().into(), true).headless_runtime((544., 434.), Env::new(true, 1.));
    until(&mut rt3, |s| s.feed.loaded);
    cmd(&mut rt3, "3");
    rt3.key(KeyEvent::from(Key::Text("Saved on Cmd+W".into())));
    rt3.frame(1. / 60.);
    cmd(&mut rt3, "w");
    assert_eq!(
        rt3.take_shell_request(),
        Some(rune::Shell::Quit),
        "Cmd/Ctrl+W without a tray should quit cleanly"
    );
    assert_eq!(
        std::fs::read_to_string(dir3.path().join("tab3.md")).unwrap(),
        "Saved on Cmd+W"
    );
}

#[test]
fn native_chrome_toolbar_clears_os_insets_without_overlap() {
    let rect_of = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("Missing element: {key}"))
            .rect
    };

    let cases = [
        ("macos-ltr", 76.0_f32, 0.0_f32, 76.0_f32, 4.0_f32),
        ("linux-kde-right", 0.0, 115.0, 0.0, 0.0),
        ("linux-gnome-right", 0.0, 41.0, 0.0, 0.0),
        ("linux-left", 115.0, 0.0, 0.0, 0.0),
        ("fullscreen-ssd", 0.0, 0.0, 0.0, 0.0),
    ];

    for (width, height) in [
        (640.0_f32, 520.0_f32),
        (544.0_f32, 434.0_f32),
        (380.0_f32, 302.0_f32),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tab1.md"), "Alpha note").unwrap();
        let mut rt =
            app(dir.path().into(), true).headless_runtime((width, height), Env::new(true, 2.));
        until(&mut rt, |s| s.feed.loaded);
        rt.update(|s, _| {
            s.inbox.unread.insert("unread-check".into());
        });

        for (label, leading, trailing, titlebar_inset, clearance) in cases {
            let mut insets = rune::ChromeInsets::default();
            insets.leading = leading;
            insets.trailing = trailing;
            insets.height = if leading > 0. || trailing > 0. {
                40.
            } else {
                0.
            };
            rt.set_titlebar_inset(titlebar_inset);
            rt.set_chrome_insets(insets);

            // Notes page: single-row 1–7 | Drop navigation inside the 40pt titlebar
            // with no unread dot on Drop and zero chrome overlap.
            cmd(&mut rt, "1");
            rt.frame(1. / 60.);
            assert!(
                rt.find("close").is_none(),
                "{label} {width}x{height}: fake close removed"
            );
            assert!(
                rt.find("dot-ring").is_none(),
                "{label} {width}x{height}: monochrome note switcher must not render outline rings"
            );
            assert!(
                rt.find("mode-switch").is_none(),
                "{label} {width}x{height}: 2-row segmented mode switch removed"
            );
            assert!(
                rt.find("unread").is_none(),
                "{label} {width}x{height}: Drop button must not render an unread dot"
            );

            let toolbar = rect_of(&rt, "toolbar");
            let dot0 = rect_of(&rt, "dot-0");
            let dot6 = rect_of(&rt, "dot-6");
            let drop = rect_of(&rt, "drop");
            let settings = rect_of(&rt, "settings-toggle");
            let min_x = leading + clearance;
            let max_x = width - trailing - clearance;
            let controls_on_left = trailing > leading;
            assert!(
                toolbar[3] <= 40.5
                    && dot0[1] >= 0.
                    && dot0[1] + dot0[3] <= 40.5
                    && drop[1] >= 0.
                    && drop[1] + drop[3] <= 40.5
                    && ((dot0[1] + dot0[3] * 0.5) - (drop[1] + drop[3] * 0.5)).abs() <= 0.5,
                "{label} {width}x{height}: 1–7 and Drop must share one aligned row in the 40pt toolbar: toolbar={toolbar:?} dot0={dot0:?} drop={drop:?}"
            );
            assert!(
                dot0[0] + dot0[2] < dot6[0],
                "{label} {width}x{height}: 1–7 slots ordered left-to-right: dot0={dot0:?} dot6={dot6:?}"
            );
            assert!(
                dot6[0] + dot6[2] < drop[0],
                "{label} {width}x{height}: 1–7 slots overlap Drop: dot6={dot6:?} drop={drop:?}"
            );
            if controls_on_left {
                assert!(
                    settings[0] >= min_x - 0.5,
                    "{label} {width}x{height}: Settings overlaps leading inset {min_x}: {settings:?}"
                );
                assert!(
                    settings[0] + settings[2] < dot0[0],
                    "{label} {width}x{height}: Settings overlaps dot-0: settings={settings:?} dot0={dot0:?}"
                );
                assert!(
                    drop[0] + drop[2] <= max_x + 0.5,
                    "{label} {width}x{height}: Drop overlaps trailing inset {max_x}: {drop:?}"
                );
            } else {
                assert!(
                    dot0[0] >= min_x - 0.5,
                    "{label} {width}x{height}: dot-0 overlaps leading inset {min_x}: {dot0:?}"
                );
                assert!(
                    drop[0] + drop[2] < settings[0],
                    "{label} {width}x{height}: Drop overlaps Settings: drop={drop:?} settings={settings:?}"
                );
                assert!(
                    settings[0] + settings[2] <= max_x + 0.5,
                    "{label} {width}x{height}: Settings overlaps trailing inset {max_x}: {settings:?}"
                );
            }

            // Empty note opens as a clean blank canvas (no "Start typing…" placeholder).
            cmd(&mut rt, "2");
            rt.frame(1. / 60.);
            assert!(
                !rt.elements().into_iter().any(|e| e
                    .text
                    .as_deref()
                    .is_some_and(|t| t.contains("Start typing"))),
                "empty note must have no placeholder text"
            );

            // Drop page: single-row 1–7 | Drop stays visible with pure typographic Drop pill,
            // zero chrome overlap, and 1-click jump back to any note.
            press(&mut rt, "drop");
            rt.frame(1. / 60.);
            assert_eq!(rt.state.page, Page::Feed);
            assert!(
                !rt.elements()
                    .into_iter()
                    .any(|e| e.path.contains("/drop/") && e.role == "icon"),
                "{label} {width}x{height}: Drop button must be pure typographic without an icon"
            );
            let drop_dot0 = rect_of(&rt, "dot-0");
            let drop_dot6 = rect_of(&rt, "dot-6");
            let drop_btn = rect_of(&rt, "drop");
            let drop_settings = rect_of(&rt, "settings-toggle");
            if controls_on_left {
                assert!(
                    drop_settings[0] >= min_x - 0.5
                        && drop_settings[0] + drop_settings[2] < drop_dot0[0]
                        && drop_dot6[0] + drop_dot6[2] < drop_btn[0]
                        && drop_btn[0] + drop_btn[2] <= max_x + 0.5,
                    "{label} {width}x{height}: Drop toolbar overlap: settings={drop_settings:?} dot0={drop_dot0:?} dot6={drop_dot6:?} drop={drop_btn:?}"
                );
            } else {
                assert!(
                    drop_dot0[0] >= min_x - 0.5
                        && drop_dot6[0] + drop_dot6[2] < drop_btn[0]
                        && drop_btn[0] + drop_btn[2] < drop_settings[0]
                        && drop_settings[0] + drop_settings[2] <= max_x + 0.5,
                    "{label} {width}x{height}: Drop toolbar overlap: dot0={drop_dot0:?} dot6={drop_dot6:?} drop={drop_btn:?} settings={drop_settings:?}"
                );
            }
            press(&mut rt, "dot-3");
            rt.frame(1. / 60.);
            assert_eq!(rt.state.page, Page::Note);
            assert_eq!(rt.state.editor.active, 3);
            rt.update(|s, _| {
                s.inbox.unread.insert("unread-check".into());
            });

            // Settings page: Back clears leading inset, title never collides with Back or trailing inset,
            // and 1–7 | Drop navigation is hidden.
            rt.update(|s, tx| s.switch(Page::Settings, tx));
            rt.frame(1. / 60.);
            assert!(
                rt.find("nav").is_none() && rt.find("dot-0").is_none() && rt.find("drop").is_none(),
                "{label} {width}x{height}: Settings hides 1–7 | Drop nav"
            );
            let back = rect_of(&rt, "back");
            let title = rect_of(&rt, "settings-title");
            assert!(
                back[0] >= min_x - 0.5,
                "{label} {width}x{height}: Back overlaps leading inset {min_x}: {back:?}"
            );
            assert!(
                back[0] + back[2] <= title[0] + 0.5,
                "{label} {width}x{height}: Back overlaps Settings title: back={back:?} title={title:?}"
            );
            assert!(
                title[0] + title[2] <= max_x + 0.5,
                "{label} {width}x{height}: Settings title overlaps trailing inset {max_x}: {title:?}"
            );

            // Bare toolbar area initiates native window dragging (advance clock past double-click window).
            rt.frame(1.0);
            let drag_x = (back[0] + back[2] + title[0]) * 0.5;
            rt.pointer_move(drag_x, 20.);
            rt.pointer_down(drag_x, 20.);
            rt.pointer_move(drag_x + 8., 20.);
            rt.frame(1. / 60.);
            let dragged = rt.take_titlebar_action();
            rt.pointer_up(drag_x + 8., 20.);
            rt.frame(1. / 60.);
            assert_eq!(
                dragged,
                Some(rune::TitlebarAction::Drag),
                "{label} {width}x{height}: empty toolbar band should drag the window"
            );

            // Double-clicking bare toolbar area invokes native zoom/maximize.
            rt.frame(1.0);
            rt.pointer_move(drag_x, 20.);
            rt.pointer_down(drag_x, 20.);
            rt.pointer_up(drag_x, 20.);
            let _ = rt.take_titlebar_action();
            rt.frame(1. / 60.);
            rt.pointer_down(drag_x, 20.);
            rt.pointer_up(drag_x, 20.);
            assert_eq!(
                rt.take_titlebar_action(),
                Some(rune::TitlebarAction::DoubleClick),
                "{label} {width}x{height}: double-clicking bare toolbar should zoom/maximize"
            );
        }
    }
}

#[test]
fn clicking_image_opens_in_app_preview_with_copy_and_external_viewer() {
    let temp = tempfile::tempdir().unwrap();
    let feed_dir = temp.path().join("feed");
    let mut store = feral::board::Board::new(feed_dir.clone());
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(2560, 1440)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let item = store.add(png.get_ref(), true).unwrap();
    assert_eq!(item.preview, "2560 × 1440");

    let mut rt = app(temp.path().into(), true).headless_runtime((544., 434.), Env::new(true, 2.));
    until(&mut rt, |s| {
        s.feed.loaded && s.feed.thumbnails.contains_key(&item.id)
    });

    // Clicking the image preview opens the in-app lightbox (no external app launched)
    // and loads the high-resolution preview asynchronously.
    press(&mut rt, "photo");
    assert!(rt.take_path_requests().is_empty());
    assert!(rt.find("lightbox-image").is_some());
    assert!(rt.find("lightbox-copy").is_some());
    assert!(rt.find("lightbox-open").is_some());
    assert!(rt.find("lightbox-close").is_some());
    until(&mut rt, |s| {
        s.feed
            .lightbox
            .as_ref()
            .is_some_and(|p| p.id == item.id && p.pixels.is_some())
    });

    // Cmd/Ctrl+C while previewing copies the full-resolution original PNG directly.
    cmd(&mut rt, "c");
    until(&mut rt, |s| s.test_clip.is_some());
    assert!(matches!(rt.state.test_clip.take(), Some(Clip::Png(bytes)) if bytes == *png.get_ref()));
    assert!(rt.find("tick").is_some());

    // The external-open button inside the preview still opens the full PNG in the OS viewer.
    press(&mut rt, "lightbox-open");
    let requests = rt.take_path_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].action, rune::PathAction::Open);
    assert_eq!(requests[0].path, feed_dir.join(&item.id));

    // Esc closes the in-app preview without hiding or quitting the window.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1. / 60.);
    assert!(rt.state.feed.lightbox.is_none());
    assert!(rt.find("lightbox-image").is_none());
    assert_eq!(rt.take_shell_request(), None);

    // Right-clicking the image offers Preview, Open in viewer, Copy, and Delete.
    let (px, py) = rt.find("photo").expect("photo element");
    rt.pointer_move(px, py);
    rt.secondary_down(px, py);
    rt.secondary_up(px, py);
    rt.frame(1. / 60.);
    assert!(rt.find("menu-preview").is_some());
    assert!(rt.find("menu-open").is_some());
    assert!(rt.find("menu-copy").is_some());
    assert!(rt.find("menu-delete").is_some());
    press(&mut rt, "menu-preview");
    assert!(rt.state.actions.is_none());
    assert!(rt.find("lightbox-image").is_some());
    press(&mut rt, "lightbox-close");
    assert!(rt.state.feed.lightbox.is_none());

    // The hover Copy control still copies the full-resolution PNG directly without opening preview.
    press(&mut rt, &format!("copy-{}", item.id));
    until(&mut rt, |s| s.test_clip.is_some());
    assert!(matches!(rt.state.test_clip.take(), Some(Clip::Png(bytes)) if bytes == *png.get_ref()));
    assert!(rt.state.feed.lightbox.is_none());
}

#[test]
fn window_size_defaults_persists_clamps_and_ignores_maximized_or_fullscreen() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_window_size(dir.path()), (640., 520.));

    // Corrupt or invalid saved files fall back to the default size, while valid extremes clamp.
    assert_eq!(parse_window_size("not a size"), None);
    assert_eq!(parse_window_size("640 520 extra"), None);
    assert_eq!(parse_window_size("-10 500"), None);
    assert_eq!(parse_window_size("NaN 500"), None);
    assert_eq!(parse_window_size("120 80"), Some(MIN_WINDOW_SIZE));
    assert_eq!(parse_window_size("9000 5000"), Some(MAX_SAVED_WINDOW_SIZE));

    let mut rt =
        app(dir.path().into(), true).headless_runtime(DEFAULT_WINDOW_SIZE, Env::new(true, 2.));
    until(&mut rt, |s| s.feed.loaded);

    // Initial geometry matching the default size should not create a saved file.
    rt.update(|s, tx| {
        assert!(!s.window_geometry(
            WindowGeometry::from_parts((1280, 1040), 2.0, true, false, false),
            tx,
        ));
    });
    assert!(!dir.path().join(WINDOW_SIZE_FILE).exists());

    // Resizing on a 2x display converts physical pixels to logical points and debounces the save.
    rt.update(|s, tx| {
        assert!(!s.window_geometry(
            WindowGeometry::from_parts((1520, 1200), 2.0, true, false, false),
            tx,
        ));
    });
    assert_eq!(rt.state.window_size_pending, Some((760., 600.)));
    assert!(!dir.path().join(WINDOW_SIZE_FILE).exists());

    // Maximized, full-screen, and zero-area (minimized) samples must not clobber the pending size.
    rt.update(|s, tx| {
        s.window_geometry(
            WindowGeometry::from_parts((2560, 1440), 1.0, true, true, false),
            tx,
        );
        s.window_geometry(
            WindowGeometry::from_parts((2560, 1440), 1.0, true, false, true),
            tx,
        );
        s.window_geometry(
            WindowGeometry::from_parts((0, 0), 1.0, true, false, false),
            tx,
        );
    });
    assert_eq!(rt.state.window_size_pending, Some((760., 600.)));

    // Advancing past the debounce timer persists the logical size atomically.
    rt.frame(WINDOW_SIZE_DEBOUNCE_SECS + 0.1);
    assert_eq!(rt.state.window_size_pending, None);
    assert_eq!(load_window_size(dir.path()), (760., 600.));

    // Resizing and immediately blurring flushes without waiting for the debounce timer.
    rt.update(|s, tx| {
        s.window_geometry(
            WindowGeometry::from_parts((820, 640), 1.0, true, false, false),
            tx,
        );
    });
    assert_eq!(rt.state.window_size_pending, Some((820., 640.)));
    rt.window_focus(false);
    assert_eq!(rt.state.window_size_pending, None);
    assert_eq!(load_window_size(dir.path()), (820., 640.));

    // A fresh app instance reading the same storage directory picks up the saved size.
    let reopened = app(dir.path().into(), true).headless_runtime((820., 640.), Env::new(true, 1.));
    assert_eq!(reopened.state.window_size_saved, (820., 640.));
}
