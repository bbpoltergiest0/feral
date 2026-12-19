# Using Feral

Click a numbered slot to write a note. The first line is its title. Right-click the top bar for search and settings.

| Action | macOS | Linux |
| --- | --- | --- |
| Open Notes from any app | ⌘, | Ctrl+Alt+, |
| Open Drop from any app | ⌘. | Ctrl+Alt+. |
| Return to the last note | ⌘, | Ctrl+, |
| Switch notes | ⌘1–7 | Ctrl+1–7 |
| Focus the Drop composer | ⌘. or ⌘8 | Ctrl+. or Ctrl+8 |
| Find a note by title | ⌘K | Ctrl+K |
| Search the current view | ⌘F | Ctrl+F |
| Paste | ⌘V or ⌘⇧V | Ctrl+V or Ctrl+Shift+V |
| Send text | Return | Enter |
| Settings | ⌘⇧, | Ctrl+Shift+, |
| Dismiss or hide | Esc or ⌘W | Esc or Ctrl+W |
| Quit | ⌘Q | Ctrl+Q |

On macOS, change or clear global shortcuts in Feral’s settings. On Linux, use the desktop’s shortcut settings if it supports XDG Global Shortcuts.

## Sending a drop

Paste text or a link into Drop, edit it and press Return or Enter. **Pasting an image sends it immediately.** Hover over a drop to copy or delete it. Text can be up to 256 KiB. PNGs can be up to 8 MiB, 40 megapixels and 16,384 pixels per side.

Feral reads the clipboard on request. It checks for private clipboard markers, but some apps omit them. Keep sensitive content out of Drop. Notifications show counts only.

After [pairing](relay.md), wait for **Up to date** in Settings before closing the sender’s lid. Pending changes upload when Feral is running and can reach the relay. Backups may retain deleted items.

## Install

Start with the [release build](../README.md#build-and-run).

### macOS

Move `Feral.app` to Applications. Its command-line executable is `/Applications/Feral.app/Contents/MacOS/feral`. Xcode 26+ builds the layered icon. Command Line Tools use the flat icon.

### Linux

Feral loads the Wayland client and xkbcommon libraries at runtime. On Debian or Ubuntu install `libwayland-client0` and `libxkbcommon0`. Add `libxkbcommon-x11-0` for X11.

Extract the archive and put `feral` on your `PATH`. For desktop integration, install these files under `$XDG_DATA_HOME` (usually `~/.local/share`).

| Archive file | Destination directory |
| --- | --- |
| `com.local.feral.desktop` | `applications/` |
| `assets/feral.svg` | `icons/hicolor/scalable/apps/` |
| `assets/com.local.feral.tray-symbolic.svg` | `icons/hicolor/scalable/status/` |

If the launcher cannot find `feral`, set `Exec` in the desktop file to the executable’s absolute path.

## Data directory

- macOS uses `~/Library/Application Support/Feral`.
- Linux uses `$XDG_DATA_HOME/feral`, usually `~/.local/share/feral`.

Keep this directory out of synced folders. Each machine has its own private `identity` file. Only `feed/` participates in replication.

For an isolated preview, set `FERAL_STORAGE_DIR` to a disposable directory. This disables automatic sync, global shortcuts and notifications. To render sample views without opening a desktop window, run `python3 scripts/preview-gallery.py --render --cpu`.
