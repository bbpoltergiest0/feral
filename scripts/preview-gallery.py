#!/usr/bin/env python3
"""Headless Rune visual preview renderer and auto-reloading gallery for Feral.

Renders PNG snapshots across Feral's key views (dark, light, and compact) using
Rune's headless `--snap` tooling. Serve the snapshots in a local browser gallery
that reloads when they change.

Uses the Python 3 standard library.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import html
import http.server
import json
import os
import queue
import shutil
import signal
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid
import webbrowser
from dataclasses import dataclass, field
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CACHE_DIR = Path(os.environ.get("XDG_CACHE_HOME") or (Path.home() / ".cache")) / "feral-preview-gallery"
DEFAULT_LOCK = CACHE_DIR / "build.lock"
DEFAULT_OUT = CACHE_DIR / "snapshots"
DEFAULT_PORT = 43180

DEFAULT_SHOTS: list[dict[str, str]] = [
    {"id": "notes-dark", "scene": "notes", "title": "Notes", "theme": "dark", "size": "640x520", "group": "standard"},
    {"id": "notes-light", "scene": "notes", "title": "Notes", "theme": "light", "size": "640x520", "group": "standard"},
    {"id": "chat-dark", "scene": "chat", "title": "Chat", "theme": "dark", "size": "640x520", "group": "standard"},
    {"id": "chat-light", "scene": "chat", "title": "Chat", "theme": "light", "size": "640x520", "group": "standard"},
    {"id": "chat-hover-dark", "scene": "chat-hover", "title": "Chat Hover", "theme": "dark", "size": "640x520", "group": "standard"},
    {"id": "chat-hover-light", "scene": "chat-hover", "title": "Chat Hover", "theme": "light", "size": "640x520", "group": "standard"},
    {"id": "settings-dark", "scene": "settings", "title": "Settings", "theme": "dark", "size": "640x520", "group": "standard"},
    {"id": "settings-light", "scene": "settings", "title": "Settings", "theme": "light", "size": "640x520", "group": "standard"},
    {"id": "search-dark", "scene": "search", "title": "Search", "theme": "dark", "size": "640x520", "group": "standard"},
    {"id": "search-light", "scene": "search", "title": "Search", "theme": "light", "size": "640x520", "group": "standard"},
    {"id": "notes-compact-dark", "scene": "notes", "title": "Notes (Compact)", "theme": "dark", "size": "380x302", "group": "compact"},
    {"id": "notes-compact-light", "scene": "notes", "title": "Notes (Compact)", "theme": "light", "size": "380x302", "group": "compact"},
    {"id": "chat-compact-dark", "scene": "chat", "title": "Chat (Compact)", "theme": "dark", "size": "380x302", "group": "compact"},
    {"id": "chat-compact-light", "scene": "chat", "title": "Chat (Compact)", "theme": "light", "size": "380x302", "group": "compact"},
]


@dataclass
class GalleryState:
    version: int = 1
    status: str = "starting"  # starting | building | rendering | ready | error
    message: str = "Initializing preview gallery..."
    error: str = ""
    build_ms: int = 0
    render_ms: int = 0
    updated_at: str = ""
    shots: list[dict[str, str]] = field(default_factory=list)
    lock: threading.Lock = field(default_factory=threading.Lock)
    subscribers: set[queue.Queue[str]] = field(default_factory=set)

    def snapshot_json(self) -> str:
        with self.lock:
            payload = {
                "version": self.version,
                "status": self.status,
                "message": self.message,
                "error": self.error,
                "build_ms": self.build_ms,
                "render_ms": self.render_ms,
                "updated_at": self.updated_at,
                "shots": list(self.shots),
            }
        return json.dumps(payload)

    def update(self, **kwargs: object) -> None:
        with self.lock:
            for k, v in kwargs.items():
                setattr(self, k, v)
            self.version += 1
            payload = json.dumps(
                {
                    "version": self.version,
                    "status": self.status,
                    "message": self.message,
                    "error": self.error,
                    "build_ms": self.build_ms,
                    "render_ms": self.render_ms,
                    "updated_at": self.updated_at,
                    "shots": list(self.shots),
                }
            )
            dead: list[queue.Queue[str]] = []
            for q in self.subscribers:
                try:
                    q.put_nowait(payload)
                except queue.Full:
                    dead.append(q)
            for q in dead:
                self.subscribers.discard(q)

    def subscribe(self) -> queue.Queue[str]:
        q: queue.Queue[str] = queue.Queue(maxsize=16)
        with self.lock:
            self.subscribers.add(q)
        return q

    def unsubscribe(self, q: queue.Queue[str]) -> None:
        with self.lock:
            self.subscribers.discard(q)


def cargo_env() -> dict[str, str]:
    env = os.environ.copy()
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    path_parts = env.get("PATH", "").split(os.pathsep) if env.get("PATH") else []
    if cargo_bin not in path_parts:
        env["PATH"] = f"{cargo_bin}{os.pathsep}{env.get('PATH', '')}"
    return env


def seed_storage_dir(storage_dir: Path) -> None:
    """Populate an isolated preview FERAL_STORAGE_DIR with realistic notes & chat."""
    storage_dir.mkdir(parents=True, exist_ok=True)
    feed_dir = storage_dir / "feed"
    feed_dir.mkdir(parents=True, exist_ok=True)

    notes = {
        "tab1.md": "Weekend plans\n\n- Check the trail map\n- Charge the camera\n- Pack lunch and water\n",
        "tab2.md": "Packing list\n\n- Lunch\n- Rain jacket\n- First-aid kit\n",
        "tab3.md": "Scratch links\n\nhttps://example.org/trail-map\n",
        "tab4.md": "Shopping list\n\n- Espresso beans\n- Oat milk\n- USB-C cable\n",
    }
    for name, body in notes.items():
        (storage_dir / name).write_text(body, encoding="utf-8")

    now_ms = int(time.time() * 1000)
    messages = [
        (now_ms - 180_000, False, "Could you send me the trail map?"),
        (now_ms - 120_000, True, "https://example.org/trail-map"),
        (now_ms - 45_000, False, "Got it. Meet at the visitor center at 9."),
        (now_ms - 10_000, True, "Sounds good. I'll bring lunch."),
    ]
    for ts, outgoing, text in messages:
        item_id = f"{ts:020d}-{uuid.uuid4()}.txt"
        path = feed_dir / item_id
        path.write_text(text, encoding="utf-8")
        if outgoing and hasattr(os, "setxattr"):
            try:
                os.setxattr(path, "user.feral.sent", b"1")
            except OSError:
                pass


def build_preview_binary(
    repo: Path,
    target_dir: Path | None,
    jobs: int,
    features: str,
    lock_file: Path,
) -> tuple[bool, Path, int, str]:
    cmd: list[str] = []
    if shutil.which("flock"):
        lock_file.parent.mkdir(parents=True, exist_ok=True)
        cmd.extend(["flock", "-w", "600", str(lock_file)])
    cmd.extend(["cargo", "build", "--locked", "--bin", "feral", "-j", str(jobs)])
    if features:
        cmd.extend(["--features", features])
    if target_dir is not None:
        cmd.extend(["--target-dir", str(target_dir)])

    t0 = time.monotonic()
    proc = subprocess.run(
        cmd,
        cwd=repo,
        env=cargo_env(),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    resolved_target = target_dir or Path(os.environ.get("CARGO_TARGET_DIR") or (repo / "target"))
    bin_path = resolved_target / "debug" / "feral"
    return proc.returncode == 0, bin_path, elapsed_ms, proc.stdout


def discover_scenes(bin_path: Path, storage_dir: Path) -> set[str] | None:
    env = cargo_env()
    env["FERAL_STORAGE_DIR"] = str(storage_dir)
    env["RUNE_CPU_FIRST"] = "only"
    try:
        proc = subprocess.run(
            [str(bin_path), "--list-scenes"],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if proc.returncode != 0:
        return None
    scenes: set[str] = set()
    for line in proc.stdout.splitlines():
        token = line.strip().split(" ", 1)[0].strip()
        if token and not token.startswith(("scene", "Scene", "Usage", "error", "warning")):
            scenes.add(token)
    return scenes or None


def render_single_shot(
    bin_path: Path,
    out_dir: Path,
    shot: dict[str, str],
    scale: float,
    cpu_only: bool,
    available_scenes: set[str] | None,
) -> tuple[dict[str, str], str | None]:
    out_png = out_dir / f"{shot['id']}.png"
    tmp_png = out_dir / f".{shot['id']}.{os.getpid()}.{threading.get_ident()}.tmp.png"
    with tempfile.TemporaryDirectory(prefix="feral-snap-") as tmp_storage:
        storage_path = Path(tmp_storage)
        scene = shot.get("scene", "")
        if scene and available_scenes is not None and scene not in available_scenes:
            return shot, f"scene '{scene}' not registered (available: {', '.join(sorted(available_scenes))})"
        # Keep FERAL_STORAGE_DIR empty for `--scene` renders so every scene's
        # built-in preview_scenes fixtures render identically without disk items
        # from `Feed::new` interfering.
        if not scene:
            seed_storage_dir(storage_path)
        env = cargo_env()
        env["FERAL_STORAGE_DIR"] = str(storage_path)
        if cpu_only:
            env["RUNE_CPU_FIRST"] = "only"
        cmd = [
            str(bin_path),
            "--snap",
            str(tmp_png),
            "--theme",
            shot["theme"],
            "--size",
            shot["size"],
            "--scale",
            str(scale),
            "--settle",
        ]
        if scene:
            cmd.extend(["--scene", scene])

        try:
            proc = subprocess.run(
                cmd,
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                timeout=30,
            )
        except subprocess.TimeoutExpired:
            tmp_png.unlink(missing_ok=True)
            return shot, f"timed out rendering {shot['id']}"

        if proc.returncode != 0 or not tmp_png.is_file():
            tmp_png.unlink(missing_ok=True)
            detail = (proc.stdout or "").strip().splitlines()
            tail = detail[-1] if detail else f"exit code {proc.returncode}"
            return shot, f"{shot['id']}: {tail}"

        os.replace(tmp_png, out_png)
        return (
            {
                **shot,
                "file": out_png.name,
                "mtime": str(int(out_png.stat().st_mtime_ns)),
            },
            None,
        )


def scan_existing_pngs(out_dir: Path) -> list[dict[str, str]]:
    shots: list[dict[str, str]] = []
    if not out_dir.is_dir():
        return shots
    for path in sorted(out_dir.glob("*.png")):
        if path.name.startswith("."):
            continue
        stem = path.stem
        theme = "light" if stem.endswith("-light") else ("dark" if stem.endswith("-dark") else "dark")
        group = "compact" if "compact" in stem else "standard"
        title = stem.replace("-dark", "").replace("-light", "").replace("-", " ").title()
        shots.append(
            {
                "id": stem,
                "scene": stem,
                "title": title,
                "theme": theme,
                "size": "380x302" if group == "compact" else "640x520",
                "group": group,
                "file": path.name,
                "mtime": str(int(path.stat().st_mtime_ns)),
            }
        )
    return shots


def compute_tree_fingerprint(paths: list[Path]) -> tuple[tuple[str, int, int], ...]:
    items: list[tuple[str, int, int]] = []
    for root in paths:
        if root.is_file():
            try:
                st = root.stat()
                items.append((str(root), st.st_mtime_ns, st.st_size))
            except OSError:
                pass
        elif root.is_dir():
            for p in sorted(root.rglob("*")):
                if p.is_file() and not p.name.startswith("."):
                    try:
                        st = p.stat()
                        items.append((str(p), st.st_mtime_ns, st.st_size))
                    except OSError:
                        pass
    return tuple(items)


def build_shot_list(scene_filter: str | None) -> list[dict[str, str]]:
    if not scene_filter:
        return list(DEFAULT_SHOTS)
    wanted = [s.strip() for s in scene_filter.split(",") if s.strip()]
    known_scenes = {s["scene"] for s in DEFAULT_SHOTS}
    shots = [s for s in DEFAULT_SHOTS if s["scene"] in wanted]
    for name in wanted:
        if name not in known_scenes:
            title = name.replace("-", " ").title()
            shots.append({"id": f"{name}-dark", "scene": name, "title": title, "theme": "dark", "size": "640x520", "group": "standard"})
            shots.append({"id": f"{name}-light", "scene": name, "title": title, "theme": "light", "size": "640x520", "group": "standard"})
    return shots


def render_cycle(
    args: argparse.Namespace,
    out_dir: Path,
    state: GalleryState,
    shot_specs: list[dict[str, str]],
) -> bool:
    out_dir.mkdir(parents=True, exist_ok=True)
    build_ms = 0
    if args.bin:
        bin_path = Path(args.bin)
    elif args.no_build:
        target_dir = Path(args.target_dir) if args.target_dir else Path(os.environ.get("CARGO_TARGET_DIR") or (REPO_ROOT / "target"))
        bin_path = target_dir / "debug" / "feral"
    else:
        state.update(status="building", message="Building feral (--features preview)...", error="")
        ok, bin_path, build_ms, build_out = build_preview_binary(
            repo=REPO_ROOT,
            target_dir=Path(args.target_dir) if args.target_dir else None,
            jobs=args.jobs,
            features=args.features,
            lock_file=Path(args.lock_file),
        )
        if not ok:
            state.update(
                status="error",
                message=f"Build failed ({build_ms} ms)",
                error=build_out[-8000:],
                build_ms=build_ms,
                updated_at=time.strftime("%H:%M:%S"),
            )
            return False

    if not bin_path.is_file():
        state.update(
            status="error",
            message=f"Binary not found: {bin_path}",
            error=f"Expected preview binary at {bin_path}. Run without --no-build or pass --bin.",
            updated_at=time.strftime("%H:%M:%S"),
        )
        return False

    state.update(status="rendering", message=f"Rendering {len(shot_specs)} views...", build_ms=build_ms, error="")
    t0 = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="feral-probe-") as probe_dir:
        available = discover_scenes(bin_path, Path(probe_dir))

    rendered: list[dict[str, str]] = []
    errors: list[str] = []
    order = {s["id"]: idx for idx, s in enumerate(shot_specs)}
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.render_workers)) as pool:
        futs = [
            pool.submit(render_single_shot, bin_path, out_dir, spec, args.scale, args.cpu, available)
            for spec in shot_specs
        ]
        for fut in concurrent.futures.as_completed(futs):
            item, err = fut.result()
            if err:
                errors.append(err)
            else:
                rendered.append(item)

    rendered.sort(key=lambda item: order.get(item["id"], 999))
    render_ms = int((time.monotonic() - t0) * 1000)
    stamp = time.strftime("%H:%M:%S")
    if rendered:
        warn = f" ({len(errors)} skipped)" if errors else ""
        state.update(
            status="ready",
            message=f"{len(rendered)} views rendered{warn}",
            error="\n".join(errors),
            build_ms=build_ms,
            render_ms=render_ms,
            updated_at=stamp,
            shots=rendered,
        )
        return True

    state.update(
        status="error",
        message="Headless render produced 0 PNGs",
        error="\n".join(errors) or "Check that Feral is built with --features preview (rune/devtools).",
        build_ms=build_ms,
        render_ms=render_ms,
        updated_at=stamp,
    )
    return False


GALLERY_HTML = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Feral · Live Design Preview</title>
<style>
  :root {
    --bg: #131010;
    --surface: #1b1818;
    --surface-2: #242020;
    --border: rgba(255, 255, 255, 0.09);
    --border-strong: rgba(255, 255, 255, 0.16);
    --text: #f1ecec;
    --muted: #9e9797;
    --ember: #fc533a;
    --ok: #38c172;
    --err: #ff6b57;
  }
  * { box-sizing: border-box; }
  html, body { margin: 0; padding: 0; background: var(--bg); color: var(--text); font-family: -apple-system, BlinkMacSystemFont, "Inter", "SF Pro Text", sans-serif; -webkit-font-smoothing: antialiased; }
  header {
    position: sticky; top: 0; z-index: 20;
    display: flex; align-items: center; justify-content: space-between; gap: 16px; flex-wrap: wrap;
    padding: 12px 20px; background: rgba(19, 16, 16, 0.9); backdrop-filter: blur(14px);
    border-bottom: 1px solid var(--border);
  }
  .brand { display: flex; align-items: center; gap: 10px; font-weight: 600; font-size: 14px; letter-spacing: -0.01em; }
  .mark { width: 20px; height: 20px; display: inline-grid; place-items: center; }
  .status-pill {
    display: inline-flex; align-items: center; gap: 8px; padding: 4px 10px; border-radius: 999px;
    background: var(--surface); border: 1px solid var(--border); font-size: 12px; color: var(--muted);
  }
  .dot { width: 7px; height: 7px; border-radius: 50%; background: var(--muted); }
  .dot.ready { background: var(--ok); }
  .dot.building, .dot.rendering { background: var(--ember); animation: pulse 1s ease-in-out infinite; }
  .dot.error { background: var(--err); }
  @keyframes pulse { 0%, 100% { opacity: 1; transform: scale(1); } 50% { opacity: 0.45; transform: scale(0.85); } }
  .controls { display: flex; align-items: center; gap: 6px; }
  .tab {
    background: transparent; color: var(--muted); border: 1px solid transparent;
    border-radius: 7px; padding: 5px 10px; font-size: 12px; font-weight: 500; cursor: pointer;
    transition: background 120ms, color 120ms, border-color 120ms;
  }
  .tab:hover { color: var(--text); background: var(--surface); }
  .tab.active { color: var(--text); background: var(--surface-2); border-color: var(--border-strong); }
  main { max-width: 1480px; margin: 0 auto; padding: 20px; }
  .error-box {
    display: none; margin-bottom: 18px; padding: 14px 16px; border-radius: 10px;
    background: rgba(252, 83, 58, 0.08); border: 1px solid rgba(252, 83, 58, 0.35);
    color: #ffd1c8; font-family: ui-monospace, "SF Mono", Menlo, monospace; font-size: 12px;
    white-space: pre-wrap; max-height: 260px; overflow: auto;
  }
  .error-box.visible { display: block; }
  .section-title {
    font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.08em;
    color: var(--muted); margin: 8px 0 12px;
  }
  .pairs { display: flex; flex-direction: column; gap: 18px; margin-bottom: 28px; }
  .pair-row {
    background: var(--surface); border: 1px solid var(--border); border-radius: 12px; padding: 14px;
  }
  .pair-head {
    display: flex; align-items: baseline; justify-content: space-between; margin-bottom: 10px;
  }
  .pair-name { font-size: 13px; font-weight: 600; color: var(--text); }
  .pair-meta { font-size: 11px; color: var(--muted); font-family: ui-monospace, "SF Mono", monospace; }
  .pair-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(300px, 1fr)); gap: 14px; }
  .card {
    background: #0d0b0b; border: 1px solid var(--border); border-radius: 10px; overflow: hidden;
    cursor: zoom-in; transition: border-color 140ms, transform 140ms;
  }
  .card.light-stage { background: #e8e4e3; }
  .card:hover { border-color: var(--border-strong); transform: translateY(-1px); }
  .card-bar {
    display: flex; align-items: center; justify-content: space-between;
    padding: 6px 10px; font-size: 11px; color: var(--muted);
    background: var(--surface-2); border-bottom: 1px solid var(--border);
  }
  .card-body { display: grid; place-items: center; padding: 14px; min-height: 180px; }
  .card img {
    max-width: 100%; height: auto; display: block; border-radius: 9px;
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.35);
  }
  .empty { text-align: center; padding: 72px 20px; color: var(--muted); font-size: 13px; }
  .lightbox {
    position: fixed; inset: 0; z-index: 50; display: none; align-items: center; justify-content: center;
    flex-direction: column; gap: 12px; padding: 24px;
    background: rgba(10, 8, 8, 0.92); backdrop-filter: blur(12px);
  }
  .lightbox.open { display: flex; }
  .lightbox-bar {
    display: flex; align-items: center; gap: 12px; font-size: 12px; color: var(--muted);
  }
  .lightbox img { max-width: 94vw; max-height: 84vh; border-radius: 12px; box-shadow: 0 24px 64px rgba(0,0,0,0.65); }
  .lightbox.actual img { max-width: none; max-height: none; }
  .lightbox-scroll { overflow: auto; max-width: 96vw; max-height: 86vh; display: grid; place-items: center; }
</style>
</head>
<body>
<header>
  <div class="brand">
    <span class="mark" aria-hidden="true">
      <svg viewBox="0 0 24 24" width="20" height="20">
        <circle cx="19" cy="12" r="2.2" fill="#d5cecd"/>
        <circle cx="15.5" cy="18.06" r="2.2" fill="#d5cecd"/>
        <circle cx="8.5" cy="18.06" r="2.2" fill="#d5cecd"/>
        <circle cx="5" cy="12" r="2.2" fill="#d5cecd"/>
        <circle cx="8.5" cy="5.94" r="2.2" fill="#d5cecd"/>
        <circle cx="15.5" cy="5.94" r="2.2" fill="#d5cecd"/>
        <circle cx="12" cy="12" r="2.2" fill="#fc533a"/>
      </svg>
    </span>
    <span>Feral Preview</span>
    <span class="status-pill">
      <span id="statusDot" class="dot"></span>
      <span id="statusText">Connecting...</span>
    </span>
  </div>
  <div class="controls" role="tablist">
    <button class="tab active" data-filter="all">Side by Side</button>
    <button class="tab" data-filter="dark">Dark</button>
    <button class="tab" data-filter="light">Light</button>
    <button class="tab" data-filter="compact">Compact</button>
  </div>
</header>
<main>
  <pre id="errorBox" class="error-box"></pre>
  <div id="gallery"><div class="empty">Waiting for headless render...</div></div>
</main>
<div id="lightbox" class="lightbox" role="dialog" aria-modal="true">
  <div class="lightbox-bar">
    <strong id="lbTitle" style="color:var(--text)"></strong>
    <span id="lbMeta"></span>
    <button class="tab" id="lbZoom">1:1 Pixel</button>
    <button class="tab" id="lbClose">Close (Esc)</button>
  </div>
  <div class="lightbox-scroll"><img id="lbImg" alt=""></div>
</div>
<script>
(() => {
  let state = null;
  let filter = 'all';
  let flatShots = [];
  let lbIndex = -1;

  const statusDot = document.getElementById('statusDot');
  const statusText = document.getElementById('statusText');
  const errorBox = document.getElementById('errorBox');
  const gallery = document.getElementById('gallery');
  const lightbox = document.getElementById('lightbox');
  const lbImg = document.getElementById('lbImg');
  const lbTitle = document.getElementById('lbTitle');
  const lbMeta = document.getElementById('lbMeta');
  const lbZoom = document.getElementById('lbZoom');

  document.querySelectorAll('.tab[data-filter]').forEach(btn => {
    btn.addEventListener('click', () => {
      filter = btn.dataset.filter;
      document.querySelectorAll('.tab[data-filter]').forEach(b => b.classList.toggle('active', b === btn));
      render();
    });
  });

  function openLightbox(idx) {
    if (idx < 0 || idx >= flatShots.length) return;
    lbIndex = idx;
    const s = flatShots[idx];
    lbTitle.textContent = `${s.title} · ${s.theme}`;
    lbMeta.textContent = `${s.size} @2x`;
    lbImg.src = `/img/${encodeURIComponent(s.file)}?v=${encodeURIComponent(s.mtime || state.version)}`;
    lightbox.classList.add('open');
  }
  function closeLightbox() { lightbox.classList.remove('open'); lbIndex = -1; }
  document.getElementById('lbClose').addEventListener('click', closeLightbox);
  lbZoom.addEventListener('click', () => {
    const actual = lightbox.classList.toggle('actual');
    lbZoom.classList.toggle('active', actual);
  });
  lightbox.addEventListener('click', e => { if (e.target === lightbox) closeLightbox(); });
  window.addEventListener('keydown', e => {
    if (!lightbox.classList.contains('open')) return;
    if (e.key === 'Escape') closeLightbox();
    if (e.key === 'ArrowRight') openLightbox((lbIndex + 1) % flatShots.length);
    if (e.key === 'ArrowLeft') openLightbox((lbIndex - 1 + flatShots.length) % flatShots.length);
  });

  function makeCard(s, idx) {
    const src = `/img/${encodeURIComponent(s.file)}?v=${encodeURIComponent(s.mtime || state.version)}`;
    const card = document.createElement('div');
    card.className = `card ${s.theme === 'light' ? 'light-stage' : ''}`;
    card.dataset.shotId = s.id;
    const bar = document.createElement('div');
    bar.className = 'card-bar';
    const left = document.createElement('span');
    left.textContent = (s.theme || '').toUpperCase();
    const right = document.createElement('span');
    right.textContent = s.size || '';
    bar.append(left, right);
    const body = document.createElement('div');
    body.className = 'card-body';
    const img = document.createElement('img');
    img.src = src;
    img.alt = `${s.title} (${s.theme})`;
    body.appendChild(img);
    card.append(bar, body);
    card.addEventListener('click', () => openLightbox(idx));
    return card;
  }

  function render() {
    if (!state) return;
    statusDot.className = `dot ${state.status}`;
    const timing = [];
    if (state.build_ms) timing.push(`build ${(state.build_ms / 1000).toFixed(2)}s`);
    if (state.render_ms) timing.push(`render ${(state.render_ms / 1000).toFixed(2)}s`);
    if (state.updated_at) timing.push(state.updated_at);
    statusText.textContent = timing.length ? `${state.message} · ${timing.join(' · ')}` : state.message;

    if (state.error) {
      errorBox.textContent = state.error;
      errorBox.classList.add('visible');
    } else {
      errorBox.classList.remove('visible');
    }

    const shots = (state.shots || []).filter(s => {
      if (filter === 'dark') return s.theme === 'dark';
      if (filter === 'light') return s.theme === 'light';
      if (filter === 'compact') return s.group === 'compact';
      return true;
    });
    flatShots = shots;
    if (!shots.length) {
      gallery.innerHTML = `<div class="empty">${state.status === 'error' ? 'Fix compile/render error above to refresh.' : 'No preview PNGs yet.'}</div>`;
      return;
    }

    // Group into standard & compact sections, pairing Dark + Light per title
    const groups = new Map();
    shots.forEach((s, idx) => {
      const sec = s.group === 'compact' ? 'Compact (380×302)' : 'Standard (640×520)';
      if (!groups.has(sec)) groups.set(sec, new Map());
      const byTitle = groups.get(sec);
      if (!byTitle.has(s.title)) byTitle.set(s.title, []);
      byTitle.get(s.title).push({ shot: s, idx });
    });

    const frag = document.createDocumentFragment();
    for (const [secName, byTitle] of groups) {
      const h = document.createElement('div');
      h.className = 'section-title';
      h.textContent = secName;
      frag.appendChild(h);
      const wrap = document.createElement('div');
      wrap.className = 'pairs';
      for (const [title, entries] of byTitle) {
        const row = document.createElement('section');
        row.className = 'pair-row';
        const head = document.createElement('div');
        head.className = 'pair-head';
        const nameEl = document.createElement('span');
        nameEl.className = 'pair-name';
        nameEl.textContent = title;
        const metaEl = document.createElement('span');
        metaEl.className = 'pair-meta';
        metaEl.textContent = entries[0].shot.scene;
        head.append(nameEl, metaEl);
        const grid = document.createElement('div');
        grid.className = 'pair-grid';
        for (const e of entries) grid.appendChild(makeCard(e.shot, e.idx));
        row.appendChild(head);
        row.appendChild(grid);
        wrap.appendChild(row);
      }
      frag.appendChild(wrap);
    }
    gallery.replaceChildren(frag);
    if (lightbox.classList.contains('open') && lbIndex >= 0 && lbIndex < flatShots.length) {
      openLightbox(lbIndex);
    }
  }

  function applyState(next) {
    if (state && next.version === state.version) return;
    state = next;
    render();
  }

  async function pollVersion() {
    try {
      const res = await fetch('/version', { cache: 'no-store' });
      if (res.ok) applyState(await res.json());
    } catch (_) {}
  }

  pollVersion();
  if (typeof EventSource !== 'undefined') {
    const es = new EventSource('/events');
    es.onmessage = ev => {
      try { applyState(JSON.parse(ev.data)); } catch (_) {}
    };
  }
  setInterval(pollVersion, 1000);
})();
</script>
</body>
</html>
"""


class ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def make_handler(out_dir: Path, state: GalleryState) -> type[http.server.BaseHTTPRequestHandler]:
    class GalleryHandler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: object) -> None:
            return  # keep terminal output crisp

        def do_GET(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            path = parsed.path
            if path in ("/", "/index.html"):
                body = GALLERY_HTML.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return

            if path == "/version":
                body = state.snapshot_json().encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return

            if path == "/events":
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "keep-alive")
                self.end_headers()
                q = state.subscribe()
                try:
                    self.wfile.write(f"data: {state.snapshot_json()}\n\n".encode("utf-8"))
                    self.wfile.flush()
                    while True:
                        try:
                            payload = q.get(timeout=15.0)
                            self.wfile.write(f"data: {payload}\n\n".encode("utf-8"))
                        except queue.Empty:
                            self.wfile.write(b": keepalive\n\n")
                        self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError, OSError):
                    pass
                finally:
                    state.unsubscribe(q)
                return

            if path.startswith("/img/"):
                name = Path(urllib.parse.unquote(path[5:])).name
                img_path = out_dir / name
                if not name.endswith(".png") or not img_path.is_file():
                    self.send_error(404)
                    return
                data = img_path.read_bytes()
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return

            self.send_error(404, html.escape(path))

    return GalleryHandler


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Render headless Rune PNG previews of Feral and serve an auto-reloading web gallery."
    )
    p.add_argument("--out", default=str(DEFAULT_OUT), help=f"Directory to store rendered PNGs (default: {DEFAULT_OUT})")
    p.add_argument("--dir", dest="serve_dir", help="Serve an existing directory of PNGs without building or rendering")
    p.add_argument("--port", type=int, default=DEFAULT_PORT, help=f"Loopback HTTP port on 127.0.0.1 (default: {DEFAULT_PORT})")
    p.add_argument("--render", action="store_true", help="Build and render PNGs once, then exit without starting HTTP server")
    p.add_argument("--watch", action="store_true", help="Watch src/, assets/, and Cargo.toml and auto-rebuild/re-render on save")
    p.add_argument("--no-build", action="store_true", help="Skip cargo build and use existing target/debug/feral")
    p.add_argument("--bin", help="Explicit path to a prebuilt feral binary")
    p.add_argument("--target-dir", help="Optional Cargo target directory override")
    p.add_argument("--features", default="preview", help="Cargo features for preview build (default: preview)")
    p.add_argument("--scenes", help="Comma-separated scene names to render (default: notes,chat,chat-hover,settings,search + compact)")
    p.add_argument("--scale", type=float, default=2.0, help="HiDPI pixel scale factor for snapshots (default: 2.0)")
    p.add_argument("--cpu", action="store_true", help="Force RUNE_CPU_FIRST=only software rasterizer instead of Lavapipe/GPU")
    p.add_argument("--jobs", type=int, default=2, help="Cargo -j worker count (default: 2)")
    p.add_argument("--render-workers", type=int, default=4, help="Parallel headless snapshot processes (default: 4)")
    p.add_argument("--lock-file", default=str(DEFAULT_LOCK), help=f"flock lock path for cargo builds (default: {DEFAULT_LOCK})")
    p.add_argument("--open", action="store_true", help="Open the gallery in the default web browser")
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    out_dir = Path(args.serve_dir).expanduser().resolve() if args.serve_dir else Path(args.out).expanduser().resolve()
    shot_specs = build_shot_list(args.scenes)
    state = GalleryState()

    if args.render:
        ok = render_cycle(args, out_dir, state, shot_specs)
        snap = json.loads(state.snapshot_json())
        print(f"[preview-gallery] {snap['status']}: {snap['message']} (build={snap['build_ms']}ms render={snap['render_ms']}ms)")
        if snap["error"]:
            print(snap["error"], file=sys.stderr)
        print(f"[preview-gallery] PNGs in {out_dir}")
        return 0 if ok else 1

    out_dir.mkdir(parents=True, exist_ok=True)
    server = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(out_dir, state))
    actual_port = server.server_address[1]
    url = f"http://127.0.0.1:{actual_port}"
    print(f"[preview-gallery] Serving {out_dir} at {url}")
    sys.stdout.flush()

    stop_event = threading.Event()

    def handle_sig(_sig: int, _frame: object) -> None:
        stop_event.set()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGINT, handle_sig)
    signal.signal(signal.SIGTERM, handle_sig)

    if args.open:
        def open_gallery() -> None:
            if not webbrowser.open(url):
                print(f"[preview-gallery] Could not open the default browser. Open {url} manually.", file=sys.stderr)

        threading.Thread(target=open_gallery, daemon=True).start()

    def worker() -> None:
        if args.serve_dir:
            last_fp: tuple[tuple[str, int, int], ...] = ()
            while not stop_event.is_set():
                fp = compute_tree_fingerprint([out_dir])
                if fp != last_fp:
                    last_fp = fp
                    shots = scan_existing_pngs(out_dir)
                    state.update(
                        status="ready",
                        message=f"Watching {len(shots)} PNGs",
                        updated_at=time.strftime("%H:%M:%S"),
                        shots=shots,
                    )
                stop_event.wait(0.5)
            return

        render_cycle(args, out_dir, state, shot_specs)
        if not args.watch:
            return
        watch_paths = [REPO_ROOT / "src", REPO_ROOT / "assets", REPO_ROOT / "Cargo.toml"]
        last_fp = compute_tree_fingerprint(watch_paths)
        while not stop_event.is_set():
            stop_event.wait(0.4)
            fp = compute_tree_fingerprint(watch_paths)
            if fp != last_fp:
                # Brief debounce for multi-file saves
                stop_event.wait(0.15)
                last_fp = compute_tree_fingerprint(watch_paths)
                render_cycle(args, out_dir, state, shot_specs)

    t = threading.Thread(target=worker, daemon=True)
    t.start()
    try:
        server.serve_forever(poll_interval=0.25)
    finally:
        stop_event.set()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
