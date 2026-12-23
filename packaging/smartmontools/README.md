# 随包构建 smartctl

DiskDelta 通过独立进程调用 [smartmontools 7.5](https://sourceforge.net/projects/smartmontools/files/smartmontools/7.5/) 的 `smartctl`。构建仅使用上游原版源码，启用内置硬盘数据库和 NVMe 扫描，不安装 `smartd` 或其他后台服务。

## 构建

在仓库根目录运行对应命令。默认输出位于 `target/smartctl/`，设置 `CARGO_TARGET_DIR` 可替换 `target`。

| 目标 | 构建环境 | 命令 | 输出 |
| --- | --- | --- | --- |
| macOS 11 及以上 | macOS 和 Xcode Command Line Tools | `sh scripts/build-smartctl.sh macos` | `macos/smartctl`，含 arm64 和 x86_64 |
| Windows x64 | Ubuntu 和 MinGW-w64 | `sh scripts/build-smartctl.sh windows` | `windows/smartctl.exe` |

Ubuntu 上可使用 `sudo apt-get install --no-install-recommends g++-mingw-w64-x86-64 make curl` 准备交叉编译工具。Windows 构建会检查 PE 架构及运行时依赖，打包时仍需在 Windows 上运行 `smartctl.exe -V`。

脚本先尝试上游下载地址，再尝试 [MacPorts 镜像](https://distfiles.macports.org/smartmontools/)。也可以用环境变量 `SMARTMONTOOLS_TARBALL` 指定本地源码归档。解压前统一检查 SHA-256，校验值可与 [Homebrew 公式](https://formulae.brew.sh/formula/smartmontools) 的同版本记录交叉核对。

```text
690b83ca331378da9ea0d9d61008c4b22dde391387b9bbad7f29387f2595f76e  smartmontools-7.5.tar.gz
```

## 再分发和离线重建

`smartctl` 采用 GPL-2.0-or-later。每个平台的构建目录均包含 `smartmontools/`，发布时一并保留其中的 `COPYING`、`AUTHORS`、完整源码 `smartmontools-7.5.tar.gz` 和构建脚本 `build-smartctl.sh`。升级时同步更新版本、校验值和打包检查，确保源码与可执行文件对应。

在具备相应工具链的可写目录运行 `sh /path/to/smartmontools/build-smartctl.sh macos` 或 `sh /path/to/smartmontools/build-smartctl.sh windows`。脚本会自动使用同目录的源码归档。重建的产物不含应用发布签名。
