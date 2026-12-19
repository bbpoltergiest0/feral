#!/bin/bash
# Build and launch an isolated Feral preview on a macOS host over SSH.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MAC_HOST="${FERAL_MAC_HOST:-}"
CONTROL_SOCK="${XDG_RUNTIME_DIR:-/tmp}/feral-mac-preview-%C.sock"

REMOTE_SRC="Library/Caches/feral-preview-src"
REMOTE_TARGET="Library/Caches/feral-preview-target"
REMOTE_DATA="Library/Caches/feral-preview-data"
REMOTE_APP_DIR="Library/Caches/feral-preview"
REMOTE_APP="Library/Caches/feral-preview/FeralPreview.app"
REMOTE_PID="Library/Caches/feral-preview.pid"

DO_SEED=0
DO_RESET_DATA=0
DO_WATCH=0
DO_STOP=0
DO_DISCONNECT=0
NO_LAUNCH=0
FOREGROUND=0
DIRECT_LAUNCH=0
USE_LOCKED=1
EXTRA_FEATURES=""

usage() {
    cat <<'EOF'
Usage: scripts/preview-mac.sh [options]

Options:
  --host HOST        SSH host for macOS (or set FERAL_MAC_HOST)
  --seed             Seed isolated preview storage with sample notes & chat messages
  --reset-data       Wipe isolated preview storage before launching
  --watch            Watch src/, assets/, Cargo.toml and auto-rebuild/relaunch on save
  --stop             Stop only the running Feral preview instance on macOS and exit
  --disconnect       Close the persistent SSH ControlMaster socket and exit
  --no-launch        Sync and build on macOS without launching the GUI app
  --foreground       Bring the preview window to the foreground (default: -g background)
  --direct           Launch target/debug/feral directly instead of via FeralPreview.app
  --features LIST    Optional Cargo features to pass to `cargo build`
  --no-locked        Omit --locked when running remote `cargo build`
  -h, --help         Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --host)         MAC_HOST="${2:?--host requires a host}"; shift 2 ;;
        --seed)         DO_SEED=1; shift ;;
        --reset-data)   DO_RESET_DATA=1; shift ;;
        --watch)        DO_WATCH=1; shift ;;
        --stop)         DO_STOP=1; shift ;;
        --disconnect)   DO_DISCONNECT=1; shift ;;
        --no-launch)    NO_LAUNCH=1; shift ;;
        --foreground)   FOREGROUND=1; shift ;;
        --direct)       DIRECT_LAUNCH=1; shift ;;
        --features)     EXTRA_FEATURES="$2"; shift 2 ;;
        --no-locked)    USE_LOCKED=0; shift ;;
        -h|--help)      usage; exit 0 ;;
        *)              echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [[ -z "$MAC_HOST" || "$MAC_HOST" == -* || "$MAC_HOST" == *[[:space:]]* ]]; then
    echo "Specify a macOS SSH host with --host or FERAL_MAC_HOST." >&2
    exit 2
fi

SSH_OPTS=(
    -o BatchMode=yes
    -o ControlMaster=auto
    -o "ControlPath=${CONTROL_SOCK}"
    -o ControlPersist=10m
)

remote_ssh() {
    ssh "${SSH_OPTS[@]}" "${MAC_HOST}" "$@"
}

now_ms() {
    python3 -c 'import time; print(int(time.monotonic() * 1000))'
}

stop_preview() {
    remote_ssh "bash -s" -- "${REMOTE_PID}" "${REMOTE_TARGET}" <<'EOS'
set -euo pipefail
pid_file="$HOME/$1"
target_marker="$2"
if [[ ! -f "$pid_file" ]]; then
    exit 0
fi
pid="$(cat "$pid_file" 2>/dev/null || true)"
rm -f "$pid_file"
if [[ -z "$pid" || ! "$pid" =~ ^[0-9]+$ ]]; then
    exit 0
fi
cmd="$(ps -p "$pid" -o args= 2>/dev/null || true)"
# Guard: only ever signal a process launched from our isolated preview target.
if [[ "$cmd" == *"$target_marker"* ]]; then
    kill -TERM "$pid" 2>/dev/null || true
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then
        kill -KILL "$pid" 2>/dev/null || true
    fi
fi
EOS
}

if [[ "${DO_STOP}" -eq 1 ]]; then
    stop_preview
    echo "[preview-mac] Stopped isolated preview instance on ${MAC_HOST}."
    exit 0
fi

if [[ "${DO_DISCONNECT}" -eq 1 ]]; then
    ssh -O exit -o "ControlPath=${CONTROL_SOCK}" "${MAC_HOST}" 2>/dev/null || true
    echo "[preview-mac] Closed SSH ControlMaster socket for ${MAC_HOST}."
    exit 0
fi

run_once() {
    local t_start t_sync_end t_build_end t_done
    t_start="$(now_ms)"

    # Ensure isolated directories exist on macOS before rsync.
    remote_ssh "mkdir -p \"\$HOME/${REMOTE_SRC}\" \"\$HOME/${REMOTE_TARGET}\" \"\$HOME/${REMOTE_DATA}\""

    local ssh_cmd
    printf -v ssh_cmd '%q ' ssh "${SSH_OPTS[@]}"
    rsync -az --delete \
        -e "${ssh_cmd% }" \
        --include '/Cargo.toml' --include '/Cargo.lock' \
        --include '/src/' --include '/src/**/' --include '/src/**.rs' \
        --include '/assets/' --include '/assets/tray.png' \
        --exclude '*' \
        "${REPO_ROOT}/" "${MAC_HOST}:${REMOTE_SRC}/"
    t_sync_end="$(now_ms)"

    # Build incrementally on Apple Silicon reusing warm target cache.
    local build_cmd
    printf -v build_cmd 'bash -s -- %q %q %q %q' \
        "${REMOTE_SRC}" "${REMOTE_TARGET}" "${USE_LOCKED}" "${EXTRA_FEATURES}"
    remote_ssh "${build_cmd}" <<'EOS'
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
src_dir="$HOME/$1"
target_dir="$HOME/$2"
use_locked="$3"
features="${4:-}"

args=(build --bin feral --target-dir "$target_dir")
if [[ "$use_locked" -eq 1 ]]; then
    args+=(--locked)
fi
if [[ -n "$features" ]]; then
    args+=(--features "$features")
fi

cd "$src_dir"
cargo "${args[@]}"
EOS
    t_build_end="$(now_ms)"

    if [[ "${NO_LAUNCH}" -eq 1 ]]; then
        echo "[preview-mac] Built on ${MAC_HOST} (sync=$((t_sync_end - t_start))ms build=$((t_build_end - t_sync_end))ms, --no-launch)."
        return 0
    fi

    # Safely stop previous preview instance only (never touches /Applications/Feral.app).
    stop_preview

    # Seed/reset isolated data and launch preview binary via Aqua LaunchServices wrapper.
    remote_ssh "bash -s" -- \
        "${REMOTE_DATA}" "${REMOTE_TARGET}" "${REMOTE_APP_DIR}" "${REMOTE_APP}" "${REMOTE_PID}" \
        "${DO_RESET_DATA}" "${DO_SEED}" "${FOREGROUND}" "${DIRECT_LAUNCH}" <<'EOS'
set -euo pipefail
data_dir="$HOME/$1"
target_dir="$HOME/$2"
app_dir="$HOME/$3"
app_path="$HOME/$4"
pid_file="$HOME/$5"
reset_data="$6"
seed_data="$7"
foreground="$8"
direct_launch="$9"
bin_path="$target_dir/debug/feral"

if [[ "$reset_data" -eq 1 ]]; then
    rm -rf "$data_dir"
fi
mkdir -p "$data_dir/feed"
chmod 700 "$data_dir"

if [[ "$seed_data" -eq 1 ]]; then
    cat > "$data_dir/tab1.md" <<'NOTE1'
Weekend plans

- Check the trail map
- Charge the camera
- Pack lunch and water
NOTE1
    cat > "$data_dir/tab2.md" <<'NOTE2'
Keyboard shortcuts

Cmd+,   Notes
Cmd+.   Drop
Cmd+1-7 Switch notes
Cmd+K   Search notes
Cmd+F   Search current view
NOTE2
    cat > "$data_dir/tab3.md" <<'NOTE3'
Scratch links

https://example.org/trail-map
NOTE3
    python3 - "$data_dir/feed" <<'PY'
import os, subprocess, sys, time, uuid
feed = sys.argv[1]
if any(f.endswith(".txt") or f.endswith(".png") for f in os.listdir(feed)):
    sys.exit(0)
now_ms = int(time.time() * 1000)
items = [
    (now_ms - 180_000, False, "Could you send me the trail map?"),
    (now_ms - 95_000, True, "https://example.org/trail-map"),
    (now_ms - 20_000, False, "Got it. Meet at the visitor center at 9."),
]
for ts, outgoing, body in items:
    path = os.path.join(feed, f"{ts:020d}-{uuid.uuid4()}.txt")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(body)
    if outgoing:
        subprocess.run(["xattr", "-w", "user.feral.sent", "1", path], check=False)
PY
fi

if [[ "$direct_launch" -eq 1 ]]; then
    nohup env FERAL_STORAGE_DIR="$data_dir" "$bin_path" >"$data_dir/preview.log" 2>&1 </dev/null &
    echo $! > "$pid_file"
    exit 0
fi

# Launch through a preview app bundle with its own storage directory.
contents="$app_path/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cat > "$contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>feral-preview</string>
    <key>CFBundleIdentifier</key>
    <string>com.local.feral.preview</string>
    <key>CFBundleName</key>
    <string>Feral Preview</string>
    <key>CFBundleDisplayName</key>
    <string>Feral Preview</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>CFBundleShortVersionString</key>
    <string>0.4.0-preview</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST

cat > "$contents/MacOS/feral-preview" <<WRAPPER
#!/bin/sh
export FERAL_STORAGE_DIR="$data_dir"
echo \$\$ > "$pid_file"
exec "$bin_path" "\$@"
WRAPPER
chmod +x "$contents/MacOS/feral-preview"

open_flags=(-n)
if [[ "$foreground" -eq 0 ]]; then
    open_flags+=(-g)
fi
open "${open_flags[@]}" "$app_path"
EOS

    t_done="$(now_ms)"
    echo "[preview-mac] Live on ${MAC_HOST} (sync=$((t_sync_end - t_start))ms build=$((t_build_end - t_sync_end))ms relaunch=$((t_done - t_build_end))ms total=$((t_done - t_start))ms)"
}

tree_fingerprint() {
    python3 - "${REPO_ROOT}" <<'PY'
import hashlib, os, sys
root = sys.argv[1]
h = hashlib.sha256()
for rel in ("src", "assets", "Cargo.toml", "Cargo.lock", "Info.plist"):
    p = os.path.join(root, rel)
    if os.path.isfile(p):
        st = os.stat(p)
        h.update(f"{rel}:{st.st_mtime_ns}:{st.st_size}\n".encode())
    elif os.path.isdir(p):
        for dirpath, _, filenames in os.walk(p):
            for fn in sorted(filenames):
                if fn.startswith("."):
                    continue
                fp = os.path.join(dirpath, fn)
                try:
                    st = os.stat(fp)
                except OSError:
                    continue
                h.update(f"{fp}:{st.st_mtime_ns}:{st.st_size}\n".encode())
print(h.hexdigest())
PY
}

run_once
# Only reset/seed on the first launch in --watch mode so edits keep live preview state.
DO_RESET_DATA=0
DO_SEED=0

if [[ "${DO_WATCH}" -eq 1 ]]; then
    echo "[preview-mac] Watching ${REPO_ROOT}/{src,assets,Cargo.toml} (Ctrl+C to stop)..."
    last_fp="$(tree_fingerprint)"
    while true; do
        sleep 0.4
        cur_fp="$(tree_fingerprint)"
        if [[ "$cur_fp" != "$last_fp" ]]; then
            sleep 0.15
            last_fp="$(tree_fingerprint)"
            run_once || echo "[preview-mac] Build failed; waiting for next save..." >&2
        fi
    done
fi
