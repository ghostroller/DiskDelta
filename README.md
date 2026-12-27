# DiskDelta

DiskDelta 追踪本机硬盘的 SMART 变化和系统存储异常。桌面版按需打开，命令行版可独立运行。系统计划唤起 CLI，串行读取到期盘、增量读取日志、保存快照并按需通知，完成后退出。手动检查所有 smartctl 可枚举的盘。正常检查无输出。

- [下载最新版](https://github.com/ghostroller/DiskDelta/releases/latest) · [桌面版](#桌面版) · [安装与检查](#安装与检查) · [运行与排查](#运行与排查) · [判断规则](#判断规则) · [离线回放](#离线回放)
- [需求与验收清单](DiskDelta-Requirements.md) · [开发计划与交付记录](docs/PLAN.md) · [测试结果和实机待验项](docs/VALIDATION.md)

![NSH 版硬盘总览，三份示例回放中的介质错误变化和同盘超时](docs/images/overview-nsh.jpeg)

## 桌面版

直接使用请先查看[三平台安装流程](#安装与检查)。桌面版使用 [Native Shell (NSH)](https://nsh.dev/docs/rust/) 0.11 的 Rust 组件。从源码构建需要 Rust stable 1.97 或更高版本和相应平台的 C 工具链。在仓库根目录构建同版本的两个程序。

```sh
cargo build --locked --release --features gui --bins
cargo test --locked --features app --lib
cargo test --locked --features gui-tests
```

| 平台 | 启动与依赖 |
| --- | --- |
| macOS 14 及以上 | 执行 `./target/release/diskdelta-gui`，或运行 `sh scripts/package-macos.sh` 后双击 `target/release/DiskDelta.app`。这是当前 Mac 的本地构建，未公证。配套 CLI 在应用包的 `Contents/MacOS`。 |
| Windows 10 1809 及以上 | 在 PowerShell 中执行 `.\target\release\diskdelta-gui.exe`，也可双击。将它和 `diskdelta.exe` 放在同一目录。缺少中文字体时请安装系统的简体中文字体。 |
| Linux | 在 X11 或 Wayland 桌面执行 `./target/release/diskdelta-gui`。需要 GTK 4.14 或以上和中文字体。在 Ubuntu 24.04 上构建可安装 `pkg-config libgtk-4-dev fonts-noto-cjk`。构建依赖见 [CI](.github/workflows/ci.yml)。无桌面主机只需 CLI。 |

界面使用系统字体，Windows 使用 DirectWrite，macOS 使用 Core Text，Linux 使用 GTK 和 Pango。原始输出保留等宽排版。

打开桌面版就能看到本机磁盘。Windows、macOS 和 Linux 先列出系统识别的物理盘，再显示可用的 SMART 数据。Linux 使用 sysfs 补充清单，跳过分区、空介质和常见虚拟设备，无法读取 SMART 时仍显示可识别的物理盘。插拔硬盘后点“重新检测”。启动和重新检测都只读一次，不保存历史、不发通知，不会在后台定时扫描。需要建立基线时点“立即检查”，各页右上角的刷新图标只重读已有记录和设置，读取时图标旋转，原内容保留到新数据返回。查看示例可直接使用[离线回放](#离线回放)，无需设备访问权限。命令行参数 `--data-dir` 指定数据目录，点击窗口左下角的“切换目录”可通过系统目录选择器打开其他数据目录。离线回放始终只读。切换目录不会改写已注册计划。

- **硬盘总览**按盘显示采集结果、有效时间和下次检查时间。在“已保存的检查”中切盘时，摘要和列表保持原位。下方保留原图表和盘号，读取较慢时显示半透明蒙版。读取失败时可重试，或返回上次查看的盘。可切换当前指标和最近 120 次采集的趋势。悬停可查看样本，也可按 Tab 聚焦趋势图，再用左右方向键逐条核对同秒样本和失败原因。观察期会分别列出当前 SMART 和 I/O 依据、稳定进度及解除条件。展开最近提醒可查看历史建议。最近一次检查中消失的路径会显示一次，此前的移除记录可从“身份待确认”追溯。
- **快照对比**默认选择最近两次有效快照，可跨页选起点和终点。选择“身份待确认”可单独追溯记录。设置起止快照或切换条件时，只在对比结果区显示加载提示。翻页时仅更新采集历史，复用同一浏览范围内没有变化的对比结果。原始输出在弹窗内单独读取，关闭后保持原浏览位置。刷新或切换目录后重新计算。
- **系统事件**可切换单盘与全机，区分发生和发现时间，查看更正依据、日志缺口与扫描异常。历史和事件每页 25 条，翻页期间保留本次浏览范围。切换事件类型或硬盘时只在列表上显示加载提示，读取失败时保留原结果。点击刷新图标回到首页，纳入新快照和新读到的迟到事件。
- **计划与诊断**可查看生效配置，查询、安装或卸载计划，检查依赖和补发通知。计划、配置和通知各自显示加载状态。操作通知在当前页右下角短暂显示，悬停或展开详情可暂停计时。查询会核对计划中的 CLI 和数据目录，分别提示未安装、目标匹配、不匹配或无法核实。变更后会复核结果。采集和通知投递分别报告。数据库读取失败时会提示原因，待发数量标为未知。点“修改频率”可调整常规、观察期和失败重试的间隔。其他设置可编辑 `config.toml`，改后点击刷新图标。可用 Tab 和 Enter 操作，Esc 取消确认。

红色标出需要核查的异常值、采集失败、配置错误和操作失败。橙色提示部分可读、日志缺口等情况。请结合文字说明和采集时间判断，采集失败可能由访问权限或连接引起。

只读预览使用程序随附的采集器或系统默认位置，避免在浏览其他目录时自动运行其中配置的程序。保存检查、诊断和计划管理由窗口异步调用同目录的同版本 CLI，使用所选目录的配置。读历史只需对目录和数据库有读取权限。写入、设备和日志访问另需相应权限。主窗口保持启动时的权限，不保存凭据。计划变更前会显示 CLI 和数据目录。Windows 安装、卸载计划，以及使用默认系统目录时的手动检查、补发和保存频率，会在确认后按需单独授权配套 CLI。自选目录中的日常操作沿用当前权限。关闭窗口后已启动的检查可独立结束，计划保持原状。

在 GUI 确认卸载后，CLI 会在移除任务前核对已注册的程序和数据目录。目标不匹配、注册不完整或无法核实时会阻止卸载。此时请先检查系统调度器和原安装位置，确认目标后可使用管理员 CLI 管理本机 DiskDelta 任务。注册或移除多个任务时，若中途失败，程序会按逆序尝试恢复。若提示恢复未完成，请核对系统任务和 `schedule status`，再决定是否重新安装。

## 安装与检查

**版本说明**　从 v0.2.4 起，Windows 和 macOS 包随附 smartctl。使用旧版时仍需另装 smartmontools。

从 [GitHub Releases](https://github.com/ghostroller/DiskDelta/releases/latest) 下载一份对应平台的安装包或便携包，以及 `SHA256SUMS.txt`。安装包和便携包都含同版本 CLI 和 GUI，请完整解压并保留目录结构。GitHub 列出的 Source code 是源码。

| 平台 | 安装包 | 便携包 | 核对 SHA-256 |
| --- | --- | --- | --- |
| [macOS](#macos) | `macos-universal.pkg` | `macos-universal.zip` | `shasum -a 256 文件名` |
| [Linux x86_64](#linux) | `linux-x86_64.deb` | `linux-x86_64.tar.gz` | `sha256sum 文件名` |
| [Windows x64](#windows) | `windows-x86_64-setup.exe` | `windows-x86_64.zip` | `Get-FileHash 文件名 -Algorithm SHA256` |

表内为文件名后缀。安装前请将命令输出与校验清单中该文件的值逐位比对。未配置 Developer ID 时，macOS 应用采用临时签名，安装包未签名或公证，打开时仍可能提示“Apple 无法验证”。Windows 安装器也未做发行者签名。请确认下载来源可信并遵循设备安全策略。

安装不会自动采集、注册 DiskDelta 计划或覆盖配置。Windows 和 macOS 的安装包与便携包均内置 smartctl 7.5、[对应源码和许可](packaging/smartmontools/README.md)。首次打开即可查看磁盘。若配置了 `smartctl` 路径，手动检查和系统计划仍以该配置为准。硬盘和日志访问可能需要管理员权限。仅需查看示例时可直接使用[离线回放](#离线回放)。程序只调用只读查询，不启用 SMART、不启动自检、不修改盘上数据。

**源码构建**需要 Rust stable（独立 CLI 1.89 或以上，桌面版 1.97 或以上）和目标平台的 C 编译工具链。SQLite 随程序编译。

```sh
cargo build --release --locked
cargo test --locked
```

默认构建只生成 CLI，无需桌面库。`app` 功能启用[应用层](src/app/mod.rs)，负责读取数据、筛选、分页、预览和操作确认。`gui` 功能启用 [NSH 界面](src/desktop/mod.rs)，界面读取 `Session::screen()` 并通过 `Session::dispatch()` 发送命令。`gui-tests` 另启用 NSH 的无头测试驱动。打包与 CI 操作见[发行流程](docs/RELEASING.md)。先手动验证，再按需安装计划。下方各平台命令中，`schedule install` 仅在希望自动检查时执行。系统计划以 root 或 SYSTEM 运行。请使用管理员控制的可执行文件、smartctl、配置和数据目录，避免让普通用户可写的副本被系统计划执行。

**从 v0.2.2 或 v0.2.3 升级**时同时替换 CLI 和 GUI，数据库仍为版本 8，无需迁移。新快照使用规则 v6，旧快照和已排队的通知保留原文。

**从 v0.1 至 v0.2.1 各版本升级**时先暂停写入并备份数据库和配置。替换原安装位置的 CLI，同时更新 GUI。确认数据目录无误后，用有写权限的账户执行 `diskdelta --data-dir <目录> status`，由新 CLI 将旧库迁移至版本 8。升级离线库时加上 `--offline`。GUI 浏览不会升级数据库。请勿混用旧版 CLI。用 `schedule status` 复核任务，若程序或数据目录移动，使用新路径重新安装计划。

升级会保留历史判断、原始输出和待发通知。程序从已有记录恢复标识冲突，并按问题分别计算提醒间隔。旧提醒无法唯一对应原快照时，升级后首次检测到同一问题时可能会重新提醒。

### macOS

双击 `.pkg` 按提示安装，或将 ZIP 中的 `DiskDelta.app` 放入“应用程序”。两种包同时支持 Apple Silicon 和 Intel。不需要额外安装 Homebrew 或 smartmontools。若设备策略要求 Apple 公证，请使用已公证版本或自行从可信源码构建，不要关闭系统安全检查。仅从源码编译时需要 Xcode 命令行工具。默认数据目录为 `/Library/Application Support/DiskDelta`。程序优先使用应用包内的 smartctl，源码开发时也能查找 Homebrew 常见安装位置。系统任务可在无人登录时采集。

```sh
cli=/Applications/DiskDelta.app/Contents/MacOS/diskdelta
"$cli" devices
"$cli" doctor
sudo "$cli" check
sudo "$cli" status
# 有需要时启用自动检查
sudo "$cli" schedule install
sudo "$cli" schedule status
# sudo "$cli" schedule uninstall
```

卸载前先用上面的命令移除已启用的计划，再退出并移除 `/Applications/DiskDelta.app`。数据目录保留。

launchd 在 `/Library/LaunchDaemons` 管理 `local.diskdelta.boot` 和 `local.diskdelta.timer`。启动项在加载后等待 120 秒，首次安装或更新加载也可能触发。周期项使用日历触发，默认每小时第 0、30 分钟运行。通知投递给本机控制台用户，依赖 osascript 和系统通知权限。

### Linux

在 Debian / Ubuntu 的下载目录中运行下方第一行，由 apt 解析依赖。安装后从应用菜单打开 DiskDelta。其他 glibc 兼容发行版可解压 tar.gz，参阅[包内说明](packaging/linux/INSTALL.txt)安装 smartmontools、字体和图形运行库并执行 `./diskdelta-gui`。系统计划和日志依赖 systemd 与 journald。桌面通知还使用 loginctl、runuser 及活动用户的 D-Bus。默认数据目录为 `/var/lib/diskdelta`。

```sh
sudo apt install ./DiskDelta-0.2.9-linux-x86_64.deb
sudo /usr/bin/diskdelta doctor
sudo /usr/bin/diskdelta check
sudo /usr/bin/diskdelta status
# 有需要时启用自动检查
sudo /usr/bin/diskdelta schedule install
sudo /usr/bin/diskdelta schedule status
# 卸载前先移除已启用的计划，再移除软件包
# sudo /usr/bin/diskdelta schedule uninstall
# sudo apt remove diskdelta
```

系统级 `diskdelta-boot.timer` 使用 OnBootSec=2min，开机已超过两分钟时首次启用可立即触发。另一个 `diskdelta-timer.timer` 默认在每小时第 0、30 分钟唤起，启用 Persistent。对应 service 均为一次性任务。没有桌面也能采集，通知需要 seat0 上活动的 X11 或 Wayland 用户。

### Windows

在“计划与诊断”点“安装计划”或“卸载计划”，核对配套的 `diskdelta.exe` 和数据目录后再确认。普通窗口会通过 Windows 用户账户控制（UAC）单独请求授权此 CLI 执行本次操作并复核计划。取消授权不会更改计划。已用管理员权限启动时无需再次授权。卸载时，CLI 会先核对三项任务的目标，移除后逐项复查。数据和历史记录保留。

系统计划以 SYSTEM 运行。安装版会在首次创建默认系统目录时设置受保护的权限。管理员和 SYSTEM 可写，普通账户保留读取权限。系统任务启动前核对 CLI、smartctl、数据目录、配置、数据库及锁文件等对象的所有者、访问规则和路径。目录可被普通账户替换、包含重解析点、工具不受保护等情况下会拒绝执行。可从“计划与诊断”或 `diskdelta.exe security` 只读复查权限。已有配置和旧目录不会被安装程序自动接管，升级前请管理员核实内容来源，再保护现有目录。若授权后仍提示 `0x80070005`，请检查任务计划程序的任务权限和组织策略。普通窗口查询时可能看不到受限任务，可用管理员 PowerShell 复核。

运行 `setup.exe`，按提示以管理员权限安装到 Program Files，从开始菜单启动 DiskDelta。便携版解压后运行 `diskdelta-gui.exe`。存放在用户可写位置的便携版不能直接请求管理员授权，可选择单独的可写目录进行普通检查。仅从源码编译时需要 Rust MSVC 和 Visual Studio C++ Build Tools。请把 `smartctl.exe`、`diskdelta.exe` 和 `diskdelta-gui.exe` 保留在同一目录。普通账户可先查看设备清单。若显示“权限不足”，请确认程序来源后尝试以管理员身份运行。调度和日志使用系统 Windows PowerShell、ScheduledTasks 模块及 System 日志。默认数据目录为 `%ProgramData%\DiskDelta`。以下命令在管理员 PowerShell 中执行。

```powershell
$dest = Join-Path $env:ProgramFiles 'DiskDelta'
$exe = Join-Path $dest 'diskdelta.exe'
& $exe devices
& $exe doctor
& $exe check
& $exe status
# 有需要时启用自动检查
& $exe schedule install
& $exe schedule status
# & $exe schedule uninstall
```

卸载前先停用已注册的计划，再通过“设置 → 应用 → 已安装的应用”卸载 DiskDelta。便携版仅删除程序文件。默认数据目录会保留。

启用计划时安装三项 SYSTEM 任务。`DiskDelta-Boot` 开机延迟两分钟，`DiskDelta-Timer` 默认从午夜起每 30 分钟重复并启用错过后补跑。`DiskDelta-Logon` 在登录和解锁时运行 `flush`，只投递队列中的通知，不采集硬盘。任务路径避免百分号和双引号。

**更新旧计划**　若原有 `DiskDelta-Logon` 只在登录时触发，升级程序后请在“计划与诊断”中再次点击“安装计划”，或在管理员 PowerShell 中运行上面的 `& $exe schedule install`。无需先卸载。仅替换程序不会给旧计划添加解锁触发器。

CLI 将限时运行的外部命令放入 Windows 作业对象，超时后一起清理子进程。启动时使用[进程快照 API](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psscapturesnapshot)定位新进程的线程，该 API 要求 Windows 8.1 或 Server 2012 R2 及以上。若外层任务限制嵌套作业，命令会报告启动失败，请核对调度环境。

## 运行与排查

下文用 `diskdelta` 表示已安装的程序。使用同一数据目录及有相应权限的账户。普通用户可先使用 `diskdelta --data-dir ./diskdelta-data check`，对硬盘、系统日志的访问能力取决于现有系统权限。

| 目的 | 命令 |
| --- | --- |
| 只读检测本机磁盘，不创建数据库或写入历史 | `diskdelta devices` |
| 查看工具位置、依赖和可枚举路径数 | `diskdelta doctor` |
| 忽略到期时间并手动检查 | `diskdelta check` |
| 查询最近运行、盘 ID、采集状态、最近有效快照、下次到期与待投递数量 | `diskdelta status` |
| 按盘查看快照 ID、规则版本和判断依据 | `diskdelta history --disk 1` |
| 比较最近两次有效快照 | `diskdelta diff --disk 1` |
| 比较两次指定快照，只显示变化 | `diskdelta diff --disk 1 --from 2 --to 8 --changed-only` |
| 只看异常项 | `diskdelta diff --disk 1 --abnormal-only` |
| 查看第 8 条快照的 smartctl 原始输出 | `diskdelta raw 8` |
| 列出历次身份待确认的快照 | `diskdelta unconfirmed` |
| 列出扫描异常，按运行编号查看原始输出和诊断 | `diskdelta scan`、`diskdelta scan 3` |
| 查看全部事件及覆盖缺口，或过滤到指定盘 | `diskdelta events`、`diskdelta events --disk 1` |
| 尝试投递待发通知 | `diskdelta flush` |
| 管理计划 | `diskdelta schedule install`、`diskdelta schedule status`、`diskdelta schedule uninstall` |

`raw` 将主查询的原始内容写入标准输出，非零退出码和附加诊断写入标准错误。可分别重定向，避免混入 JSON。

注意区分盘 ID、快照 ID 与运行编号。同一次任务中的快照和新发现事件可通过运行编号对照，事件还保留实际发生时间。数据库使用 UTC Unix 秒，终端和通知显示本地时间及偏移。差异按指定顺序计算，禁止跨盘比较。缺失字段或失败快照的值显示未知。反向比较或时间未前进时只显示可比差值，不判断增长或重置。跨越计数器重置、无效样本、字段缺失、单位改变或时间倒退时，首尾差值仅供核对，无法据此确定区间增量。仅异常视图也显示首尾相同的累计错误计数在区间内出现的重置等中断。仅变化视图按首尾筛选。两个筛选参数互斥。

### 采集与权限

- **本机预览能读取 SMART，但“已保存的检查”提示找不到 `smartctl`**。先核对报错对应的时间和运行编号。升级后仍会保留之前的失败记录，“重新检测”只更新预览。点“立即检查”重新采集并保存。若新一轮仍报错，到“计划与诊断”点“检查依赖”，核对所选目录的 `config.toml` 是否指定了失效的 `smartctl` 路径。以往的报错可在“系统事件”的“扫描异常”中查看。
- Windows 通过系统 CIM 获取物理盘清单，macOS 读取 I/O Registry 的整盘记录。macOS USB 硬盘盒可能仅提供型号、容量和驱动统计。读写字节数与错误次数属于当前驱动实例，重新连接或重启后可能重置。它们不能证明磁盘健康，不计入 SMART 快照或历史趋势。应用不卸载卷、不接管 USB、不安装内核驱动。
- 清单和 SMART 的设备路径仅在本次检测中对应。只有 smartctl 可枚举的路径才参与保存检查和自动计划。无法读到 SMART 时，先确认系统能否提供透传通道，再检查账户权限。

- 数据目录中 `diskdelta.sqlite` 保存历史及原始输出，`diskdelta.lock` 用于进程级互斥，手动检查成功时还会更新锁文件的修改时间，文件在进程退出后可以保留。数据库迁移保留旧快照的规则版本、判断依据及待投递通知。重复安装更新本项目计划，卸载仅移除任务，保留配置、数据库和历史。
- 扫描失败时保存可得的标准输出、标准错误、退出状态和超时信息。单个输出流最多保留前 8 MiB，超限标记截断，不把截断数据当作完整结果。
- 扫描使用 `smartctl --scan -j`。查询使用 `-j -i -H -A -c`，对非 NVMe、非 SNT 查询尽量使用 `-n standby,3` 避免唤醒。只有实际请求了这个选项且无矛盾诊断时才凭退出码 3 判断休眠，明确的权限拒绝会报告并重试。有温度但缺少上下限时，仅对身份可靠、明确支持 SCT 数据表的有效 ATA 设备追加一次 `-l scttemphist` 查询。补读使用 `-n standby,3,5`，最多等待 5 秒，重新核对身份后仅补齐阈值。补读失败会保留主查询结果。USB、SAT 自动识别、部分 RAID、SCSI 和不提供待机状态的设备仍可能被唤醒。只覆盖 smartctl 能枚举且驱动允许查询的设备。
- WWN、EUI 或逻辑单元标识优先，回退到完整的型号、序列号和容量。Apple NVMe 缺少容量时，用 ioreg 中唯一匹配型号和序列号的整盘补全。路径只用于安排查询。冲突、重复或身份不足的记录标为待确认，不合并历史。同轮重复的标识和不同轮次已证实冲突的标识都会留在本机库中。即使以后只检测到其中一块盘，也不能仅凭该标识恢复关联。重复的型号、序列号、容量组合需用独立的可靠硬件标识区分。只在原槽中换盘且系统扫描路径无变化时，可能等到下次到期或手动检查才能发现。
- 休眠、权限不足、不支持、未发现、超时和读取失败均不代表健康。失败不覆盖有效基线。部分可读只比较确实获得的可比字段，保留退出状态给出的健康警告。扫描不完整时继续处理可枚举设备，未列出的盘不判为断开。配置无效、枚举完全失败或数据库错误会让检查返回非零状态。单盘问题、扫描警告和日志缺口可查状态及事件。
- 数据库会保留盘序列号、原始 JSON 和本机日志摘要，请限制数据目录访问。历史随检查累积，程序不自动删除，也不跨系统同步或合并。

## 判断规则

| 证据 | v6 处理 |
| --- | --- |
| 厂商健康失败、NVMe Critical Warning、当前 ATA 厂商预故障阈值 | 首次即警告，解释警告位，建议尽快备份 |
| 介质与完整性错误、重映射扇区 | 首次非零显示历史存量。随后按真实间隔计算新增及每小时速率 |
| 待处理、离线不可纠正扇区 | 当前非零或新增时提示，回落仍留痕，不能据此判定已修复 |
| CRC、命令超时、控制器重置 | 首先核查链路、供电和控制器。无定位证据的重置只保留为主机事件 |
| 温度、寿命消耗、备用空间 | 温度达到设备上限或降至下限、寿命消耗达到设备阈值（缺省 100%）、备用空间降至设备阈值时提示。SATA SSD 只采用含义明确的标准化指标 |
| 通电时间、读写量、不安全关机 | 作为背景。无可信解释的 ATA 自定义字段仅列原值 |

若 SMART 报告通过而进程或 JSON 退出状态含掩码 8，保留原始证据并标明冲突，按健康检查失败处理。NVMe 两处警告值若有一处非法，保留原始信息及另一处的有效警告位，标记部分可读。此时另一处为零也不能证明警告已解除。

同一块盘连续两段速率均为正且后段更高才判为增长加快。采集失败保留前次有效基线。同盘累计错误字段缺失后恢复，若同单位读数高于此前有效值，仍提示上升风险。跨缺失或失败区间的首尾差值仅供核对，不据此确定新增量或推算速率。无身份的超时留在待确认记录中，下次确认同盘时可提示同路径覆盖缺口。重置、时间未前进、字段缺失或单位变化会中断相应区间。失败快照不补零。变化速率不用于预测剩余寿命。

### 事件、到期与提醒

Windows 上，即使主窗口已经关闭，DiskDelta 也会在已解锁的本机桌面弹出普通权限的“硬盘提醒”。每批最多显示 20 条告警或恢复信息。窗口读取已有记录，不触发新检查。点击“查看硬盘总览”可打开同一数据目录。仅有远程桌面会话时无法接收本机提醒。

锁屏或无人登录时，提醒保留在队列中。启用[新版 Windows 计划](#windows)后，登录或解锁会自动补发。CLI 收到 DiskDelta 提醒窗口的就绪回执后才将该批记录标为已投递。回执表示窗口已就绪，不代表用户已读。若缺少配套的 `diskdelta-gui.exe`、窗口启动失败或回执超时，提醒仍待发，不再改用 Windows 警告框。可在“计划与诊断”中点“补发通知”，或等待下次实际检查。离线回放不会弹出提醒。

- Windows 使用 System 日志 RecordId 和时间锚点，筛选 disk 7、9、11、15、51、153、157 与常见存储驱动 129，包括 UASPStor。升级到 v0.2.5 后，已有游标的库会在检查时分批补读先前遗漏的 UASPStor 129，范围限于首次检查前 24 小时以来且不超过最近七天。控制器重置保留在全机时间线。Windows 物理盘号可能复用，与 DiskDelta 盘 ID 分开显示。
- v0.2.6 对最近七天的 Windows 磁盘及重置事件核对 Partition、Kernel-PnP 和 Storage-ClassPnP 日志。只查事件前 24 小时内的记录，有启动记录时再限制在本次启动后。设备实例 ID 仅用于内存比对。保存的说明包括时间、设备型号及记录编号，不改变原归属、告警和观察频率。缺少记录、日志权限不足、时间回拨或设备冲突时会注明限制。新证据在下次检查时写入，浏览旧库不会触发硬件探测或补读。Linux 使用 journalctl 内核日志游标。两者首次回溯 24 小时，单批上限分别为 512 条候选事件、4096 条内核记录。
- Windows 分页时以最后一条有效记录的编号和时间续读。Linux 按[正向条数限制](https://man7.org/linux/man-pages/man1/journalctl.1.html)从锚点读取，输出超限时在同一 15 秒预算中逐次减半，只按完整页推进。最小可推进页仍超限时报告缺口并保留游标。对没有诊断信息的 JSON 查询额外执行一次零行权限检查，已读到部分记录时也能提示可见范围受限。
- macOS 使用 Unified Log 内核存储关键词和时间游标，首次回溯 30 分钟，边界重叠两秒，积压时每轮最多推进约一小时，最多回溯七天。单批超过 8 MiB 时在原有 30 秒预算内缩小时间范围重试一次，仍超限则报告缺口并保留游标。按启动标识和单调时间等字段去重。系统静默清理日志或隐藏字段会影响覆盖，无法保证检测每次轮转。
- 优先使用无冲突且唯一的设备序列号。同时提供路径时，按事件发生时的盘位记录核对，证据冲突则保留在主机时间线。只有路径线索时，以该盘前后两次实际身份确认划分区间，迟到事件也需要同盘证据。时钟回拨导致的重叠时段不凭路径归盘或撤销既有证据。回拨前产生、回拨后补读且能由已记录回拨解释的事件保留原时间。发现时间按读取完日志的时间记录，旧库未保存时只标明发现该事件的运行。区间内有换盘、断开或身份冲突就不归盘。迟到的断开证据可撤销路径归属，保留原盘和更正记录，后续统计采用更正结果。未到期时尝试用系统设备元数据复核，无可靠证据则保留为主机事件。Linux NVMe 控制器须通过 sysfs 和盘身份唯一匹配命名空间。正常拔出不单独判故障。日志仅能展示时间关联，下次任务运行时才可发现。
- 同盘 I/O 异常按实际发生时间判断，分批或延迟超过一天读到也会核对历史窗口。ATA 厂商故障需逐项明确解除，字段消失不计为解除。仅有退出状态的预故障位（掩码 16）报警时，后续必须有显式的预故障属性状态证明解除。身份待确认的设备出现阈值异常时按观察间隔复查该路径，仍独立保留历史。待确认设备拔出或可用身份变化后，旧提醒的冷却时间不会抑制新设备告警。
- 同盘在滚动 24 小时内至少两条不同 I/O 错误或超时，即使 SMART 通过也独立提醒。新增介质错误、当前健康警告或上述重复异常让该盘进入观察期。默认常规 6 小时，观察 30 分钟。连续三次完整有效、无新增且相关警告已解除后恢复常规。新观察仅要求复核触发异常的字段和必要阈值。无关背景字段缺失会提示，不阻止恢复。旧观察沿用原有复核要求。失败、休眠和部分可读不增加稳定次数，失败或休眠通常在 60 分钟后重试。总览优先显示实际重试时间，日志触发观察不会绕过重试限制。因 I/O 异常进入观察期的盘遇到日志缺口时不累计稳定次数。新的同盘 I/O 异常会清零稳定次数。
- 调度器默认每半小时唤起。到期时间是最早检查时间，实际执行还受下次唤起、睡眠、关机和系统延迟影响。错过多次只检查一次。开机独立检查。本次启动后，若某盘在开机任务请求前 150 秒内或等锁期间已由定时或开机任务检查，便跳过该盘。无法获取系统启动时间时，自动任务只按此时间窗合并。手动检查只有在开机任务实际等锁期间提交，且可由锁文件时间和运行编号确认，才会代替该盘的开机检查。此前刚完成的手动检查不影响开机，时间标记不可靠时仍独立检查。定时任务以触发所在分钟计算下次到期，避免几秒延迟多等一个唤起周期。仅有任务到期或发现路径、身份变化时才做对应 SMART 查询。
- 通知与快照一起提交，提交后再输出检查诊断。新通知中已确认盘带总览对应的本机盘 ID，身份待确认时保留路径及状态。已确认盘的访问异常按盘区分，待确认盘按槽位和可见身份区分。不同健康问题和 NVMe 警告位各自计时，缺少复核证据不会清除提醒记录。未变化的问题默认 24 小时内去重。时钟回拨后从校正时间重新计时，新增严重证据和观察状态变化及时提醒。每次真实检查均尝试补发，单轮最多 20 条。无会话或调用失败保留队列，macOS 和 Linux 在登录后的下次唤起补发。系统接受消息后仍可能受专注模式或桌面通知设置影响。
- 从 v0.2.5 起，在“计划与诊断 → 检查设置 → 修改频率”中可为当前数据目录设置三项间隔，均为 1–10080 整数分钟，观察期不能长于常规间隔。保存需要目录和配置的写权限。界面只修改 `config.toml` 的三项频率，保留其他设置和注释。也可参考[配置样例](config.example.toml)手动编辑。各盘从下次采集后按新配置计算到期时间，点“立即检查”可提前重算。
- 安装计划时按 30 和三项分钟数的最大公约数设置系统唤起间隔。例如常规 45、观察 15、失败重试 10 分钟时，系统每 5 分钟唤起 CLI。额外唤起时无盘到期就跳过采集，仍保留半小时的设备发现和日志检查。更改配置不会直接修改系统任务。若唤起间隔变化，请点“安装计划”确认更新，或以管理员权限执行 `diskdelta schedule install`。即使配置无效，仍可查看状态、查询历史和补发已有通知。

## 离线回放

要自动验证桌面启动，可在有图形会话的机器运行 `cargo run --locked --release --features gui --example desktop-smoke`。它使用带中文和空格的临时目录，回放三份示例，检查窗口布局和中文文本测量，关窗后比对数据库内容。无桌面的 Linux 环境可用 [Xvfb 和 Weston 复验](docs/VALIDATION.md#复验命令)。

使用新的可写目录。回放只读取示例并写入独立的 `replay.sqlite`，不会访问真实 SMART、系统事件或桌面通知。离线库中的待投递数表示模拟产生的通知。

```sh
diskdelta --data-dir ./demo check --replay examples/check-1.json
diskdelta --data-dir ./demo check --replay examples/check-2.json
diskdelta --data-dir ./demo check --replay examples/check-3.json
diskdelta --data-dir ./demo --offline history --disk 1
diskdelta --data-dir ./demo --offline diff --disk 1 --changed-only
diskdelta --data-dir ./demo --offline events
diskdelta-gui --data-dir ./demo --offline
```

如果未将程序目录加入 PATH，可把命令名换成上文构建目录下的相应路径。回放窗口仅打开已有的 `replay.sqlite`，禁用所有实机操作。可选的顶层 `scan` 对象接受 `stdout`、`stderr`、`exit`、`timeout`，用于模拟设备枚举异常。成功枚举的各路径和设备类型应在 `devices` 中有相应样本。

三次模拟的错误数为 0、3、5。预期看到 0.5 和 2 次/小时、增长加快、两次同盘超时及单独的控制器重置。可用 `check --replay FILE --trigger timer` 或 `--trigger boot` 回放调度。文件中 `at` 是 UTC 秒，`devices` 是当轮枚举完整列表。每项的 `raw` 接受 JSON 对象或原始输出字符串，可附 `exit`、`stderr` 和 `timeout`。可选的 `events`、`cursor`、`gaps` 分别模拟事件、日志游标和覆盖缺口。
