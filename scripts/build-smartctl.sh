#!/bin/sh
# Build only the standalone, unmodified smartctl utility, never smartd.
# Pass macos on an Intel or Apple Silicon Mac, or windows with MinGW-w64.
set -eu
case "${1:-}" in
    macos) binary=smartctl ;;
    windows) binary=smartctl.exe ;;
    *) echo "usage: sh $0 macos|windows" >&2; exit 2 ;;
esac

version=7.5
archive=smartmontools-$version.tar.gz
sha256=690b83ca331378da9ea0d9d61008c4b22dde391387b9bbad7f29387f2595f76e
here=$(CDPATH= cd "$(dirname "$0")" && pwd)
out=${CARGO_TARGET_DIR:-target}/smartctl/$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

verify() {
    if command -v sha256sum >/dev/null; then
        hash=$(sha256sum < "$1") || return 1
    else
        hash=$(shasum -a 256 < "$1") || return 1
    fi
    test "${hash%% *}" = "$sha256"
}

# Offline rebuilds can use the archive included beside this script in the app.
if [ -n "${SMARTMONTOOLS_TARBALL:-}" ]; then
    cp "$SMARTMONTOOLS_TARBALL" "$work/$archive"
elif [ -f "$here/$archive" ]; then
    cp "$here/$archive" "$work/$archive"
else
    for origin in \
        "https://downloads.sourceforge.net/project/smartmontools/smartmontools/$version" \
        "https://distfiles.macports.org/smartmontools"
    do
        if curl --proto '=https' -fsSL --connect-timeout 10 --max-time 60 \
            "$origin/$archive" -o "$work/$archive" && verify "$work/$archive"; then
            break
        fi
    done
fi
if ! verify "$work/$archive"; then
    echo "Unable to verify $archive (expected SHA-256 $sha256)" >&2
    exit 1
fi

(
    cd "$work"
    tar -xzf "$archive"
    cd "smartmontools-$version"
    # Use smartctl's compiled-in drive table, independent of other installs.
    set -- --disable-dependency-tracking --without-drivedbdir --with-nvme-devicescan
    export CXXFLAGS=-O2
    if [ "$binary" = smartctl ]; then
        export MACOSX_DEPLOYMENT_TARGET=11.0
        CC='clang -arch arm64 -arch x86_64' CXX='clang++ -arch arm64 -arch x86_64' \
            ./configure "$@" --sysconfdir=/etc
        make -j 3 smartctl
        lipo smartctl -verify_arch arm64 x86_64
        ./smartctl -V
    else
        ./configure "$@" --build="$(sh config.guess)" --host=x86_64-w64-mingw32
        make -j 3 smartctl.exe
        x86_64-w64-mingw32-strip smartctl.exe
        x86_64-w64-mingw32-objdump -p smartctl.exe > imports.txt
        grep -q 'file format pei-x86-64' imports.txt
        if grep -Ei 'DLL Name: (libgcc|libstdc|libwinpthread|libssp|msys)' imports.txt; then
            echo "Unexpected MinGW runtime dependency" >&2
            exit 1
        fi
    fi
)

src="$work/smartmontools-$version"
mkdir -p "$out/smartmontools"
install -m 755 "$src/$binary" "$out/$binary"
install -m 644 "$src/COPYING" "$src/AUTHORS" "$work/$archive" \
    "$here/build-smartctl.sh" "$out/smartmontools/"
echo "Built $out/$binary with corresponding source in $out/smartmontools/"
