# DiskDelta v0.2 验证记录

2026-12-22，代码 `78fcbf0`，本地打包脚本 `a86d9fd`。数据库版本 6，判断规则 v3。对应[需求与验收清单](../DiskDelta-Requirements.md)和[开发计划](PLAN.md)。[v0.1 验证记录](VALIDATION-v0.1.md)单独保留。

本轮使用临时库、示例回放、模拟调度器和通知接收端。没有在宿主机注册、修改或移除系统任务，没有发送真实测试通知。v0.1 的硬件读数不计入本版验收。

## 系统字体调整后的复验

以下结果对应 v0.2 首轮验收后的[系统字体调整](../src/desktop/fonts/)。后文的性能基线保留首轮测量值。

- macOS Apple Silicon 通过含 GUI 的 118 项测试、Clippy 和本地打包。Core Text 返回系统字体 SFNS 和苹方界面字体。当前系统的界面版苹方使用专有字形格式，实际绘制选用系统已安装的标准苹方简体常规和中粗字重。两个字重共享同一份只读映射。核对了[实际窗口截图](images/overview.png)，四档缩放对齐回归通过。
- macOS x86_64 Release 交叉构建通过，Rosetta 下重新运行的 12 项桌面测试全部通过。Windows GNU 通过 Release 交叉构建及 Clippy，系统消息字体、自定义字体和 DirectWrite 读取结果待实机复核。
- Linux ARM64 容器通过 12 项桌面测试和 Xvfb 回放窗口截图测试。Fontconfig 匹配到 DejaVu Sans 和 Noto Sans CJK 的简体中文字体（集合索引 2）。GNOME、KDE 的实际用户偏好与 Wayland 桌面待实机验证。
- 只在窗口启动时进行字体匹配。默认 CLI 依赖树未引入桌面字体依赖。egui 使用本地字体文件绘制，可变字体的不同字重可能映射到同一默认字重。原始输出保留等宽字体。

## 实际覆盖

| 环境 | 本轮结果 | 边界 |
| --- | --- | --- |
| macOS 15.7.2，Apple Silicon，Rust 1.97.0 | 独立 CLI 106 项，含 GUI 116 项，全部通过。两种构建的 Clippy 均以警告为错误通过。通过 fmt、Release 构建、原生窗口和包内 CLI 回放 | 检查首次使用、总览、对比、事件、设置及操作页布局。应用包的 plist 通过 plutil，包内 GUI 与 Release 二进制一致。未做分发签名或公证 |
| macOS x86_64 | 两个 Release 程序交叉构建成功，Rosetta 运行含 GUI 的 116 项测试全部通过 | 未在 Intel 设备启动图形窗口或测试硬件 |
| Linux ARM64，Debian Bookworm 容器，Rust 1.97.1 | 独立 CLI 107 项，含 GUI 117 项，全部通过。无桌面运行 CLI，构建两个 Release 程序，Xvfb 与 Mesa 软件渲染下启动、截图和退出成功 | 只读挂载源码、锁定依赖与样例。使用 systemd-analyze 252 校验临时任务，未启动 systemd 或连接宿主设备、日志和会话 |
| Windows x86_64 GNU | MinGW 交叉构建 CLI 与 GUI Release，通过含 GUI 的 Clippy，`cargo test --no-run` 生成 8 个测试程序 | 未运行 Windows 二进制、PowerShell、MSVC 和真实桌面 |
| [GitHub Actions](../.github/workflows/ci.yml) | 三平台均先检查独立 CLI，再检查含 GUI 的构建、测试和静态分析 | 本地未推送或触发远端 CI |

含 GUI 的数字已经包含同平台的 CLI 和核心回归。默认依赖树检查没有 eframe、egui 或 AccessKit。GUI 选择 eframe/egui 的 OpenGL 后端，复用 Rust 库、系统字体和事件循环，仅在请求实机操作时启动配套 CLI。

## 回归与验收

[原九项核心验收](VALIDATION-v0.1.md#验收回放)均在本版重新执行。覆盖历史存量、两段速率、回落和失败、同型号换盘、主机与单盘事件、分盘复查、开机互斥与补跑、USB 失败与 NVMe 警告、模拟计划重复安装与卸载。

| 项目 | 验证内容 |
| --- | --- |
| A1、A3 | [迟到事件](../tests/event_timing.rs)覆盖相隔 20 秒的异常在 25 小时后出现、乱序分页、重复读取与发生时间。迟到断开撤销不可靠的路径归属，保留原判断和更正依据，独立的 SMART 或序列号证据继续有效。macOS 时间游标按小时分段，超出范围报告缺口。 |
| A2、A5、A6 | [ATA 与阈值](../tests/ata_watch.rs)验证连续缺失无法解除厂商警告、旧库升级保留证据、SATA SSD 标准化寿命与备用空间、温度下限、变化方向、建议和待确认设备按期复查。 |
| A4 | [Linux 事件模块](../src/events/linux.rs)用模拟 sysfs 和设备身份验证唯一映射，多解、换盘和缺证据均不强行归盘。 |
| A7、B2 | [共享查询](../tests/query.rs)验证无效 JSON、非零退出、超时、8 MiB 截断与原始证据。路径恢复后仍可查询待确认记录。只读操作覆盖无库、旧库、库忙、权限、配置损坏和释放读锁后的写入。 |
| G1、G3 | [窗口回归](../src/desktop/tests.rs)驱动真实控件检查 840 和 1120 点宽度、Tab 与 Enter、空目录不写入、离线库字节不变。100%、125%、150%、200% 模拟缩放下，四个导航矢量图标与实际绘制的字形中心垂直偏差不超过一个物理像素。另检查身份不全的严重警告。 |
| G2 | [命令协议](../tests/desktop_cli.rs)检查锁冲突、重复提交、版本不符、部分和整体失败、无新增运行记录及旧读数时间。真实窗口的独立进程实验见下文。 |
| G3–G5 | 用包内 CLI 顺序回放三份[示例](../examples/)，与[总览截图](images/overview.png)及窗口测试对照。0、3、5 对应 0.5 和 2 次/小时，增长加快。同盘超时两条，未归盘重置一条，模拟通知两条。三种差异、跨盘拒绝、缺失、计数器重置、时间倒退及单位变化有回归。数据库完整性检查为 ok，外键检查无结果。 |
| G5、G6 | 日志缺口和失败扫描可追溯。离线禁用实机命令，拒绝操作后复查计划，Esc 取消安装和卸载均不启动命令。投递失败保留队列。三种模拟调度器覆盖 CLI 路径、冲突、重复安装和卸载保留历史。 |

## 首屏、翻页与空闲资源

使用临时 Release 测量副本，在入口、查询、渲染和退出处计数。首屏取进入 main 至已加载总览且至少完成三次绘制后的时间，包含初始化，未测显示器实际呈现延迟。小库为示例的 3 条快照，大库将第三条按分钟复制至 10,000 条。总览最多读取 120 条趋势样本。翻页计时为打开只读连接并加载历史页、默认比较和总览的总耗时，取 7 次中位数，未包含绘制。计时器和自动截图均未编入发布程序。


| 隔离 X11 桌面 | 首屏 | 历史首页 | 历史末页 | 3 秒、63 秒 RSS | 空闲 60 秒用户态与内核态 CPU 增量 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 3 条快照 | 76.5 ms | 0.78 ms | 同首页 | 122,980 → 124,132 KiB | 1、0 个时钟节拍 |
| 10,000 条快照 | 91.6 ms | 1.17 ms | 42.23 ms | 123,656 → 123,656 KiB | 0、0 个时钟节拍 |

- 同一个 Linux ARM64 容器依次打开两个离线库。Xvfb 使用 1440 × 1000 虚拟屏幕和软件 OpenGL。RSS 与 CPU 来自 GUI 进程的 `/proc`，不含 X 服务器和容器本身。末页从偏移 9,975 开始，数据目录通过只读挂载提供。
- 两个窗口从启动到第 65 秒的测量唤醒均仅加载总览一次。首屏布局稳定后未持续重绘，空闲段无新增页面查询、SMART 调用或补发。翻页计时在空闲采样结束后进行。两个进程均正常退出。
- macOS 原生窗口的小库与大库首屏分别为 161 和 179 ms。大库窗口随后发生用户交互，包括进入快照对比再返回总览，故未将该段用作空闲数据。独立的 macOS Debug 查询回归使用 10,000 条较小记录，单次只读打开、总览和 25 条首页共 0.71 ms，末页 4.61 ms。此处不含 GUI 比较和绘制，不能与容器数字直接对比。
- 关窗实验使用真实 macOS 窗口和临时配套命令。收到 `desktop 0.2.0 check` 和带空格的中文路径后，子进程先写启动标记，延迟两秒再用 Release CLI 回放一份样本。窗口先退出，之后读到完成标记和一条快照，仅生成回放库。真实系统任务仍需另验。
- 单次测量会受到磁盘缓存、系统字体、图形驱动、设备负载和挂载方式影响，不能作为其他环境的性能承诺。

## 实机待验

| 范围 | 尚需实际验证 |
| --- | --- |
| Windows | MSVC 原生构建和运行、混合 DPI、中文与空格路径、键盘与辅助技术、任务计划程序 SYSTEM 开机和登录补发、System 日志、WTS 投递、超时后代进程清理。 |
| macOS | Intel 原生窗口和设备、跨屏缩放与辅助技术。用管理员控制的固定路径测试升级、LaunchDaemon 未登录检查、睡眠补跑、Unified Log 长时间追赶和通知权限。 |
| Linux | 实体 X11 和 Wayland 桌面、显卡驱动和字体差异、systemd 开机及补跑、journald 轮转与权限、真实 NVMe 多命名空间和桌面投递。 |
| 共通 | 专用验证机上的 SATA HDD、SATA SSD、NVMe、USB 桥接与待机行为。检查真实升级后旧任务路径与权限、并发启动、关窗后真实单次检查完成、注销后的队列补发和卸载保留历史。 |

## 复验命令

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
cargo clippy --locked --all-targets --features gui -- -D warnings
cargo test --locked --features gui
cargo build --locked --release --features gui --bins
cargo test --locked --test query ten_thousand_snapshots -- --nocapture
# 已配置目标和交叉 C 工具链的 Apple Silicon Mac
cargo test --locked --features gui --target x86_64-apple-darwin
cargo test --locked --features gui --no-run --target x86_64-pc-windows-gnu
cargo clippy --locked --features gui --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo build --locked --features gui --release --bins --target x86_64-apple-darwin --target x86_64-pc-windows-gnu
sh scripts/package-macos.sh
```

桌面复验按 [README 的离线回放步骤](../README.md#离线回放)进行。Linux 截图冒烟使用带 `gui,eframe/__screenshot` 功能的测试构建，设置 `EFRAME_SCREENSHOT_TO` 后在 Xvfb 中打开回放库并检查非空截图。
