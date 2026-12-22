# v0.1 命令行版本验证记录

复审日期为 2026-12-22。对应 DiskDelta 0.1.0，判断规则 v2，数据库版本 5。复审基线为 `55a9cdd`，修订后的程序为 `e6c0c3e`。验证期间没有安装、启动或卸载宿主机上的任何系统计划，没有发出真实测试通知。

## 逐项复审

本次复审覆盖[需求清单](../DiskDelta-Requirements.md)中的采集流程和 F1–F5。下表列出当时的修正及代表性回归，文档末尾单列需要实机复核的部分。后续发现的检测缺口和新增 F6 桌面界面见[下一阶段计划](PLAN.md)，不计入本次通过项。

| 检查项 | 修正与验证 |
| --- | --- |
| 采集与身份 | 枚举部分失败时继续处理可读盘，遗漏的槽位不判为掉盘。区分枚举消失与查询时未找到，后者遵守重试间隔。拒绝把权限、待机或超时返回的零星字段当作有效基线。回归包括 `partial_scan_does_not_turn_omitted_slots_into_disconnections` 和 `enumerated_but_missing_device_respects_retry_deadline`。 |
| 存储与排查 | 版本 5 记录路径身份连续区间及 I/O 观察状态。使用版本 4 的临时库升级并重复打开，验证原始快照、历史事件、待发通知与外键。配置解析失败时仍可查证据和补发通知，离线模式阻止调用实机诊断。见 `migrate_v4_retains_pending_notifications_and_verified_history` 和 `invalid_configuration_cannot_hide_stored_evidence`。 |
| F1 系统计划与投递 | 安装前检查同名冲突，修正 systemd 路径引用和 Unix 任务文件权限，限制 Linux 投递到活动本地图形会话。快速重启不能沿用重启前的定时检查。见 `periodic_conflict_is_detected_before_boot_registration`、`quick_restart_does_not_suppress_the_independent_boot_check` 和通知失败重试测试。 |
| F2 趋势与健康证据 | 保留来自不同读取命令的 NVMe 警告位，区分 ATA 原值与可解释的计数。精确比较两段速率，超出支持范围的计数保留原始值。时钟回拨仍保留当前警告，停止推断变化。见 `never_round_or_wrap_large_counters_and_keep_both_warning_sources`、`rates_compare_exactly_even_beyond_f64_integer_precision`。 |
| F3 增量日志 | 检查空日志的权限提示和失效游标，隔离损坏记录。过滤超时配置文本，保留控制器级故障。延迟日志只在盘身份和路径连续时归盘，重复序列号、断开和替换有独立回归。见 `delayed_log_batch_uses_continuous_identity_and_stops_at_replacement` 和 `ambiguous_serial_and_disconnect_do_not_reassign_events`。 |
| F4 快照差异 | 失败值按未知处理，逆序比较保留有符号差值，避免误报增长或重置。异常视图同时考虑前后两次证据。见 `rollback_and_reverse_diff_do_not_invent_growth_or_reset`、`incomplete_capture_cannot_supply_deltas_in_an_explicit_diff`。 |
| F5 频率与提醒 | 日志缺口不增加 I/O 观察期稳定次数，新增单次错误会清零稳定次数。仅事件触发观察时也按定时任务所在分钟计算复查时间。时钟回拨时相同提醒重新计时，变更的警告仍立即投递。见 `io_watch_requires_available_logs_and_a_clean_streak`、`late_timer_keeps_the_next_io_recheck_on_the_calendar_tick` 和时钟校正回放。 |
| 资源与异常退出 | 每批复用盘身份信息，避免原样回写。单个输出流超过 8 MiB 时报告失败。Unix 子进程及继承管道的后代超时后按进程组清理。实测 6 秒的继承管道用例按 1 秒超时退出，Windows 后代进程行为待实测。 |
| 交付范围 | 核对命令、三平台构建配置、依赖检查、配置样例及九项回放。保持本机只读采集和系统计划唤起，未加入权限隔离架构、跨系统历史追踪、固件预警或 GUI。 |

## 本次覆盖

| 环境 | 实际执行 | 结果与边界 |
| --- | --- | --- |
| macOS 15.7.2，Apple Silicon，Rust 1.97.0 | 原生 Debug 测试、fmt、Clippy、Release 构建、smartctl 7.5、ioreg、Unified Log 和调度状态查询 | 47 个模块测试和 26 个 CLI 集成测试全部通过。实机读取一块内置 NVMe。查询时没有匹配的真实故障日志，解析及关联使用模拟样本验证 |
| macOS x86_64 | 交叉构建 Release，在 Apple Silicon 的 Rosetta 下运行测试 | 73/73 通过。未在 Intel Mac 上测硬件 |
| Linux ARM64 | Docker 中的 Rust 1.97.1 Bookworm 镜像。只读挂载源码副本和锁定依赖，Cargo 离线测试和 Release 构建。容器内下载解包 Debian systemd 252.39 工具 | 48 个模块测试和 26 个 CLI 测试全部通过，含 `systemd-analyze verify` 校验临时生成的四个任务文件。另用真实 journalctl 读取合成日志。未挂载物理设备、宿主 journal 或桌面，未启动 systemd |
| Windows x86_64 GNU | MinGW 交叉编译 Release、Clippy、`cargo test --no-run` | 程序和两个测试可执行文件编译通过。未实际运行 Windows 二进制或 PowerShell 脚本，也没有验证 MSVC |
| GitHub Actions | 已添加 [CI 矩阵](../.github/workflows/ci.yml)，本地检查 YAML 和步骤 | 未推送或触发远端工作流。目标包括 Linux、macOS 和 Windows MSVC |

### 实机检查记录

1. 非打开式扫描返回一条 Apple NVMe IOService 路径。受限沙箱内打开失败时保留错误和未确认记录，退出码 2 不足以断言具体权限原因。在普通系统环境只读采集成功。
2. smartctl JSON 缺容量。通过 ioreg 的型号、序列号和唯一整盘节点补全后，连续两次检查落到同一盘 ID。原始 SMART 输出保持原样，能读取健康状态、介质错误、温度、寿命消耗、备用空间和使用背景。
3. 实机临时库中先后写入 v1 和 v2 判断的快照，盘 ID 一致，能跨规则版本对比读写计数。最终 `PRAGMA integrity_check` 返回 ok，`PRAGMA foreign_key_check` 无结果。测试库位于忽略的构建目录，未将真实设备信息写入仓库。
4. 早期 24 小时 Unified Log 查询曾超时，叠加进程参数的版本也曾触及输出上限。修订后通过单一内核存储谓词、短首轮区间与分段游标读取。末两组手动与定时检查都成功推进游标，每组各产生一条手动快照和零条额外定时快照。
5. 本机 Release 版在已有游标时，用 `/usr/bin/time -l` 单次测得手动检查耗时 1.59 秒，随后未到期的定时检查耗时 0.68 秒。两次 maximum resident set size 分别为 52,396,032 和 45,989,888 字节，包含系统命令执行环境的影响。这组数据只反映当前机器和当前日志量，不能代表冷启动或其他平台。命令完成即退出。
6. 两个 macOS plist 模板经 plutil 校验。只读 `schedule status` 显示两个任务均未安装和加载。模拟调度器用临时目录、内存任务集合以及命令参数检查代替真实服务管理。

### 隔离环境与资源对照

- Linux 容器内用 `systemd-journal-remote` 写入六条合成内核 I/O 错误，确认 `journalctl --cursor` 会包含游标指向的记录。Release 版依次手动检查、定时检查，六条事件各保存一次。事件都早于首次身份确认，全部留在主机时间线。模拟 smartctl 的设备读取计数为一次。
- 同一台 Apple Silicon 主机对比两版 Release。各用空临时库回放 128 块同型号、序列号不同、计数不变的模拟 NVMe，连续六次手动检查后再做六次未到期定时检查。每组去掉首次，取其余五次墙钟时间中位数，含进程启动、JSON 读取及 SQLite 写入。手动检查从 35.3 ms 降至 18.8 ms，定时检查从 14.3 ms 变为 14.1 ms。样本不包含设备、日志或通知调用，不能用于估计实际硬盘响应时间。

## 验收回放

所有 CLI 回放均使用隔离数据库和合成数据。三份[示例输入](../examples/)已用 Release 版按 [README](../README.md#离线回放) 逐次运行，核对了历史、差异、事件过滤和数据库完整性。

| 需求用例 | 结果 | 对应测试 |
| --- | --- | --- |
| 重映射 3 → 3 | 两次均展示历史存量，无新增提醒 | `no_false_growth_for_preexisting_reallocations` |
| 00:00、06:00、07:00 的错误数 0 → 3 → 5 | 输出 0.5 和 2 次/小时，判增长加快。持平、前段未增长或后段减速不判加快 | `two_intervals_with_real_durations` |
| 计数 12 → 0，插入一次失败 | 失败保留旧值，显式比较缺项为未知，重置不判修复并中断两段速率 | `rates_failure_preserves_valid_baseline_and_reset_breaks_segment` |
| 同型号交换路径后换新 | 原盘保留 ID，新盘新基线。观察盘移到原先未到期槽位也能找回 | `same_model_swaps_then_replacement_gets_fresh_baseline`、`moved_observation_disk_is_found_even_when_other_slot_is_not_due` |
| SMART 通过、同盘连续超时、控制器重置 | 两次超时独立提醒，重置留在主机，重复记录不重复提醒，日志缺口可查 | `repeated_timeout_with_passing_smart_and_unmapped_reset` |
| A 新增错误，B 正常 | 半小时后仅查 A，超时不计稳定，三次有效稳定后恢复六小时 | `only_affected_disk_is_rechecked_and_recovers_after_three` |
| 开机与定时重叠、跨多个周期 | 互斥、同盘合并，唤醒仅补一次 | `boot_independent_but_coalesces_with_timer_and_only_one_catchup`、`lock_contention_exits_without_duplicate_snapshot` |
| USB 不可读、NVMe 严重警告 | 分别报告桥接不支持和 NVMe 可靠性下降 | `usb_failure_does_not_hide_nvme_critical_warning` |
| 重复安装、运行与卸载 | 三种模拟调度器均无重复项，临时历史保留，同名非本项目文件不改动 | `three_schedulers_are_repeatable_and_preserve_history`、`leaves_unrelated_units_untouched` |

其他覆盖包括日志游标失效、缺字段、单盘归属冲突、无到期盘时的事件提醒、缓存身份核对、首次严重证据、提醒去重、告警字段缺失、通知失败后重试、真实子进程超时以及三种差异视图。

## 仍需实机验证

以下是可在专用验证机执行的检查。请勿用实际损坏数据或强制拔出正在写入的硬盘来制造错误。

- [ ] 三平台分别以系统账户安装两次，确认只注册本项目任务。冷启动后不登录，核对开机任务约两分钟时的运行编号与快照。休眠跨过多个周期后核对短时间内只补一次、没有应用常驻进程。卸载两次并再次查询历史。
- [ ] macOS 在真实 LaunchDaemon 下核对延迟、唤醒、Unified Log 权限、受隐私保护或清理的记录、外接 SATA/USB 桥接与待机行为，验证登录后通知及系统授权。另测 Intel Mac。
- [ ] Linux 在 systemd 主机验证 timer 日历、持久化补跑、journald 跨启动和轮转、udev 缓存、SATA 与 NVMe 命名空间匹配、seat0 的 X11 / Wayland 通知及无桌面降级。
- [ ] Windows 在 MSVC 构建与真实任务计划程序下验证 SYSTEM 开机、周期和登录触发，电池供电与休眠补跑，PowerShell XPath、RecordId 锚点、磁盘路径映射和 WTS 本地控制台投递。另测不同语言和驱动的事件数据。
- [ ] 在可控设备上核对 SATA HDD、SATA SSD、NVMe、USB/SAT 和不支持的桥接设备；记录是否被唤醒、异常退出码、驱动可见字段、同型号交换路径以及原位替换。不能由单个 Apple NVMe 的结果外推。
- [ ] 对自然出现的真实存储错误比对平台日志原文、发生时间及本机盘 ID。模拟缺口和通知队列测试无法证明每种系统日志或桌面都可投递。

## 复验命令

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
# 已有对应目标与交叉 C 工具链的 macOS 主机
cargo test --locked --target x86_64-apple-darwin
cargo test --locked --no-run --target x86_64-pc-windows-gnu
cargo build --release --locked --target x86_64-pc-windows-gnu
```
