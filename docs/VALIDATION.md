# DiskDelta 验证记录

## v0.2.4 计划变更和异常提示

2026-12-26，Windows x64 上的 `cargo test --locked --features gui-tests --no-fail-fast` 通过 247 项，单独启用 `app` 的库测试通过 130 项。默认功能和 `gui-tests` 的全目标 Clippy 及格式检查通过。NSH 无头测试覆盖安装和卸载确认、取消操作、无效配置的红色提示及两种窗口宽度下的离线浏览。应用层测试覆盖采集失败后恢复、异常计数、趋势中断、历史异常、日志缺口及扫描失败。

默认功能测试通过 201 项。Release 实窗测试成功加载 3 个快照，退出后回放库逐字节不变。另在 Windows 桌面检查了[异常趋势和最新读数](images/overview-nsh.jpeg)。

Windows 授权通道只接受安装和核验目标后的卸载请求。测试使用模拟调度器及离线 CLI 验证参数、授权取消、回执、目标不匹配和变更后的核验。未在开发机实际授权或修改系统任务。实机验证时，在下方安装测试通过后，分别取消卸载确认、取消 UAC，核实三项计划均保留。再确认卸载并仅授权配套 CLI，核实任务均已移除，主窗口权限、配置与历史不变。

## Windows 计划安装授权

2026-12-23，Windows x64 上 `cargo test --locked --features gui-tests --no-fail-fast` 通过 240 项。模拟调度器覆盖非管理员拒绝、授权后仍返回 `0x80070005`、回滚成功与失败、复核发现缺少任务。NSH 无头测试检查授权说明和取消确认。单测覆盖 Windows 命令行参数、模拟用户取消 UAC 和缺失回执。跨进程测试用实际 CLI 拒绝离线安装、版本不匹配和非安装操作，并从会话内共享内存读回结果。

未在本机请求真实 UAC 或更改系统计划。实机验收请在隔离 Windows 测试机上使用管理员控制的程序与数据目录。以普通权限启动 GUI，先取消安装确认，再取消 Windows 授权，两次均应保持计划不变。最后同意授权，核对 UAC 所示程序为配套 CLI，主窗口权限不变，三个任务均显示目标匹配。在管理员 PowerShell 中使用同一 CLI 和数据目录复核 `schedule status`。

## NSH 桌面版

2026-12-23 在 Windows x64 上使用 Rust 1.100.1 GNU 工具链验证。仅启用 `app` 的库测试通过 117 项。默认 CLI 和 `app` 的依赖树均不含 NSH。启用 `gui-tests` 的全量测试通过 232 项，其中 3 项使用 NSH 无头驱动，覆盖两种窗口宽度、回放导航、图表、原始输出、键盘操作和取消计划安装。

Release 实窗测试加载三份临时回放，核对样本数、增长判断、窗口布局和中文文本测量，正常退出后逐字节核对回放库。另在 Windows 桌面查看[硬盘总览](images/overview-nsh.jpeg)、快照对比、系统事件和计划与诊断，试用指标菜单、原始输出弹窗和系统目录选择器。未操作实际硬盘和系统任务。本次未在 macOS 或 Linux 上运行新版窗口，以下历史结果对应迁移前的界面。

## v0.2.4 首次使用

2026-12-23 在 Apple Silicon 的 macOS 15.7.2 上完成本机回归。独立 CLI 203 项、含 GUI 231 项，Rosetta 下含 GUI 231 项通过。两套本机构建和 Windows x64 GNU 交叉目标的含 GUI 构建均通过严格 Clippy。单测包含两块 USB、相同型号、容量冲突、缺失统计、读卡器、虚拟设备、重复路径、Windows CHS 容量取整、无数据库首屏、离线隔离和 macOS 符号链接定位。

本机解包并核对 ZIP 与 PKG，三个程序均为 arm64 和 x86_64 双架构。安装本地构建后，在 PATH 不包含 Homebrew 的条件下通过原有 CLI 符号链接执行 `doctor` 和 `devices`。两个架构均使用应用包内的 smartctl 7.5。空目录未创建，已有数据库的 SHA-256 保持不变。

| 系统物理盘 | 清单与实测结果 |
| --- | --- |
| 内置 Apple SSD，251 GB | 与 smartctl 的 IOService 路径归为一行，读到 SMART 和温度 |
| Realtek RTL9210CN NVME，2 TB，USB | 可见，读到驱动读写量与错误计数，当前接口未读到 SMART |
| NVME USB 3.2，500 GB，USB | 可见，读到驱动读写量与错误计数，当前接口未读到 SMART |

从 I/O Registry 沿整盘节点核对两块设备均使用 Apple UAS 驱动。2 TB 的 USB ID `0bda:9210` 对应 Realtek RTL9210，500 GB 的 `152d:0583` 对应 JMicron JMS583。使用随包 smartctl 7.5，分别指定 `-d sntrealtek` 和 `-d sntjmicron` 做只读识别，都在建立 SCSI 设备对象时失败。该版本 Darwin 后端未实现 `get_scsi_device`，从这些结果无法判断硬盘盒自身是否支持透传。[CrystalDiskInfo](https://github.com/hiyohiyo/CrystalDiskInfo/blob/master/AtaSmart.cpp) 在 Windows 经 SCSI 透传使用对应的桥接指令。

未卸载磁盘或接管 USB。没有将驱动累计值折算成健康指标。macOS 方案参考 [QDisk 的 IOKit 实现](https://github.com/SoraStr/QDisk)和[针对 RTL9210 的独占采集说明](https://github.com/RazeBerry/rtl9210-health-monitor)。Windows 的容量边界见 [Win32_DiskDrive](https://learn.microsoft.com/en-us/windows/win32/cimwin32prov/win32-diskdrive)。

还需在 Windows 真机核对无 smartmontools 的新系统、普通账户和管理员的 USB / SATA / NVMe 读取、受限 PowerShell、热插拔与升级卸载。Apple 的真实 Developer ID 签名、公证及浏览器下载后的 Gatekeeper 验证待配置凭据。原生 Intel Mac、其他桥接器和 Linux 桌面硬件仍需实机复核。下列旧版本测试的隔离范围仅针对当时的验证。

## v0.2.3 验证记录

2026-12-23。对照[开发计划](PLAN.md)和[需求与验收清单](../DiskDelta-Requirements.md)，按 P0、P1、P2 复验 S01–S14，并重跑已有回归。基线为 `8980019`，原问题和测量方法见 [v0.2.2 复核记录](REVIEW-v0.2.2.md)，上一版的完整数据见 [v0.2.2 验证记录](VALIDATION-v0.2.2.md)。

测试只用临时数据目录、离线回放、模拟调度器与合成日志。没有访问真实硬盘 SMART、宿主机系统日志或用户数据库，没有安装系统任务或投递真实通知。新快照使用判断规则 v6，数据库仍为版本 8。

## 构建与测试

含 GUI 的数字包含共享测试，不能与独立 CLI 相加。条件编译和不同平台的测试集合有差异。

| 环境 | 独立 CLI | 含 GUI | 验证范围 |
| --- | ---: | ---: | --- |
| macOS Apple Silicon | 190 通过 | 217 通过 | 格式、两种构建的严格 Clippy 与 Release 构建通过。另以 Release 运行 27 项窗口单测和 17 项查询回归。应用包 plist 有效，两个程序版本均为 0.2.3。默认 CLI 依赖树中无 egui、eframe 或 winit。 |
| macOS x86_64，Rosetta | 190 通过 | 217 通过 | Release CLI、GUI 和窗口示例编译通过。未使用原生 Intel Mac。 |
| Linux ARM64，Debian Bookworm 容器 | 191 通过 | 218 通过 | 普通用户、Rust 1.97.1、离线依赖。两种 Release 构建和窗口回归通过。镜像未安装 Clippy。 |
| Windows x86_64 GNU 交叉构建 | 测试编译、链接通过 | 测试编译、链接通过 | 两种构建的严格 Clippy 与 Release 构建通过，窗口示例编译通过。未执行 Windows 程序。 |

四次[离线窗口回归](../scripts/desktop-smoke.rs)在 macOS 原生和 Rosetta、Linux Xvfb 21.1.7 和 Weston 10.0.1 下均读到 3 份快照，确认中文可显示，完成 1120 × 760 绘制，正常退出后回放库字节不变。Weston 提示缺少三个拖放光标，绘制检查通过。

用 macOS 本地应用包内的 CLI 在含中文和空格的路径回放三份标准示例。介质错误 0、3、5，速率为每小时 0.5 次和 2 次，提示增长加快。第 2、3 份快照差值 +2，原始 JSON 可解析。两次超时归入同一盘，一次控制器重置留在主机，共 2 条模拟通知。3 份快照均为 v6，数据库完整性和外键检查通过。

## 逐项验收

| 编号 | 回归输入与验证结果 |
| --- | --- |
| [S01](../tests/replay.rs) | 同盘介质错误 0、多次缺失、27 会提示上升风险，不推断新增量或速率，不增加稳定次数。单位变化和重置会阻断旧基线。无身份超时留在待确认区，两侧均确认同盘同路径时，[趋势与对比](../tests/query.rs)标记缺口。 |
| [S02](../src/smart.rs) | 两路 NVMe 警告值互换测试覆盖非法值、零和合法非零。非法值使样本部分可读，保留原始信息和有效位。未明确解除前不重置警告冷却，连续完整复核通过后才退出观察。 |
| [S03](../tests/event_timing.rs) | 与路径证据冲突的序列号不抢先归盘。提前、同轮和补读两条超时的归属、观察和通知一致。单独的可靠序列号仍可匹配。 |
| [S04](../tests/event_timing.rs) | 时钟从 300 回到 150 后，220 的断开不能撤销回拨前的两条超时。其他时间段的可靠断开仍能更正。原判定和独立 SMART 观察保留。 |
| [S05](../tests/event_timing.rs) | 回拨后才读到的 230、250 秒事件与游标一并保留，记录原时间和发现运行。重放不重复写入。无依据的未来时间记缺口，后续页可继续处理。 |
| [S06](../src/events/linux.rs) | 保持原锚点和截止时间，完整小页可推进。测试覆盖重复边界、轮转、权限诊断及最小页仍超限时的明确错误。合成日志与子进程结果见下文。 |
| [S07](../tests/replay.rs) | NVMe、SNT 和 ATA 的权限拒绝优先于退出码 3，保留首次提醒和重试，其他盘继续。实际请求待机探测且没有冲突诊断时可静默跳过。[窗口回执](../src/desktop/tests.rs)同时覆盖明确待机和权限失败。 |
| [S08](../tests/query.rs) | 0、27、0 的正序对比在全部和仅异常视图均给出 +0 与重置说明。仅变化按端点筛选，反向不推断趋势。背景计数不会因此被标为健康异常。 |
| [S09](../tests/event_timing.rs) | 重试限制 3660 与策略到期 1980 冲突时，调度、CLI 和 GUI 均采用 3660。撤销 I/O 后按原触发方式恢复截止，21604 秒的定时采集能在 43200 秒再次执行。 |
| [S10](../src/schedule.rs) | 三平台模拟器区分未安装、目标匹配、不匹配及无法核实。验证变更命令成功但实际未生效、冲突、部分失败和恢复。macOS 配置文件正确而已加载参数过期时明确拒绝重复安装。未知来源的任务不自动改写。 |
| [S11](../tests/query.rs) | 同型号和序列号、不同 WWN 的两盘换路径后，健康与访问通知仍带各自的盘 ID。事件及其更正使用同一 ID。未确认设备保留路径和状态。[长消息](../src/notify.rs)保留开头的 ID 与末尾建议。 |
| [S12](../tests/boot_overlap.rs) | SQLite 排他锁下启动手动和开机两个进程。手动已提交 A@120 时，开机仅补 B@121。手动回滚时，开机检查 A、B。覆盖旧手动、仅补发持锁、显式手动、不同启动和异常锁文件。macOS 三项进程测试另连续通过 10 轮。 |
| [S13](../tests/ata_watch.rs) | 仅介质错误上升，背景温度 42 °C 不再提供，连续三次完整稳定后恢复常规。曾触发的温度和对应阈值、健康状态、ATA 故障字段或 NVMe 警告值缺失时保持保守。纯 I/O 观察仍要求日志覆盖。 |
| [S14](../src/desktop/tests.rs) | 用内存标记检查窗口后台翻页、返回和开关原始输出确实复用同一成功结果。换目录、盘、任一端点、筛选和刷新后重新计算，错误不进入缓存。自动选择的快照在同一浏览范围内保持不变。 |

### 合成日志与分页

- 向实际子进程输出捕获器提供 4,096 行共 8,735,718 字节的模拟页。两次独立请求都在第二次调用读完前 2,048 行，得到 2 条 I/O 事件，游标为 `cursor2047`。截断结果中的游标不会被使用。读取和缩页共用 15 秒预算，另保留原有的零行权限检查。
- Debian Bookworm ARM64 容器中，普通用户用 6 条合成内核记录和独立临时目录验证 journalctl 252.39 的[分页参数](https://man7.org/linux/man-pages/man1/journalctl.1.html)。用 `--lines=+2`、截止时间、项目的字段筛选和内核过滤，从第 2 条开始逐页用最后一条游标续读，得到 [2,3]、[3,4]、[4,5]、[5,6]、[6]。包含锚点，去重后没有跳过中间记录。未启动日志服务，未验证真实轮转、权限和其他 systemd 版本。

## 长区间对比资源

macOS Apple Silicon 上以 Release 优化编译临时入口，调用[桌面后台加载](../src/app/data.rs)。从第一份示例扩增同盘有效快照，间隔 1,800 秒，原始输出保持示例大小。选第 1 至第 N 条，预热首页后加载第二页 5 次取中位数。全量列强制重新计算，复用列沿用相同选择，原始输出列交替打开与关闭。每个规模单独运行，用 `wait4` 读取该进程包含全部测量的峰值 RSS。

| 快照数 | 重新计算 | 复用翻页 | 开关原始输出 | 峰值 RSS | 加载后写锁最长耗时 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 1.35 ms | 0.27 ms | 0.24 ms | 6.70 MiB | 8.33 µs |
| 10,000 | 11.10 ms | 0.25 ms | 0.25 ms | 13.64 MiB | 11.50 µs |
| 50,000 | 54.51 ms | 0.27 ms | 0.25 ms | 13.86 MiB | 18.29 µs |

每次加载返回后用另一连接将 SQLite 等待时间置零，执行 `BEGIN EXCLUSIVE` 和 `ROLLBACK`，每个规模 20 次均成功。写锁列为两条语句的最大总耗时。只复用当前选择的一个成功结果，旧页与原始文本在下次读取前释放。首次长区间对比和主动刷新仍需扫描区间。这里不含整窗绘制、输入延迟或真实采集，不能据此推断整窗常驻内存或空闲 CPU。此前整窗数据见 [v0.2.1](VALIDATION-v0.2.1.md#首轮系统字体下的资源复测)。

另以 Release 串行运行[查询回归](../tests/query.rs)。1 万条快照总览和首页 0.32 ms，末页 1.54 ms。256 块盘、1 万个历史盘位的总览耗时 1.56 ms。这些数据是本机测量值，未用作测试限时。

## 升级和恢复边界

- 从 v0.2.2 升级不改变库结构，不重算旧判断或改写已入队消息。旧观察已记录的字段及单位继续生效。旧版没有记录的超时断点不能直接从历史趋势补出。较早版本的升级和恢复边界见[前版记录](VALIDATION-v0.2.2.md#升级和恢复边界)。
- 仅在证据充分时匹配设备。相同型号、序列号、容量且无其他可靠硬件标识时仍可能无法分辨不同盘。已保存的回拨区间允许保留可解释的时间，不能还原缺失的硬件证据。
- 开机合并手动检查依赖进程锁、修改时间变化、已提交的运行编号和采集时间。只更新已有锁机制使用的空白普通文件的时间，不写入文件内容。无法确认标记时保留独立开机检查，低精度时间戳、时间回拨或写入受限时可能多检查一次。
- 计划变更复核失败会尝试恢复，故障、断电、外部并发变更或恢复命令失败可能仍需人工核实。已执行的任务无法撤回。

## 实机待验

| 范围 | 待验证事项 |
| --- | --- |
| Windows | MSVC 原生构建、测试和运行，系统字体、混合 DPI、中文路径、键盘与辅助技术，SYSTEM 开机、登录补发、System 日志、WTS、任务 XML 备份恢复和超时进程清理。 |
| macOS | 原生 Intel 设备、跨屏缩放、辅助技术、未登录 LaunchDaemon、睡眠补跑、长时间 Unified Log 追赶、通知权限及 launchctl 实际注册输出和失败恢复。 |
| Linux | 实体 X11 与 Wayland、完整 GNOME/KDE 会话与 KDE 6 字体、硬件渲染和输入法、真实 systemd 定时和恢复、journald 轮转及权限、NVMe 多命名空间与桌面投递。 |
| 共通 | 专用验证机上的 SATA HDD、SATA SSD、NVMe、USB 桥接、SCT 能力和温度限制、待机与不唤醒行为。实机升级后的原任务路径与权限、计划并发、低精度时间戳文件系统上的手动与开机重叠、关窗时检查完成、离线补发和卸载保留历史。 |

### 专用验证机操作顺序

1. 记录系统版本、CPU 架构、工具链和显示配置。用中文和空格路径生成[隔离回放库](../README.md#离线回放)。核对 G1–G6 的键盘导航、跨屏缩放、长列表与中文回退。原生 Windows 先运行下方进程测试，确认不遗留辅助进程或文件锁。
2. 在没有其他 DiskDelta 任务的专用机上记录已有任务清单。按 [安装说明](../README.md#安装与检查)重复安装，核对系统记录中的 CLI 路径和数据目录。比对开机未登录、登录、跨多个周期休眠恢复和手动检查重叠时的运行编号、快照与待投递数。核对等锁时已确认的手动采集是否仅补查其余盘，未排队时开机检查应独立执行。恢复后至多补一次。关窗后确认 GUI 退出、单次检查正常结束、计划仍然有效。
3. 用只读采集核对各类硬件的身份、待机行为和温度阈值。比对系统已有的日志与事件时间线，核对轮转或权限不足时的缺口、迟到事件归属和通知去重。记录未能触发的场景，不通过制造硬盘故障验证。
4. 在隔离任务上验证取消、权限拒绝和部分失败后的恢复。卸载后比对其他任务、配置和历史。记录实际触发时间、异常、退出状态及复验结论，区分原生实测、交叉构建与模拟。

## 复验命令

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
cargo test --locked --features app --lib
cargo clippy --locked --all-targets --features gui-tests -- -D warnings
cargo test --locked --features gui-tests
cargo build --locked --release --features gui --bins
cargo test --locked --release --features gui-tests --bin diskdelta-gui
cargo test --locked --release --test query -- --nocapture --test-threads=1
cargo test --locked --target x86_64-apple-darwin
cargo test --locked --features gui-tests --target x86_64-apple-darwin
cargo test --locked --no-run --target x86_64-pc-windows-gnu
cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo build --locked --release --target x86_64-pc-windows-gnu
cargo test --locked --features gui-tests --no-run --target x86_64-pc-windows-gnu
cargo clippy --locked --features gui-tests --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo build --locked --features gui --release --bins --example desktop-smoke --target x86_64-apple-darwin --target x86_64-pc-windows-gnu
sh scripts/package-macos.sh
```

交叉命令需要对应 Rust 目标和 C 工具链。macOS 打包需在本机进行。桌面复验可按 [README 离线回放步骤](../README.md#离线回放)使用独立目录。

有桌面和中文字体的机器可运行 `cargo run --locked --release --features gui --example desktop-smoke`。Windows 原生环境可用 `cargo test --locked --lib process::windows::tests` 单独复验超时及作业分配失败。

Linux 在安装 [CI 所列依赖](../.github/workflows/ci.yml)后使用以下命令。脚本只启动临时 Xvfb 和 Weston，会在退出时清理，不接入已有显示会话。

```sh
cargo build --locked --release --features gui --example desktop-smoke
sh scripts/smoke-linux.sh
```
