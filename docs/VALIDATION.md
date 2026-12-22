# DiskDelta v0.2.1 验证记录

2026-12-22。本轮从 `ff194c3` 开始，检测、调度和 GUI 修复至 `7db7b16`，发布版本 0.2.1，数据库版本 7，判断规则 v4。对应[需求与验收清单](../DiskDelta-Requirements.md)和[修复计划](PLAN.md)。[v0.2 原始记录](VALIDATION-v0.2.md)和 [v0.1 记录](VALIDATION-v0.1.md)分别保留。

本轮使用独立临时库、合成输入、模拟 smartctl 和调度器。没有访问真实硬盘 SMART、修改宿主机启动任务、升级用户数据库或发送桌面通知。GUI 性能验证仅打开离线库。

## 回归结果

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

## 运行和构建覆盖

| 平台 | 本轮结果 |
| --- | --- |
| macOS Apple Silicon | 独立 CLI 125 项，含 GUI 141 项，全部通过。格式检查、两种构建的 Clippy 严格检查及 Release 构建通过。独立 CLI 依赖树未引入 egui、eframe 或 winit。生成本地 DiskDelta.app 并通过 plist 校验，两个程序均报告 0.2.1。 |
| macOS x86_64 | Release 交叉构建通过，Rosetta 下运行含 GUI 的 141 项测试通过。 |
| Windows x86_64 GNU | Release CLI、GUI 交叉构建、测试二进制编译和全目标 Clippy 通过。没有运行 Windows 测试。 |
| Linux ARM64 | Debian Bookworm 容器内，最终独立 CLI 126 项、含 GUI 142 项通过。另以非 root 用户复验读取拒权。独立和含 GUI 的 Release 均已构建。使用解包的 systemd-analyze 252.39 验证两个 service 和两个 timer 的语法，未启动服务。Xvfb 离线窗口验证见下文。 |

用 macOS 应用包内的 CLI 依次回放三个示例，得到三条 v4 快照、同盘两次超时、一次未归盘重置和两条模拟通知。历史显示增长加快，原始输出可直接解析为 JSON。SQLite 版本为 7，`integrity_check` 返回 ok，`foreign_key_check` 无结果。

## 系统字体下的资源复测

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
| Linux | 实体 X11 与 Wayland、GNOME/KDE 字体、真实 systemd 定时和恢复、journald 轮转及权限、NVMe 多命名空间与桌面投递。 |
| 共通 | 专用验证机上的 SATA HDD、SATA SSD、NVMe、USB 桥接、SCT 能力和温度限制、待机与不唤醒行为。实机升级后的原任务路径与权限、计划并发、关窗时检查完成、离线补发和卸载保留历史。远程 CI 未在本轮触发。 |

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
