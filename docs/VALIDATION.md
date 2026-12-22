# DiskDelta v0.2.1 验证记录

2026-12-22。本轮从 `ff194c3` 开始，检测、调度和 GUI 修复至 `7db7b16`，发布版本 0.2.1，数据库版本 7，判断规则 v4。对应[需求与验收清单](../DiskDelta-Requirements.md)和[修复计划](PLAN.md)。[v0.2 原始记录](VALIDATION-v0.2.md)和 [v0.1 记录](VALIDATION-v0.1.md)分别保留。

本轮使用独立临时库、合成输入、模拟 smartctl 和调度器。没有访问真实硬盘 SMART、修改宿主机启动任务、升级用户数据库或发送桌面通知。GUI 性能验证仅打开离线库。

## 后续验收结果

以下为 `bcafef7` 之后至 `36fc714` 的复验。含 GUI 的总数已经包含 CLI 和共享库测试。使用独立目录，三平台日志由模拟命令返回，未查询宿主机日志。

| 平台 | 独立 CLI | 含 GUI | 验证范围 |
| --- | ---: | ---: | --- |
| macOS Apple Silicon | 132 通过 | 149 通过 | 格式、两种构建的 Clippy 严格检查与 Release 通过。默认 CLI 依赖树无 egui、eframe 和 winit。应用包 plist 有效，两个程序均为 0.2.1。 |
| macOS x86_64 | 132 通过 | 149 通过 | Release 交叉构建后在 Rosetta 下执行测试和窗口回归。未使用 Intel 实机。 |
| Linux ARM64 | 133 通过 | 150 通过 | Debian Bookworm 容器离线执行。最终代码重新构建了窗口示例。容器未安装 Clippy。 |
| Windows x86_64 GNU | 仅交叉验证 | 仅交叉验证 | 两种构建均通过全目标 Clippy、测试程序链接与 Release 构建。尚未执行 Windows 测试。 |

- **实际窗口**。macOS 两种架构均运行了最新 [Release 窗口示例](../scripts/desktop-smoke.rs)。三份示例成功加载，正文和标题有中文字形，窗口返回非单色的 1120 × 760 帧，正常退出后回放库逐字节不变，未生成其他文件。示例使用独立入口，正式 GUI 无自动截图或关窗逻辑。
- **Linux 桌面**。本轮在配置读取改动前，以非 root 用户、Mesa 软件渲染，分别用 Xvfb 和无 DISPLAY 的 Weston 10.0.1 通过同一项窗口验收。Wayland 协议日志确认了窗口标题、帧提交和销毁。临时 GNOME 设置和 KDE 5 配置分别匹配 DejaVu Serif 与 DejaVu Sans Mono，中文回退到 Noto Sans CJK SC。最后一轮离线容器缺少 Xvfb、Weston，配置改动后重跑了控件测试，未重跑这两个显示服务。
- **G2、G6**。[CLI 回归](../tests/desktop_cli.rs)先复现桌面管道断开导致打印时崩溃。修复后配套命令正常退出。另在回放写入被锁住时关闭读端，解除锁后仅落库一轮、一个有效样本。[控件测试](../src/desktop/tests.rs)在后台完成和首次绘制之间修改配置，确认绘制使用原先读到的值、刷新能发现错误、换目录不会沿用旧值，无数据库时也能查看配置。
- **Windows 进程**。[原生测试](../src/process/windows.rs)覆盖两种场景。外层命令先退出，后代仍持有输出管道和独占文件，超时后应释放文件。加入作业失败时应回收暂停的命令。两项均已编译，待 MSVC 实跑。限制嵌套作业的环境可能拒绝启动，见 [Windows 说明](../README.md#windows)。
- **F3、G5**。[Linux](../src/events/linux.rs)覆盖轮转后保留首次警告、部分日志可读、权限检查失败或超时。[macOS](../src/events/macos.rs)模拟离线 72 小时及每半小时继续读取，覆盖单批超限后缩窗、重复超限和不完整结果保留游标。[Windows](../src/events/windows.rs)以 513 条记录覆盖分页边界，第 512 条缺时间时按前一条有效锚点续读，同时覆盖日志清空后编号复用。
- **数据与资源**。应用包内 CLI 回放三份示例，确认两段速率 0.5 和 2 次/小时、增长加快、同盘两次超时和主机重置。第 2 到第 3 次介质错误增加 2，原始输出可解析，库版本 7，完整性和外键检查通过。macOS Release 串行查询测试 12 项通过。256 块历史盘和 10,000 个旧路径总览 1.46 ms，单盘 10,000 份快照总览加首页 0.32 ms，末页 1.64 ms。只计合成库查询，未重测下方首轮的 60 秒空闲数据。

已在 [CI](../.github/workflows/ci.yml) 增加 Linux 两种窗口环境和 macOS 打包，本地仓库没有配置远程地址，未触发托管 CI。实际机器的下一步见[实机待验](#实机待验)。

## v0.2.1 首轮回归结果

| 项目 | 验收结果 |
| --- | --- |
| P0 · 身份与换盘 | 在原版复现两条失败用例。修复后，两块盘共用相同标识，定时唤醒只复查过热盘，不把 60 次存量算到旧盘。仅剩一块盘时仍不信任重复标识。可用独立 WWN 恢复对应盘的历史。待确认盘移除或换型号后可重新通知，隔着休眠样本也可识别变化，连续未发现不会重复刷屏。[回放](../tests/replay.rs) |
| P0 · 迟到日志 | 断开发生于第 130 秒，两次超时发生于第 210 和 225 秒。断开与超时同批或下一批读到时，均正确保留后一个区间的重复异常。覆盖跨换盘迟到、同批多盘采集上界、时钟回拨和重复回放。[事件用例](../tests/event_timing.rs) |
| P1 · 迁移 | 从 v5 或 v6 升级，重建尚在观察的 ATA 预故障字段，复核纯 I/O 与独立 SMART 证据。迟到断开导致更正后，纯 I/O 观察解除，介质增长仍维持观察。覆盖自定义正常间隔。仅用同轮快照恢复标识冲突，保留旧快照、规则及原始内容。[迁移](../src/db.rs) |
| P1 · ATA | 仅退出状态的预故障位（掩码 16）报警后，缺表、缺少阈值状态或没有预故障属性均不计稳定次数。模拟 ATA 主查询与 SCT 温度限制补读，覆盖休眠、不支持、换盘、相互矛盾的上下限、超时和输出超限。补读失败不改变主结果。[ATA 回归](../tests/ata_watch.rs) |
| P1 · 差值 | 对 12、0、15 三个样本比较首尾，三种视图保留算术差值 +3 并注明计数器重置。后两次有效样本仍能识别新增 15。[共享比较](../src/history.rs) |
| P1 · 系统计划 | 三平台模拟任务覆盖预检、拒绝、重复安装、卸载、错误目标、部分执行失败、逆序恢复及恢复失败提示。GUI 先核实真实目标再确认，执行前重新核实。离线和取消不执行变更。[调度器](../src/schedule.rs)和[桌面操作](../src/desktop/actions.rs) |
| P2 · 证据 | CLI 的 raw 保留主查询 stdout，错误诊断和退出码走 stderr。覆盖空 stdout 和长错误。GUI 原始证据标出流边界。两端共用仅变化告警过滤和日志发现时间，旧库时间未知、时钟偏差均有提示。[共享查询](../tests/query.rs) |
| P2 · 桌面 | 失败样本按时间悬停，显示真实采集状态和未知值。大计数微小变化保留整数刻度差，私有原值仅在指标和快照中查看。模拟连续刷新 100 次再切换页面，最多一个在途查询，丢弃旧结果后只读最新目标。[图表](../src/desktop/chart.rs)和[窗口测试](../src/desktop/tests.rs) |

## 首轮运行和构建覆盖

| 平台 | 本轮结果 |
| --- | --- |
| macOS Apple Silicon | 独立 CLI 125 项，含 GUI 141 项，全部通过。格式检查、两种构建的 Clippy 严格检查及 Release 构建通过。独立 CLI 依赖树未引入 egui、eframe 或 winit。生成本地 DiskDelta.app 并通过 plist 校验，两个程序均报告 0.2.1。 |
| macOS x86_64 | Release 交叉构建通过，Rosetta 下运行含 GUI 的 141 项测试通过。 |
| Windows x86_64 GNU | Release CLI、GUI 交叉构建、测试二进制编译和全目标 Clippy 通过。没有运行 Windows 测试。 |
| Linux ARM64 | Debian Bookworm 容器内，最终独立 CLI 126 项、含 GUI 142 项通过。另以非 root 用户复验读取拒权。独立和含 GUI 的 Release 均已构建。使用解包的 systemd-analyze 252.39 验证两个 service 和两个 timer 的语法，未启动服务。Xvfb 离线窗口验证见下文。 |

用 macOS 应用包内的 CLI 依次回放三个示例，得到三条 v4 快照、同盘两次超时、一次未归盘重置和两条模拟通知。历史显示增长加快，原始输出可直接解析为 JSON。SQLite 版本为 7，`integrity_check` 返回 ok，`foreign_key_check` 无结果。

## 首轮系统字体下的资源复测

使用系统字体和临时 Release 测量副本。Linux 测量副本取自本轮最后一次通知去重调整前，macOS 与 Linux 的 GUI 和查询代码均与最终版一致，最终版另外重跑全套测试。小库为三份示例，大库将第三份样本按分钟扩充至 10,000 条。首屏从进入 main 到总览就绪且至少完成三帧，包含字体初始化，不含实际屏幕呈现延迟。RSS 为 GUI 进程常驻集。两次采样相隔 60 秒，未将采样或自动关闭逻辑编入产品。

| 平台和样本数 | 首屏 | 第 3 秒和第 63 秒 RSS（KiB） | 进程累计 CPU 增量 | 总览读取 |
| --- | ---: | ---: | ---: | ---: |
| macOS · 3 | 183.5 ms | 89,440 → 72,832 | 0.35 秒 | 1 次 |
| macOS · 10,000 | 217.6 ms | 89,248 → 75,168 | 0.08 秒 | 1 次 |
| Linux Xvfb · 3 | 153.6 ms | 148,712 → 149,608 | 0 个时钟节拍 | 1 次 |
| Linux Xvfb · 10,000 | 281.5 ms | 150,004 → 150,004 | 0 个时钟节拍 | 1 次 |

- macOS 使用 ps 采样。首轮测量副本的窗口计时唤醒未按时返回，已确认没有进程残留。表中为改用独立线程触发关闭后的复测。两个窗口分别在约 65 秒退出，数据库内容不变。采样期内小库约第 40–45 秒、大库约第 50–62 秒有局部重绘，不能当作严格无交互的空闲基准。
- Linux 为 1440 × 1000 虚拟 X11 屏幕、软件 OpenGL、非 root 用户和只读数据，系统字体为 DejaVu Sans 与 Noto Sans CJK SC。两个窗口在首秒稳定至第 65 秒测量唤醒之间没有重绘、额外查询或 CLI 请求，退出后数据校验一致。时钟频率为 100 Hz。历史页面含总览、查询与默认比较，七次中位数分别为小库首页 0.44 ms、大库首页 0.31 ms 和末页 4.36 ms。
- macOS Release 共享查询回归中，256 块历史盘、16 块在场、10,000 个移除路径的总览用时 1.64 ms。单盘万条记录的只读打开、总览和首页共 0.38 ms，末页 1.77 ms。使用合成短记录，不含窗口绘制。各环境测量不能直接换算或承诺其他硬件的性能。

## 升级和恢复边界

- 先备份并暂停写入，用同版本 CLI 执行 `status` 迁移，GUI 只读打开。旧库缺少完整的设备别名和日志读取时间，仅回填有连续证据的当前路径区间。无法确认的历史事件不推测归属。历史判断和已入队消息保留原文，发现误归时另发更正。
- 曾经重复的设备标识无法单独证明身份。两块盘若没有任何可区分的硬件信息并且更换时没有观察到断开，程序无法判断换盘。仅凭旧快照不能可靠拆分已经混入的历史。
- 计划变更采用预检和失败后逆序恢复。程序被强制终止、断电、管理员并发修改或系统拒绝恢复时无法保证全部还原，也无法撤销已经执行的任务。请按命令反馈核对系统任务。

## 实机待验

| 范围 | 待验证事项 |
| --- | --- |
| Windows | MSVC 原生构建、测试和运行，系统字体、混合 DPI、中文路径、键盘与辅助技术，SYSTEM 开机、登录补发、System 日志、WTS、任务 XML 备份恢复和超时进程清理。 |
| macOS | 原生 Intel 设备、跨屏缩放、辅助技术、未登录 LaunchDaemon、睡眠补跑、长时间 Unified Log 追赶、通知权限及 launchctl 实际注册输出和失败恢复。 |
| Linux | 实体 X11 与 Wayland、完整 GNOME/KDE 会话与 KDE 6 字体、硬件渲染和输入法、真实 systemd 定时和恢复、journald 轮转及权限、NVMe 多命名空间与桌面投递。 |
| 共通 | 专用验证机上的 SATA HDD、SATA SSD、NVMe、USB 桥接、SCT 能力和温度限制、待机与不唤醒行为。实机升级后的原任务路径与权限、计划并发、关窗时检查完成、离线补发和卸载保留历史。远程 CI 未在本轮触发。 |

### 专用验证机操作顺序

1. 记录系统版本、CPU 架构、工具链和显示配置。用中文和空格路径生成[隔离回放库](../README.md#离线回放)。核对 G1–G6 的键盘导航、跨屏缩放、长列表与中文回退。原生 Windows 先运行下方进程测试，确认不遗留辅助进程或文件锁。
2. 在没有其他 DiskDelta 任务的专用机上记录已有任务清单。按 [安装说明](../README.md#安装与检查)重复安装，核对系统记录中的 CLI 路径和数据目录。比对开机未登录、登录、跨多个周期休眠恢复和手动检查重叠时的运行编号、快照与待投递数。重叠执行不能重复采集，恢复后至多补一次。关窗后确认 GUI 退出、单次检查正常结束、计划仍然有效。
3. 用只读采集核对各类硬件的身份、待机行为和温度阈值。比对系统已有的日志与事件时间线，核对轮转或权限不足时的缺口、迟到事件归属和通知去重。记录未能触发的场景，不通过制造硬盘故障验证。
4. 在隔离任务上验证取消、权限拒绝和部分失败后的恢复。卸载后比对其他任务、配置和历史。记录实际触发时间、异常、退出状态及复验结论，区分原生实测、交叉构建与模拟。

## 复验命令

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
cargo clippy --locked --all-targets --features gui -- -D warnings
cargo test --locked --features gui
cargo build --locked --release --features gui --bins
cargo test --locked --release --test query -- --nocapture --test-threads=1
cargo test --locked --features gui --target x86_64-apple-darwin
cargo test --locked --features gui --no-run --target x86_64-pc-windows-gnu
cargo clippy --locked --features gui --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo build --locked --features gui --release --bins --target x86_64-apple-darwin --target x86_64-pc-windows-gnu
sh scripts/package-macos.sh
```

交叉命令需要对应 Rust 目标和 C 工具链。macOS 打包需在本机进行。桌面复验可按 [README 离线回放步骤](../README.md#离线回放)使用独立目录。

有桌面和中文字体的机器可运行 `cargo run --locked --release --features gui --example desktop-smoke`。Windows 原生环境可用 `cargo test --locked --lib process::windows::tests` 单独复验超时及作业分配失败。

Linux 在安装 [CI 所列依赖](../.github/workflows/ci.yml)后使用以下命令。脚本只启动临时 Xvfb 和 Weston，会在退出时清理，不接入已有显示会话。

```sh
cargo build --locked --release --features gui --example desktop-smoke
sh scripts/smoke-linux.sh
```
