#!/bin/sh
# No arguments builds the local .app. --universal also creates Release assets.
set -eu
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
    echo '请在 macOS 上构建 DiskDelta.app' >&2
    exit 1
fi
target=${CARGO_TARGET_DIR:-target}
other=
out="$target/release"
cargo build --locked --release --features gui --bins --target-dir "$target"
version=$("$out/diskdelta" --version)
version=${version##* }
case "${1:-}" in
    '') app="$out/DiskDelta.app" ;;
    --universal)
        case "$(uname -m)" in
            arm64) other=x86_64-apple-darwin ;;
            x86_64) other=aarch64-apple-darwin ;;
            *) exit 1 ;;
        esac
        cargo build --locked --release --features gui --bins --target "$other" --target-dir "$target"
        work=$(mktemp -d)
        trap 'rm -rf "$work"' EXIT
        app="$work/root/DiskDelta.app"
        ;;
    *) echo 'usage: sh scripts/package-macos.sh [--universal]' >&2; exit 2 ;;
esac

bundle="$app/Contents"
install -d "$bundle/MacOS"
for name in diskdelta diskdelta-gui; do
    bin="$bundle/MacOS/$name"
    if [ -n "${other:-}" ]; then
        lipo -create "$out/$name" "$target/$other/release/$name" -output "$bin"
        chmod 755 "$bin"
        lipo "$bin" -verify_arch arm64 x86_64
    else
        install -m 755 "$out/$name" "$bin"
    fi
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
if [ -z "${other:-}" ]; then
    printf '%s\n' "$app"
    exit 0
fi

# Sign the nested CLI first. Ad hoc signing does not establish publisher identity.
codesign --force --sign - "$bundle/MacOS/diskdelta"
codesign --force --sign - "$app"
codesign --verify --deep --strict --all-architectures "$app"
mkdir -p dist
base="dist/DiskDelta-$version-macos-universal"
ditto -c -k --keepParent "$app" "$base.zip"
# Keep the installation path stable for launchd even when another copy is mounted.
pkgbuild --analyze --root "$work/root" "$work/components.plist"
/usr/libexec/PlistBuddy -c 'Set :0:BundleIsRelocatable false' "$work/components.plist"
pkgbuild --root "$work/root" --component-plist "$work/components.plist" \
    --identifier local.diskdelta.pkg --version "$version" --install-location /Applications \
    --ownership recommended "$base.pkg"

# Inspect the real payload, without installing it or registering a daemon.
pkgutil --expand-full "$base.pkg" "$work/unpacked"
installed="$work/unpacked/Payload/DiskDelta.app"
codesign --verify --deep --strict --all-architectures "$installed"
for name in diskdelta diskdelta-gui; do
    bin="$installed/Contents/MacOS/$name"
    cmp "$bin" "$bundle/MacOS/$name"
    test "$("$bin" --version)" = "diskdelta $version"
done
