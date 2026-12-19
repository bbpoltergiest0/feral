#!/usr/bin/env bash
# Build and atomically deploy Feral release builds to macOS and Fedora.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MAC_HOST="${FERAL_MAC_HOST:-}"
FEDORA_HOST="${FERAL_FEDORA_HOST:-}"
CODESIGN_ID="${FERAL_CODESIGN_IDENTITY:--}"
DO_MAC=0
DO_FEDORA=0
RESTART=1
STOP_PREVIEW=0
SKIP_LINUX_BUILD=0

usage() {
    cat <<'EOF'
Usage: scripts/deploy.sh [options]

Targets (defaults to both --mac and --fedora if neither is specified):
  --mac              Build and install /Applications/Feral.app on macOS
  --fedora           Build and install ~/.local/bin/feral + desktop/icon on Fedora
  --all              Deploy both macOS and Fedora (default)

Options:
  --no-restart       Install without restarting running Feral instances
  --stop-preview     Also stop any isolated preview-mac.sh instance on macOS
  --skip-linux-build Reuse an existing Linux target/release/feral on Fedora
                     Building the Fedora binary locally requires Linux
  --mac-host HOST    SSH host for macOS (or set FERAL_MAC_HOST)
  --fedora-host HOST SSH host for Fedora (or set FERAL_FEDORA_HOST)
  -h, --help         Show this help

Set FERAL_CODESIGN_IDENTITY to sign with an installed certificate.
The default is ad hoc signing.
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --mac) DO_MAC=1 ;;
        --fedora) DO_FEDORA=1 ;;
        --all) DO_MAC=1; DO_FEDORA=1 ;;
        --no-restart) RESTART=0 ;;
        --stop-preview) STOP_PREVIEW=1 ;;
        --skip-linux-build) SKIP_LINUX_BUILD=1 ;;
        --mac-host) MAC_HOST="${2:?--mac-host requires a host}"; shift ;;
        --fedora-host) FEDORA_HOST="${2:?--fedora-host requires a host}"; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

if [[ $DO_MAC -eq 0 && $DO_FEDORA -eq 0 ]]; then
    DO_MAC=1
    DO_FEDORA=1
fi

if [[ $DO_MAC -eq 1 && ( -z "$MAC_HOST" || "$MAC_HOST" == -* || "$MAC_HOST" == *[[:space:]]* ) ]]; then
    echo "Specify a macOS SSH host with --mac-host or FERAL_MAC_HOST." >&2
    exit 2
fi
if [[ $DO_FEDORA -eq 1 && ( -z "$FEDORA_HOST" || "$FEDORA_HOST" == -* || "$FEDORA_HOST" == *[[:space:]]* ) ]]; then
    echo "Specify a Fedora SSH host with --fedora-host or FERAL_FEDORA_HOST." >&2
    exit 2
fi
if [[ $DO_FEDORA -eq 1 && $SKIP_LINUX_BUILD -eq 0 && "$(uname -s)" != Linux ]]; then
    echo "Build the Fedora binary on Linux or use --skip-linux-build with a prebuilt Linux binary." >&2
    exit 2
fi

SSH_DIR="$(mktemp -d "${TMPDIR:-/tmp}/feral-deploy-ssh.XXXXXX")"
trap '
    for sock in "$SSH_DIR"/*.sock; do
        [[ -S "$sock" ]] && ssh -o ControlPath="$sock" -O exit dummy >/dev/null 2>&1 || true
    done
    rm -rf "$SSH_DIR"
' EXIT

ssh_opts() {
    local sock="$1"
    printf '%s\n' \
        -o BatchMode=yes \
        -o ControlMaster=auto \
        -o "ControlPath=$sock" \
        -o ControlPersist=2m \
        -o ServerAliveInterval=15
}

deploy_mac() {
    local sock="$SSH_DIR/mac.sock"
    local -a sopts=()
    local option ssh_cmd
    while IFS= read -r option; do sopts+=("$option"); done < <(ssh_opts "$sock")
    printf -v ssh_cmd '%q ' ssh "${sopts[@]}"

    echo "[deploy:mac] Syncing source to $MAC_HOST:~/Library/Caches/feral-deploy-src ..."
    ssh "${sopts[@]}" "$MAC_HOST" 'mkdir -p "$HOME/Library/Caches/feral-deploy-src" "$HOME/Library/Caches/feral-deploy-target"'
    rsync -az --delete \
        --include '/Cargo.toml' --include '/Cargo.lock' \
        --include '/Info.plist' --include '/build-desktop.sh' \
        --include '/LICENSE' --include '/NOTICE.txt' \
        --include '/src/' --include '/src/**/' --include '/src/**.rs' \
        --include '/assets/' --include '/assets/tray.png' \
        --include '/assets/feral.svg' --include '/assets/feral.png' --include '/assets/feral-macos.png' \
        --include '/assets/Feral.icon/' --include '/assets/Feral.icon/icon.json' \
        --include '/assets/Feral.icon/Assets/' --include '/assets/Feral.icon/Assets/*.svg' \
        --exclude '*' \
        -e "${ssh_cmd% }" \
        "$ROOT/" "$MAC_HOST:~/Library/Caches/feral-deploy-src/"

    if [[ $STOP_PREVIEW -eq 1 && -x "$ROOT/scripts/preview-mac.sh" ]]; then
        echo "[deploy:mac] Stopping isolated Mac preview ..."
        "$ROOT/scripts/preview-mac.sh" --host "$MAC_HOST" --stop || true
    fi

    echo "[deploy:mac] Building and signing release Feral.app on $MAC_HOST ..."
    local remote_cmd
    printf -v remote_cmd 'bash -s -- %q %q' "$CODESIGN_ID" "$RESTART"
    ssh "${sopts[@]}" "$MAC_HOST" "$remote_cmd" <<'REMOTE'
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
codesign_id="$1"
restart="$2"

src="$HOME/Library/Caches/feral-deploy-src"
target="$HOME/Library/Caches/feral-deploy-target"
cd "$src"

CARGO_TARGET_DIR="$target" FERAL_CODESIGN_IDENTITY="$codesign_id" ./build-desktop.sh

app="/Applications/Feral.app"
stage_new="/Applications/.Feral.app.new.$$"
stage_old="/Applications/.Feral.app.old.$$"
cleanup() { rm -rf "$stage_new" "$stage_old"; }
trap cleanup EXIT

# Stop only production /Applications/Feral.app (never touch isolated preview PIDs).
prod_pids=$(pgrep -f '^/Applications/Feral\.app/Contents/MacOS/feral' || true)
if [[ -n "$prod_pids" ]]; then
    kill $prod_pids 2>/dev/null || true
    for _ in $(seq 1 30); do
        if ! pgrep -f '^/Applications/Feral\.app/Contents/MacOS/feral' >/dev/null 2>&1; then
            break
        fi
        sleep 0.1
    done
fi

ditto "$src/Feral.app" "$stage_new"
codesign --verify --strict "$stage_new"

if [[ -e "$app" ]]; then
    mv "$app" "$stage_old"
fi
if ! mv "$stage_new" "$app"; then
    if [[ -e "$stage_old" ]]; then mv "$stage_old" "$app"; fi
    exit 1
fi
rm -rf "$stage_old"
echo "[deploy:mac] Installed $app"

if [[ "$restart" == "1" ]]; then
    open -a "$app"
    sleep 0.5
    pid=$(pgrep -f '^/Applications/Feral\.app/Contents/MacOS/feral' | head -n 1 || true)
    if [[ -n "$pid" ]]; then
        echo "[deploy:mac] Running /Applications/Feral.app (PID $pid)"
    else
        echo "[deploy:mac] Warning: /Applications/Feral.app did not report a running PID yet" >&2
    fi
fi
REMOTE
}

deploy_fedora() {
    local target_dir="${CARGO_TARGET_DIR:-target}"
    [[ "$target_dir" == /* ]] || target_dir="$ROOT/$target_dir"
    local bin="$target_dir/release/feral"

    if [[ $SKIP_LINUX_BUILD -eq 0 ]]; then
        echo "[deploy:fedora] Building Linux release binary ..."
        export PATH="$HOME/.cargo/bin:$PATH"
        (
            cd "$ROOT"
            cargo build --locked --release --bin feral --target-dir "$target_dir"
        )
    fi

    if [[ ! -x "$bin" ]]; then
        echo "[deploy:fedora] Missing release binary at $bin" >&2
        exit 1
    fi

    local sock="$SSH_DIR/fedora.sock"
    local -a sopts=()
    local option ssh_cmd
    while IFS= read -r option; do sopts+=("$option"); done < <(ssh_opts "$sock")
    printf -v ssh_cmd '%q ' ssh "${sopts[@]}"

    echo "[deploy:fedora] Staging release files to $FEDORA_HOST ..."
    local stage_remote="/tmp/feral-deploy-stage.$$"
    ssh "${sopts[@]}" "$FEDORA_HOST" "mkdir -p '$stage_remote'"
    local -a files=("$bin" "$ROOT/LICENSE" "$ROOT/NOTICE.txt" "$ROOT/assets/feral.desktop" "$ROOT/assets/com.local.feral.tray-symbolic.svg")
    [[ -f "$ROOT/assets/feral.svg" ]] && files+=("$ROOT/assets/feral.svg")
    [[ -f "$ROOT/assets/feral.png" ]] && files+=("$ROOT/assets/feral.png")

    rsync -az -e "${ssh_cmd% }" "${files[@]}" "$FEDORA_HOST:$stage_remote/"

    local remote_cmd
    printf -v remote_cmd 'bash -s -- %q %q' "$stage_remote" "$RESTART"
    ssh "${sopts[@]}" "$FEDORA_HOST" "$remote_cmd" <<'REMOTE'
set -euo pipefail
stage="$1"
restart="$2"
trap 'rm -rf "$stage"' EXIT

mkdir -p \
    "$HOME/.local/bin" \
    "$HOME/.local/share/feral" \
    "$HOME/.local/share/applications" \
    "$HOME/.local/share/icons/hicolor/scalable/apps" \
    "$HOME/.local/share/icons/hicolor/scalable/status" \
    "$HOME/.local/share/icons/hicolor/128x128/apps" \
    "$HOME/.local/share/icons/hicolor/256x256/apps" \
    "$HOME/.local/share/icons/hicolor/512x512/apps"

# Verify dynamic library compatibility before swapping the production binary.
if ldd "$stage/feral" | grep -q 'not found'; then
    echo "[deploy:fedora] Missing shared libraries on target:" >&2
    ldd "$stage/feral" >&2
    exit 1
fi

install -m 755 "$stage/feral" "$HOME/.local/bin/.feral.new.$$"
mv -f "$HOME/.local/bin/.feral.new.$$" "$HOME/.local/bin/feral"

install -m 644 "$stage/LICENSE" "$stage/NOTICE.txt" "$HOME/.local/share/feral/"
install -m 644 "$stage/com.local.feral.tray-symbolic.svg" "$HOME/.local/share/icons/hicolor/scalable/status/"

if [[ -f "$stage/feral.svg" ]]; then
    install -m 644 "$stage/feral.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/feral.svg"
fi
if [[ -f "$stage/feral.png" ]]; then
    if command -v magick >/dev/null 2>&1; then
        for sz in 128 256 512; do
            magick "$stage/feral.png" -resize "${sz}x${sz}" "$HOME/.local/share/icons/hicolor/${sz}x${sz}/apps/feral.png"
        done
    else
        install -m 644 "$stage/feral.png" "$HOME/.local/share/icons/hicolor/512x512/apps/feral.png"
    fi
else
    rm -f \
        "$HOME/.local/share/icons/hicolor/128x128/apps/feral.png" \
        "$HOME/.local/share/icons/hicolor/256x256/apps/feral.png" \
        "$HOME/.local/share/icons/hicolor/512x512/apps/feral.png"
fi

sed "s|^Exec=.*|Exec=$HOME/.local/bin/feral|" "$stage/feral.desktop" > "$HOME/.local/share/applications/.com.local.feral.desktop.$$"
mv -f "$HOME/.local/share/applications/.com.local.feral.desktop.$$" "$HOME/.local/share/applications/com.local.feral.desktop"

touch "$HOME/.local/share/icons/hicolor"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi
if command -v kbuildsycoca6 >/dev/null 2>&1; then
    XDG_MENU_PREFIX="${XDG_MENU_PREFIX:-plasma-}" kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
fi
if command -v dbus-send >/dev/null 2>&1 && [[ -S "/run/user/$(id -u)/bus" ]]; then
    DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=/run/user/$(id -u)/bus}" \
        dbus-send --session --type=signal /KIconLoader org.kde.KIconLoader.iconChanged int32:0 >/dev/null 2>&1 || true
fi

echo "[deploy:fedora] Installed ~/.local/bin/feral, desktop entry, and icon"

if [[ "$restart" == "1" ]]; then
    systemctl --user stop app-feral.service 2>/dev/null || true
    prod_pids=$(pgrep -f "^$HOME/\.local/bin/feral$" || true)
    if [[ -n "$prod_pids" ]]; then
        kill $prod_pids 2>/dev/null || true
        for _ in $(seq 1 30); do
            if ! pgrep -f "^$HOME/\.local/bin/feral$" >/dev/null 2>&1; then
                break
            fi
            sleep 0.1
        done
    fi

    if systemctl --user is-active graphical-session.target >/dev/null 2>&1 || [[ -S "/run/user/$(id -u)/wayland-1" ]]; then
        systemd-run --user \
            --unit=app-feral \
            --description="Feral" \
            --collect \
            --property=PartOf=graphical-session.target \
            "$HOME/.local/bin/feral" >/dev/null
        sleep 0.6
        pid=$(pgrep -f "^$HOME/\.local/bin/feral$" | head -n 1 || true)
        if [[ -n "$pid" ]]; then
            echo "[deploy:fedora] Running ~/.local/bin/feral via app-feral.service (PID $pid)"
        else
            echo "[deploy:fedora] Warning: app-feral.service did not stay running:" >&2
            journalctl --user -u app-feral.service -n 20 --no-pager >&2 || true
            exit 1
        fi
    else
        echo "[deploy:fedora] No active graphical session detected; skipped relaunch."
    fi
fi
REMOTE
}

[[ $DO_MAC -eq 1 ]] && deploy_mac
[[ $DO_FEDORA -eq 1 ]] && deploy_fedora
echo "[deploy] Done."
