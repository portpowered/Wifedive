#!/bin/sh
# Per-user local development build for macOS 14+. --grok adds the
# desktop droid and an isolated profile. Neither mode adds a launch item.
set -eu
cd "$(dirname "$0")/.."
[ "$(uname -s)" = Darwin ] || { echo "macOS required" >&2; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
case "${1:-}" in
    --grok) droid=yes ;;
    "") droid=no ;;
    *) echo "usage: $0 [--grok]" >&2; exit 2 ;;
esac
profile=${WIFEDIVE_PROFILE:-release}
apps="${WIFEDIVE_APPLICATIONS:-$HOME/Applications}"
bin="${WIFEDIVE_BIN:-$HOME/.local/bin}"
app="$apps/Wifedive.app"
mkdir -p "$apps" "$bin"
stage=$(mktemp -d "$apps/.wifedive.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
exe="$app/Contents/MacOS/Wifedive"
if [ -e "$bin/wifedive" ] || [ -L "$bin/wifedive" ]; then
    [ "$(readlink "$bin/wifedive" || true)" = "$exe" ] || {
        echo "Choose a different WIFEDIVE_BIN to preserve $bin/wifedive" >&2
        exit 1
    }
fi
if [ -e "$app" ]; then
    [ "$(plutil -extract CFBundleIdentifier raw "$app/Contents/Info.plist")" = com.portos.wifedive.local ] || exit 1
fi
if [ "$droid" = yes ]; then
    sh scripts/build_wifedive.sh "$profile" --workspace
else
    sh scripts/build_wifedive.sh "$profile"
fi
target="${CARGO_TARGET_DIR:-target}/$profile"
bundle="$stage/Wifedive.app/Contents"
mkdir -p "$bundle/MacOS" "$bundle/Resources"
install -m 755 "$target/wifedive" "$bundle/MacOS/Wifedive"
install -m 755 "$target/portos-computer-use-worker" "$bundle/MacOS/"
install -m 755 "$target/portos-mac-backend" "$bundle/MacOS/"
install -m 644 docs/guides/wifedive-quickstart.md "$bundle/Resources/WIFEDIVE.md"
if [ "$droid" = yes ]; then
    desktop="$bundle/Resources/Grok"
    mkdir -p "$desktop"
    for program in portos portos-tray portos-mac-backend; do
        install -m 755 "$target/$program" "$desktop/"
    done
    for name in agent computer-use rtc-receiver; do
        to="$desktop/plugins/$name"
        mkdir -p "$to/bin"
        install -m 644 "crates/portos-$name/plugin/plugin.toml" "crates/portos-$name/plugin/config.schema.json" "$to/"
        install -m 755 "$target/portos-$name-worker" "$to/bin/"
    done
    install -m 755 "$target/portos-avatar" "$desktop/plugins/agent/bin/"
    install -m 755 "$target/portos-mac-backend" "$desktop/plugins/computer-use/bin/"
    mkdir -p "$desktop/plugins/agent/licenses"
    install -m 644 third_party/portos-ruby-data/* "$desktop/plugins/agent/licenses/"
    # A Grok-only install requires neither LFS models nor a Codex download.
    # Optionally reuse the characters and pinned binaries of a trusted
    # desktop release. No profile data is copied into the app.
    if [ -n "${WIFEDIVE_DESKTOP_ASSETS:-}" ]; then
        source="$WIFEDIVE_DESKTOP_ASSETS"
        cp -cR "$source/agents" "$desktop/"
        cp -c "$source/plugins/agent/bin/codex" "$source/plugins/agent/bin/codex-code-mode-host" "$desktop/plugins/agent/bin/"
        cp -cR "$source/plugins/agent/licenses/codex" "$desktop/plugins/agent/licenses/"
    fi
fi
mkdir "$stage/Wifedive.iconset"
swift scripts/wifedive_icon.swift "$stage/Wifedive.iconset"
iconutil --convert icns --output "$bundle/Resources/Wifedive.icns" "$stage/Wifedive.iconset"
version=$("$target/wifedive" --version | cut -d ' ' -f 2)
cat > "$bundle/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Wifedive</string>
<key>CFBundleExecutable</key><string>Wifedive</string>
<key>CFBundleIconFile</key><string>Wifedive.icns</string>
<key>CFBundleIdentifier</key><string>com.portos.wifedive.local</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSMicrophoneUsageDescription</key><string>Talk to your droid during a voice call.</string>
<key>NSCameraUsageDescription</key><string>Share snapshots with your droid when you enable the camera in settings.</string>
<key>NSScreenCaptureUsageDescription</key><string>Capture the selected application window for a local computer-use session.</string>
<key>NSAccessibilityUsageDescription</key><string>Send approved keyboard and pointer actions to the selected window.</string>
</dict></plist>
PLIST
codesign --force --deep --sign - "$stage/Wifedive.app"
codesign --verify --deep --strict "$stage/Wifedive.app"
if [ -d "$app" ]; then mv "$app" "$stage/old.app"; fi
if ! mv "$stage/Wifedive.app" "$app"; then
    if [ -d "$stage/old.app" ]; then mv "$stage/old.app" "$app"; fi
    exit 1
fi
ln -sfn "$exe" "$bin/wifedive"
# Only retire the alias owned by earlier versions of this installer.
if [ -L "$bin/skydive" ] && [ "$(readlink "$bin/skydive")" = "$exe" ]; then
    rm "$bin/skydive"
fi
echo "Installed $app and $bin/wifedive"
