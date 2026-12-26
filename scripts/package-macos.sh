#!/bin/sh
# No arguments builds the local .app. --universal also creates Release assets.
set -eu
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
    echo '请在 macOS 上构建 DiskDelta.app' >&2
    exit 1
fi
target=${CARGO_TARGET_DIR:-target}
tool=${SMARTCTL_DIR:-"$target/smartctl/macos"}
signed=false
if [ -n "${MACOS_APPLICATION_IDENTITY:-}${MACOS_INSTALLER_IDENTITY:-}${MACOS_NOTARY_PROFILE:-}${MACOS_SIGNING_KEYCHAIN:-}" ]; then
    # Never fall back to unsigned distribution if provisioning is incomplete.
    : "${MACOS_APPLICATION_IDENTITY:?需要 Developer ID Application 签名身份}"
    : "${MACOS_INSTALLER_IDENTITY:?需要 Developer ID Installer 签名身份}"
    : "${MACOS_NOTARY_PROFILE:?需要 notarytool 钥匙串配置名}"
    if [ "${1:-}" != --universal ]; then
        echo '正式签名与公证需要 --universal。' >&2
        exit 1
    fi
    signed=true
fi
licenses="$tool/smartmontools"
if [ "${1:-}" = --universal ] || [ -e "$tool/smartctl" ]; then
    if [ ! -x "$tool/smartctl" ]; then
        echo '请先运行 sh scripts/build-smartctl.sh macos 构建随包采集工具。' >&2
        exit 1
    fi
    for source in "$licenses/COPYING" "$licenses/AUTHORS" "$licenses/build-smartctl.sh" "$licenses"/smartmontools-*.tar.gz; do
        test -f "$source" && test -s "$source" || {
            echo "缺少 smartmontools 随包文件 $source" >&2
            exit 1
        }
    done
fi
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
if [ -x "$tool/smartctl" ]; then
    install -m 755 "$tool/smartctl" "$bundle/MacOS/smartctl"
    install -d "$bundle/Resources/smartmontools"
    install -m 644 "$licenses/COPYING" "$licenses/AUTHORS" "$licenses/build-smartctl.sh" \
        "$licenses"/smartmontools-*.tar.gz "$bundle/Resources/smartmontools/"
    if [ -n "$other" ]; then
        lipo "$bundle/MacOS/smartctl" -verify_arch arm64 x86_64
    fi
fi
cat > "$bundle/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>DiskDelta</string>
    <key>CFBundleExecutable</key><string>diskdelta-gui</string>
    <key>CFBundleIdentifier</key><string>local.diskdelta.desktop</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$bundle/Info.plist"
set --
if [ -n "${MACOS_SIGNING_KEYCHAIN:-}" ]; then
    set -- --keychain "$MACOS_SIGNING_KEYCHAIN"
fi
# Sign inside out. The app signature covers the main GUI executable.
for item in "$bundle/MacOS/diskdelta" "$bundle/MacOS/smartctl" "$app"; do
    if [ -e "$item" ]; then
        if "$signed"; then
            codesign --force --options runtime --timestamp --sign "$MACOS_APPLICATION_IDENTITY" "$@" "$item"
        else
            codesign --force --sign - "$item"
        fi
    fi
done
codesign --verify --deep --strict --all-architectures "$app"
if [ -z "${other:-}" ]; then
    printf '%s\n' "$app"
    exit 0
fi

notarize() {
    submission=$1
    staple=$2
    shift 2
    if ! xcrun notarytool submit "$submission" --keychain-profile "$MACOS_NOTARY_PROFILE" \
        "$@" --wait --output-format plist > "$work/notary.plist"; then
        cat "$work/notary.plist" >&2
        exit 1
    fi
    plutil -p "$work/notary.plist"
    test "$(plutil -extract status raw "$work/notary.plist")" = Accepted
    xcrun stapler staple "$staple"
    xcrun stapler validate "$staple"
}
if "$signed"; then
    # ZIPs cannot be stapled. Attach the ticket to the app, then archive it.
    ditto -c -k --keepParent "$app" "$work/submission.zip"
    notarize "$work/submission.zip" "$app" "$@"
else
    echo '开发构建仅作临时签名，未完成 Apple 公证。' >&2
fi
ditto -c -k --keepParent "$app" "$work/app.zip"
# Keep the installation path stable for launchd even when another copy is mounted.
pkgbuild --analyze --root "$work/root" "$work/components.plist"
/usr/libexec/PlistBuddy -c 'Set :0:BundleIsRelocatable false' "$work/components.plist"
build_installer() {
    pkgbuild --root "$work/root" --component-plist "$work/components.plist" \
        --identifier local.diskdelta.pkg --version "$version" --install-location /Applications \
        --ownership recommended "$@" "$work/app.pkg"
}
if "$signed"; then
    build_installer --timestamp --sign "$MACOS_INSTALLER_IDENTITY" "$@"
    pkgutil --check-signature "$work/app.pkg"
    notarize "$work/app.pkg" "$work/app.pkg" "$@"
else
    build_installer
fi

# Inspect the real payload, without installing it or registering a daemon.
pkgutil --expand-full "$work/app.pkg" "$work/unpacked"
installed="$work/unpacked/Payload/DiskDelta.app"
codesign --verify --deep --strict --all-architectures "$installed"
for name in diskdelta diskdelta-gui; do
    bin="$installed/Contents/MacOS/$name"
    cmp "$bin" "$bundle/MacOS/$name"
    test "$("$bin" --version)" = "diskdelta $version"
done
cmp "$installed/Contents/MacOS/smartctl" "$bundle/MacOS/smartctl"
diff -r "$installed/Contents/Resources/smartmontools" "$bundle/Resources/smartmontools"
"$installed/Contents/MacOS/smartctl" --version
mkdir -p dist
base="dist/DiskDelta-$version-macos-universal"
mv "$work/app.pkg" "$base.pkg"
mv "$work/app.zip" "$base.zip"
