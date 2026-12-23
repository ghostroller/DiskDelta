#!/bin/sh
# Only the trusted release step may receive signing secrets. See docs/MACOS-SIGNING.md.
set +x
set -eu
cd "$(dirname "$0")/.."
unset MACOS_SIGNING_KEYCHAIN MACOS_NOTARY_PROFILE
if [ -z "${MACOS_CERTIFICATES_P12_BASE64:-}${MACOS_CERTIFICATES_PASSWORD:-}" ] &&
    [ -z "${MACOS_APPLICATION_IDENTITY:-}${MACOS_INSTALLER_IDENTITY:-}" ] &&
    [ -z "${MACOS_NOTARY_KEY_BASE64:-}${MACOS_NOTARY_KEY_ID:-}${MACOS_NOTARY_ISSUER:-}" ]; then
    exec sh scripts/package-macos.sh --universal
fi

# A partially configured release must never silently skip notarization.
: "${MACOS_CERTIFICATES_P12_BASE64:?缺少签名证书}"
: "${MACOS_CERTIFICATES_PASSWORD:?缺少证书密码}"
: "${MACOS_APPLICATION_IDENTITY:?缺少应用签名身份}"
: "${MACOS_INSTALLER_IDENTITY:?缺少安装包签名身份}"
: "${MACOS_NOTARY_KEY_BASE64:?缺少公证密钥}"
: "${MACOS_NOTARY_KEY_ID:?缺少公证密钥 ID}"
: "${MACOS_NOTARY_ISSUER:?缺少公证 Issuer ID}"
if [ "${GITHUB_ACTIONS:-}" != true ] || [ "${RUNNER_ENVIRONMENT:-}" != github-hosted ] ||
    [ "${RUNNER_OS:-}" != macOS ] || [ "${GITHUB_EVENT_NAME:-}" != workflow_dispatch ] ||
    [ "${GITHUB_REF:-}" != refs/heads/main ]; then
    echo '仅允许在 GitHub 托管的 macOS 运行器上手动发布 main 分支时导入凭据。' >&2
    exit 1
fi

work=$(mktemp -d "${RUNNER_TEMP:?}/diskdelta-sign.XXXXXXXX")
export MACOS_SIGNING_KEYCHAIN="$work/release.keychain-db"
export MACOS_NOTARY_PROFILE=diskdelta-release
cleanup() {
    if [ -f "$MACOS_SIGNING_KEYCHAIN" ]; then
        security delete-keychain "$MACOS_SIGNING_KEYCHAIN" || echo '删除临时钥匙串失败，将清理临时目录。' >&2
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

# Restrict raw credentials to this step and remove them before running Cargo.
(
    umask 077
    printf '%s' "$MACOS_CERTIFICATES_P12_BASE64" | base64 --decode > "$work/signing.p12"
    printf '%s' "$MACOS_NOTARY_KEY_BASE64" | base64 --decode > "$work/notary.p8"
)
unset MACOS_CERTIFICATES_P12_BASE64 MACOS_NOTARY_KEY_BASE64
password=$(openssl rand -hex 32)
security create-keychain -p "$password" "$MACOS_SIGNING_KEYCHAIN"
security set-keychain-settings -lut 3600 "$MACOS_SIGNING_KEYCHAIN"
security unlock-keychain -p "$password" "$MACOS_SIGNING_KEYCHAIN"
security import "$work/signing.p12" -k "$MACOS_SIGNING_KEYCHAIN" -f pkcs12 -x \
    -P "$MACOS_CERTIFICATES_PASSWORD" -T /usr/bin/codesign -T /usr/bin/pkgbuild
unset MACOS_CERTIFICATES_PASSWORD
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$MACOS_SIGNING_KEYCHAIN" >/dev/null
unset password
xcrun notarytool store-credentials "$MACOS_NOTARY_PROFILE" --keychain "$MACOS_SIGNING_KEYCHAIN" \
    --key "$work/notary.p8" --key-id "$MACOS_NOTARY_KEY_ID" --issuer "$MACOS_NOTARY_ISSUER"
unset MACOS_NOTARY_KEY_ID MACOS_NOTARY_ISSUER
rm -f "$work/signing.p12" "$work/notary.p8"
sh scripts/package-macos.sh --universal
