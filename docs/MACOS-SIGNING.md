# macOS 发行签名与公证

要让从网上下载的安装包通过 Apple 验证，需要有效的 Developer ID 和公证凭据。在 GitHub Actions 的 Secrets 中一次配齐下列七项。仅向受信任的 `main` 手动发布步骤提供凭据，勿将证书、密钥或 Base64 内容写入仓库或日志。

| Secret | 内容 |
| --- | --- |
| `MACOS_CERTIFICATES_P12_BASE64` | 同时包含 Developer ID Application 和 Developer ID Installer 两个证书及其私钥的加密 `.p12` 文件，以 Base64 编码 |
| `MACOS_CERTIFICATES_PASSWORD` | 导出 `.p12` 时设置的非空密码 |
| `MACOS_APPLICATION_IDENTITY` | 完整应用签名身份，如 `Developer ID Application: Example Inc. (TEAMID)` |
| `MACOS_INSTALLER_IDENTITY` | 完整安装包签名身份，如 `Developer ID Installer: Example Inc. (TEAMID)` |
| `MACOS_NOTARY_KEY_BASE64` | 同一团队的 App Store Connect 团队 API 私钥 `.p8`，以 Base64 编码 |
| `MACOS_NOTARY_KEY_ID` | 上述团队 API 密钥的 Key ID |
| `MACOS_NOTARY_ISSUER` | App Store Connect 的 Issuer ID（UUID） |

在 [CI](../.github/workflows/ci.yml) 中从 `main` 运行手动发布。[CI 脚本](../scripts/package-macos-ci.sh) 仅在 GitHub 托管的 macOS 运行器上导入凭据。它创建独立的临时钥匙串，验证公证凭据，随即删除解码的证书和密钥文件，退出时清理钥匙串。七项全空时仍可构建临时签名版本，此类下载仍可能出现“Apple 无法验证”。只配置部分凭据、签名失败或 Apple 未接受公证时，打包步骤会失败。

[打包脚本](../scripts/package-macos.sh) 先签名 CLI、smartctl 和应用，再将应用的 ZIP 送交 Apple 公证。公证票据装订到应用后重新生成 ZIP。PKG 单独签名、公证并装订。

## 首次正式发布后的验证

在另一台 Mac 上用浏览器下载两个附件。对 PKG 执行 `pkgutil --check-signature <文件.pkg>` 和 `xcrun stapler validate <文件.pkg>`，对解压出的应用执行 `xcrun stapler validate DiskDelta.app`。分别在干净环境打开应用、安装 PKG，并检查离线首次启动。保留系统安全策略和下载隔离属性，验收时记录 macOS 版本及芯片架构。

如需排查凭据或公证失败，请参阅 [GitHub 的证书配置指南](https://docs.github.com/en/actions/how-tos/deploy/deploy-to-third-party-platforms/sign-xcode-applications) 和 [Apple 的公证流程说明](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)。
