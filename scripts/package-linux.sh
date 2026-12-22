#!/bin/sh
# Run on the target Debian/Ubuntu architecture after building the release pair.
set -eu
cd "$(dirname "$0")/.."
umask 022
target=${CARGO_TARGET_DIR:-target}
cli="$target/standalone/diskdelta"
if [ ! -f "$cli" ]; then cli="$target/release/diskdelta"; fi
gui="$target/release/diskdelta-gui"
version=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' Cargo.toml)
if [ -z "$version" ]; then
    echo "Expected a numeric DiskDelta release version in Cargo.toml" >&2
    exit 1
fi
arch=$(dpkg --print-architecture)
case "$arch" in
    amd64) machine=x86_64 ;;
    arm64) machine=aarch64 ;;
    *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
esac
name="DiskDelta-$version-linux-$machine"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

# Use a single pair for both formats. No post-install scripts or services.
portable="$work/$name"
deb="$work/pkg"
docs="$deb/usr/share/doc/diskdelta"
mkdir -p "$portable" "$deb/usr/bin" "$docs" "$deb/DEBIAN" "$work/debian" dist
install -m 755 "$cli" "$gui" "$portable/"
install -m 644 config.example.toml "$portable/"
sed "s/@PACKAGE@/$name.deb/g" packaging/linux/INSTALL.txt >"$portable/INSTALL.txt"
install -m 755 "$portable/diskdelta" "$portable/diskdelta-gui" "$deb/usr/bin/"
install -m 644 "$portable/config.example.toml" "$portable/INSTALL.txt" "$docs/"
install -Dm644 packaging/linux/diskdelta.desktop "$deb/usr/share/applications/diskdelta.desktop"
if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$deb/usr/share/applications/diskdelta.desktop"
fi

# dpkg-shlibdeps sees linked libraries. winit and glutin also open display
# libraries at runtime, so those and the external tools are declared separately.
printf 'Source: diskdelta\n\nPackage: diskdelta\nArchitecture: any\n' >"$work/debian/control"
linked=$(cd "$work" && dpkg-shlibdeps -O pkg/usr/bin/diskdelta pkg/usr/bin/diskdelta-gui)
depends=${linked#shlibs:Depends=}
if [ -z "$depends" ] || [ "$depends" = "$linked" ]; then
    echo "Unable to determine linked runtime dependencies" >&2
    exit 1
fi
cat >"$deb/DEBIAN/control" <<EOF
Package: diskdelta
Version: $version
Architecture: $arch
Maintainer: DiskDelta contributors <${GITHUB_REPOSITORY_OWNER:-diskdelta}@users.noreply.github.com>
Section: utils
Priority: optional
Depends: $depends, smartmontools (>= 7.0), fontconfig, libegl1, libgl1,
 libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon-x11-0,
 libwayland-client0, libwayland-cursor0, libwayland-egl1, libxkbcommon0
Recommends: libnotify-bin, fonts-noto-cjk
Description: Track local disk health changes and storage events
 DiskDelta provides a command line tool and an on-demand desktop viewer.
 Enable scheduled checks explicitly with diskdelta schedule install.
EOF
dpkg-deb --build --root-owner-group -Zxz "$deb" "dist/$name.deb"
tar -C "$work" --owner=0 --group=0 -czf "dist/$name.tar.gz" "$name"

# Exercise the actual archives, without touching the system package manager,
# system journal, hardware, desktop session or scheduler.
dpkg-deb -x "dist/$name.deb" "$work/unpacked"
tar -C "$work/unpacked" -xzf "dist/$name.tar.gz"
for dir in "$work/unpacked/usr/bin" "$work/unpacked/$name"; do
    for exe in diskdelta diskdelta-gui; do
        cmp "$portable/$exe" "$dir/$exe"
        if [ "$("$dir/$exe" --version)" != "diskdelta $version" ]; then
            echo "$exe version does not match Cargo.toml" >&2
            exit 1
        fi
    done
    data=$(mktemp -d "$work/replay.XXXXXX")
    "$dir/diskdelta" --offline --data-dir "$data" check --replay examples/check-1.json
    test -s "$data/replay.sqlite"
done
