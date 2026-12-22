#!/usr/bin/env bash
# Called only by the protected release job after all three builds pass.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\([0-9.]*\)"$/\1/p' Cargo.toml)
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ || "$version" != "${RELEASE_VERSION:?}" ]]; then
    echo "Requested release does not match Cargo.toml ($version)" >&2
    exit 1
fi
tag="v$version"
base="DiskDelta-$version"
cd dist
assets=(
    "$base-linux-x86_64.deb"
    "$base-linux-x86_64.tar.gz"
    "$base-macos-universal.pkg"
    "$base-macos-universal.zip"
    "$base-windows-x86_64-setup.exe"
    "$base-windows-x86_64.zip"
)
for file in "${assets[@]}"; do
    if [[ ! -s "$file" || -L "$file" ]]; then
        echo "Missing or invalid asset: $file" >&2
        exit 1
    fi
done
sha256sum "${assets[@]}" > SHA256SUMS.txt
sha256sum -c SHA256SUMS.txt

# Never attach a build to an earlier commit or overwrite a previous release.
existing=$(gh api "repos/$GITHUB_REPOSITORY/git/matching-refs/tags/$tag" --jq '.[].ref')
if grep -Fxq "refs/tags/$tag" <<< "$existing"; then
    echo "Tag $tag already exists. Check the previous release before retrying." >&2
    exit 1
fi
gh release create "$tag" "${assets[@]}" SHA256SUMS.txt \
    --repo "$GITHUB_REPOSITORY" --target "$GITHUB_SHA" --title "DiskDelta $tag" \
    --notes-file "../docs/releases/$tag.md"
