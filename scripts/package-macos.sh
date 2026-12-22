#!/bin/sh
# Local, unsigned distribution for the current Mac. Keep the CLI beside the GUI.
set -eu
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
    echo '请在 macOS 上构建 DiskDelta.app' >&2
    exit 1
fi

out="${CARGO_TARGET_DIR:-target}/release"
bundle="$out/DiskDelta.app/Contents"
cargo build --locked --release --features gui --bins --target-dir "${CARGO_TARGET_DIR:-target}"
version=$("$out/diskdelta" --version)
version=${version##* }
install -d "$bundle/MacOS"
for name in diskdelta diskdelta-gui; do
    install -m 755 "$out/$name" "$bundle/MacOS/$name"
done
cat > "$bundle/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>DiskDelta</string>
    <key>CFBundleExecutable</key><string>diskdelta-gui</string>
    <key>CFBundleIdentifier</key><string>local.diskdelta.desktop</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$bundle/Info.plist"
printf '%s\n' "$out/DiskDelta.app"
