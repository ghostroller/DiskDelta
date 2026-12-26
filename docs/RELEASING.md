# 构建与发布 DiskDelta

## GitHub Release

1. 在 `Cargo.toml`、`Cargo.lock` 中同步版本号，更新 README 中的下载示例，写好 `docs/releases/v<版本号>.md`。确认版本号和标签都未用过。
2. 将代码合入 `main`。日常推送和合并请求会构建并检查安装包，不创建 Release。推送到 main 时保留三平台的 packages-* 构建产物 3 天，可登录 GitHub 下载试用。
3. 在 GitHub 的 Actions → CI → Run workflow 选择 `main`，输入不带 v 的版本号。也可执行 `gh workflow run ci.yml --ref main -f version=0.2.4`。只需选择一种方式。
4. [CI](../.github/workflows/ci.yml) 在三个平台分别测试独立 CLI 与 GUI，构建并检查安装包。只有发布作业有仓库内容写权限。它检查版本和六个文件，生成 `SHA256SUMS.txt`，然后将 Release 标签指向本次受测提交。任一平台失败时不会执行发布作业。仓库为私有时下载需要对应访问权限。
5. 用 `gh release view v0.2.4` 核对目标提交和附件。在空目录执行 `gh release download v0.2.4 -R ghostroller/DiskDelta`，然后在 Linux 上执行 `sha256sum -c SHA256SUMS.txt`，macOS 可使用 `shasum -a 256 -c SHA256SUMS.txt`。

若构建失败，修复后重新触发。若上传时断网，先检查标签、草稿和附件。脚本不会覆盖已有标签。Windows 安装器未签名。macOS 的正式发布可配置 [Developer ID 签名与 Apple 公证](MACOS-SIGNING.md)。缺少全部凭据时只做应用临时签名，下载后仍可能触发安全提示。SHA-256 用于核对文件内容，不能替代发行者签名。

## 在本地构建

桌面版使用 Rust stable 1.97 或更高版本。`cargo test --locked --features app --lib` 可单独验证应用逻辑，无需安装图形库。`cargo test --locked --features gui-tests` 还会运行 nsh 的无头界面测试。

macOS 和 Windows 要先[构建随包 smartctl 及对应源码](../packaging/smartmontools/README.md)。构建产物须完整保留。各脚本从仓库根目录运行，输出到 `dist/`，不会安装系统任务。除 macOS 脚本自行编译外，先用 `cargo build --locked --release --features gui --bins` 构建程序。

| 系统 | 命令 | 构建条件与检查 |
| --- | --- | --- |
| macOS | `sh scripts/package-macos.sh --universal` | 安装 Xcode 命令行工具，使用 rustup 添加另一种 Mac 架构。先运行 `sh scripts/build-smartctl.sh macos`。用 lipo 检查三个程序，核验 PKG 中的双架构、程序字节、版本和许可文件。省略参数可只生成当前架构的本地 .app。 |
| Linux | `sh scripts/package-linux.sh` | nsh 桌面版需要 GTK 4.14 或更高版本。在 Ubuntu 24.04 上安装 `pkg-config libgtk-4-dev dpkg-dev desktop-file-utils`。脚本读取系统架构和动态库依赖，解开两个包比对程序并做离线回放。CI 另用 apt 模拟安装。 |
| Windows | `./scripts/package-windows.ps1` | 在 Ubuntu 上运行 `sh scripts/build-smartctl.sh windows`，把完整的 `target/smartctl/windows/` 复制到 Windows 相同的仓库相对路径。在 x64 PowerShell 中使用 MSVC 和 Inno Setup 6.3 或以上。检查安装器版本、便携包文件哈希、CLI 和 GUI 的版本命令。 |

Linux CI 先将独立构建的 CLI 保存到 `target/standalone/diskdelta`，与稍后编译的 GUI 一起打包。该文件不存在时脚本使用 `target/release/diskdelta`。本地重新构建时应同步更新独立 CLI。版本不一致会使打包失败。

复验 Linux 窗口需要 `fonts-noto-cjk dbus-daemon xvfb xauth weston`。先运行 `cargo build --locked --release --features gui --example desktop-smoke`，再运行 `sh scripts/smoke-linux.sh`。脚本用 GTK 的 Cairo 渲染器分别在 Xvfb 和 Weston 中打开离线回放，每次启动使用独立的 D-Bus 会话。

仍需在专用机器上验证全新安装、升级、卸载及系统安全策略。已配置自动检查时先用原 CLI 停用计划。核对 CLI 与 GUI 的路径、原数据目录和历史记录，按需重新注册，并按[实机待验清单](VALIDATION.md#实机待验)复核。
