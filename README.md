<h1 align="center"><img src="assets/feral.svg" alt="" width="40" align="top"> Feral</h1>

<p align="center">A scratchpad for macOS and Linux. Keep notes local and send text, links or images between computers.</p>

[![Switching between three notes in Feral, then using Drop to sync text and a photo between two computers](docs/feral.webp)](https://cdn.jsdelivr.net/gh/bbpoltergiest0/feral@main/docs/feral.mp4)

<p align="center">
  <sub><a href="https://www.akashicbooks.com/catalog/gef_proofs/#attachment_33646">H.R. of Bad Brains at CBGB</a>, New York City, circa 1982. Photograph © <a href="https://burningflags.com/contact/">Glen E. Friedman</a>. Feral’s MIT license excludes this photograph.</sub>
</p>

<p align="center">
  <a href="https://cdn.jsdelivr.net/gh/bbpoltergiest0/feral@main/docs/feral.mp4">Watch the full demo (18s)</a> ·
  <a href="https://github.com/bbpoltergiest0/feral/raw/refs/heads/main/docs/feral.mp4">Download MP4 (1080p)</a> ·
  <a href="docs/desktop.md">Shortcuts</a> ·
  <a href="docs/relay.md">Pair computers</a> ·
  <a href="LICENSE">MIT license</a>
</p>

## Build and run

Start with Rust 1.99+, Cargo, Git and a native linker. Install Xcode Command Line Tools on macOS 14+ or the [Wayland and X11 runtime libraries](docs/desktop.md#linux) on Linux.

```sh
cargo run --locked --bin feral
```

Run `cargo test --locked` for tests. The release script `./build-desktop.sh` creates `Feral.app` on macOS or `feral-linux-<arch>.tar.gz` on Linux.

## Architecture

The [desktop app](src/main.rs) is written in Rust with [Rune](https://github.com/anomalyco/rune). Both views work offline.

- **[Notes](src/notes.rs)** saves seven Markdown files locally, one per numbered slot.
- **[Drop](src/board.rs)** keeps the last 30 text snippets, links and images. Feral reads your clipboard only when you paste.
- **[Sync](src/sync.rs)** exchanges Drop items and deletions with an optional [self-hosted relay](src/bin/feral-relay.rs). Your computers can connect at different times.

Connections are encrypted. The relay and paired computers can read stored drops.

[Build the relay](docs/relay.md#build-the-relay) · [Third-party notices](NOTICE.txt)
