#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"

target_dir="${CARGO_TARGET_DIR:-target}"
cargo build --locked --release --bin feral --target-dir "$target_dir"
binary="$target_dir/release/feral"

if [[ "$(uname -s)" == Linux ]]; then
    archive="feral-linux-$(uname -m).tar.gz"
    stage=$(mktemp -d .linux-stage.XXXXXX)
    trap 'rm -rf "$stage"' EXIT
    mkdir -p "$stage/assets"
    cp "$binary" "$stage/feral"
    cp LICENSE NOTICE.txt "$stage/"
    cp assets/com.local.feral.tray-symbolic.svg "$stage/assets/"
    if [[ -f assets/feral.svg ]]; then
        cp assets/feral.svg "$stage/assets/feral.svg"
    fi
    if [[ -f assets/feral.png ]]; then
        cp assets/feral.png "$stage/assets/feral.png"
    fi
    cp assets/feral.desktop "$stage/com.local.feral.desktop"
    tar -czf "$archive" -C "$stage" .
    echo "Built $binary and $archive"
    exit 0
fi

app="Feral.app"
identifier=$(plutil -extract CFBundleIdentifier raw Info.plist)
codesign_identity="${FERAL_CODESIGN_IDENTITY:--}"
stage=$(mktemp -d "$PWD/.app-stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT
contents="$stage/$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp LICENSE NOTICE.txt "$contents/Resources/"
cp "$binary" "$contents/MacOS/feral"
cp Info.plist "$contents/Info.plist"

# Xcode 26+ emits a layered icon and a legacy ICNS from the same artwork.
# Keep explicit PNG overrides and the Command Line Tools build working.
if [[ -d assets/Feral.icon && ! -f assets/feral-macos.png && ! -f assets/feral.png ]] &&
    xcrun actool --version --output-format human-readable-text 2>/dev/null |
        awk '/^short-bundle-version:/ { major = int($2) } END { exit major < 26 }'; then
    xcrun actool --compile "$contents/Resources" --platform macosx \
        --minimum-deployment-target "$(plutil -extract LSMinimumSystemVersion raw Info.plist)" \
        --app-icon Feral --standalone-icon-behavior all \
        --output-partial-info-plist "$stage/icon.plist" "$PWD/assets/Feral.icon"
    for key in CFBundleIconFile CFBundleIconName; do
        value=$(plutil -extract "$key" raw "$stage/icon.plist")
        plutil -replace "$key" -string "$value" "$contents/Info.plist"
    done
else
    mkdir "$stage/feral.iconset"
    if [[ -f assets/feral-macos.png ]]; then
        cp assets/feral-macos.png "$stage/icon.png"
    elif [[ -f assets/feral.png ]]; then
        cp assets/feral.png "$stage/icon.png"
    else
        sips -s format png assets/feral.svg --out "$stage/icon.png" >/dev/null
    fi
    for points in 16 32 128 256 512; do
        name="$stage/feral.iconset/icon_${points}x${points}"
        sips -Z "$points" "$stage/icon.png" --out "$name.png" >/dev/null
        sips -Z "$((points*2))" "$stage/icon.png" --out "$name@2x.png" >/dev/null
    done
    iconutil -c icns "$stage/feral.iconset" -o "$contents/Resources/feral.icns"
fi
codesign --force --sign "$codesign_identity" "$stage/$app"
codesign --verify --strict "$stage/$app"
if [[ -e "$app" ]]; then
    [[ ! -L "$app" && "$(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")" == "$identifier" ]]
    mv "$app" "$stage/previous"
fi
if ! mv "$stage/$app" "$app"; then
    if [[ -d "$stage/previous" ]]; then mv "$stage/previous" "$app"; fi
    exit 1
fi
echo "Built $app"
