use super::{
    Ui,
    loading::{placeholder, region},
    style::*,
};
use diskdelta::app::{Command, FrequencyForm, Level, Loading, Task as Operation};
use nsh_core::{element::input, prelude::*};
use std::path::PathBuf;

fn field(label: &str, value: String) -> View {
    row()
        .gap(px(12.))
        .child(muted(label).w(px(86.)).flex_none())
        .child(body(value).selectable(true).flex_1().min_w(px(0.)))
}

fn intervals(values: Vec<(&'static str, String)>) -> View {
    // Keep labels with their values at both the minimum and normal widths.
    col().children(values.chunks(2).map(|pair| {
        row()
            .items_stretch()
            .children(pair.iter().map(|(name, value)| {
                col()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(5.))
                    .rounded(px(8.))
                    .bg(BACK)
                    .px(px(14.))
                    .py(px(11.))
                    .child(muted(*name))
                    .child(
                        body(value.clone())
                            .tabular_nums()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
            }))
    }))
}

pub(super) fn settings(ui: Ui, offline: bool, dir: PathBuf) -> View {
    let disabled =
        move || ui.loading.get().is_some() || !ui.settings.get().is_some_and(|data| data.available);
    let command = move |task: Operation| {
        ui.action(task.label(), Command::Run(task), true)
            .disabled(disabled)
    };
    // Keep each card mounted. Changes to task availability or the notification
    // queue must not reset a selection in an unrelated field.
    let mut schedule = card()
        .test_id("schedule-card")
        .child(
            line()
                .child(title("系统计划"))
                .child(spacer())
                .when(offline, |v| v.child(tag("离线回放 · 只读", Level::Neutral))),
        )
        .child(muted(if offline {
            "仅查看回放数据，已停用实际检查、任务管理和通知操作。"
        } else {
            "启用计划后，操作系统会在窗口关闭时继续执行定时检查。"
        }))
        .child(field("数据目录", dir.display().to_string()));
    let status = computed(move || {
        ui.settings
            .get()
            .map(|data| (data.cli.clone(), data.protection.clone()))
    });
    let mut controls = col().gap(px(12.)).child(dynamic(move || {
        let Some((cli, protection)) = status.get() else {
            return placeholder(if offline { 18. } else { 52. });
        };
        col()
            .gap(px(12.))
            .child(cli.map(|p| field("配套 CLI", p)))
            .child(protection.map(permission_status))
    }));
    if !offline {
        controls = controls.child(divider()).child(
            line()
                .child(command(Operation::Status))
                .child(
                    ui.primary("安装计划", Command::Run(Operation::Install), true)
                        .disabled(disabled),
                )
                .child(spacer())
                .child(
                    command(Operation::Uninstall).hover(|v| v.bg(DANGER_BG).border_color(DANGER)),
                ),
        );
    }
    schedule = schedule.child(region(
        ui,
        "schedule-status",
        "",
        |l| matches!(l, Loading::Page | Loading::Refresh | Loading::Schedule),
        controls,
    ));
    if !offline {
        let hint = computed(move || ui.settings.get().map(|d| d.permission));
        schedule = schedule.child(dynamic(move || {
            hint.get()
                .map_or_else(|| placeholder(18.), |s| col().child(muted(s)))
        }));
    }

    let valid = computed(move || ui.settings.get().is_some_and(|d| d.values.is_ok()));
    let config = card()
        .test_id("config-card")
        .child(
            row()
                .min_h(px(34.))
                .child(title("检查设置"))
                .child(spacer())
                .when(!offline, |v| {
                    v.child(dynamic(move || {
                        valid.get().then(|| {
                            ui.action("修改频率", Command::EditFrequency, true)
                                .disabled(disabled)
                        })
                    }))
                }),
        )
        .child(config_values(ui, offline))
        .child(muted(
            "设置来自所选目录的 config.toml。手动修改文件后，点击右上角的刷新图标重新载入。",
        ));
    let page = col().gap(px(16.)).child(schedule).child(config);
    let queue = computed(move || ui.settings.get().map(|d| (d.queue.clone(), d.queue_level)));
    let error = dynamic(move || {
        let (count, level) = queue.get()?;
        count
            .err()
            .map(|s| body(s).text_color(tone(level)).selectable(true))
    });
    if offline {
        return page.child(error);
    }
    let diagnostics = card()
        .test_id("diagnostics-card")
        .child(
            line()
                .child(title("依赖与通知"))
                .child(spacer())
                .child(region(
                    ui,
                    "diagnostics-queue",
                    "",
                    |l| matches!(l, Loading::Page | Loading::Refresh | Loading::Notifications),
                    col().child(dynamic(move || match queue.get() {
                        Some((Ok(count), level)) => {
                            Some(tag(format!("待投递通知 {count} 条"), level))
                        }
                        Some((Err(_), _)) => None,
                        None => Some(placeholder(24.).w(px(108.))),
                    })),
                )),
        )
        .child(error)
        .child(region(
            ui,
            "diagnostics-actions",
            "",
            |l| l == Loading::Diagnostics,
            line().child(command(Operation::Doctor)).child(
                ui.action("补发通知", Command::Run(Operation::Flush), true)
                    .disabled(move || {
                        disabled() || !ui.settings.get().is_some_and(|d| d.can_flush)
                    }),
            ),
        ));
    page.child(diagnostics)
}

fn permission_status(result: Result<(), String>) -> View {
    match result {
        Ok(()) => col().child(tag("系统计划权限检查通过", Level::Good)),
        Err(reason) => col()
            .test_id("permission-alert")
            .rounded(px(8.))
            .bg(DANGER_BG)
            .p(px(12.))
            .gap(px(5.))
            .child(danger("系统计划权限检查未通过").font_weight(FontWeight::SEMIBOLD))
            .child(body(reason).text_color(DANGER).selectable(true))
            .child(muted(
                "请使用正式安装位置，并由管理员保护数据目录和工具。自选目录仍可按当前权限使用。",
            )),
    }
}

fn config_values(ui: Ui, offline: bool) -> View {
    let config = computed(move || {
        ui.settings.get().map(|data| {
            (
                data.saved.clone(),
                data.values.clone(),
                data.collector.clone(),
                data.wake_minutes,
            )
        })
    });
    let values = dynamic(move || {
        let Some((saved, values, collector, wake)) = config.get() else {
            return placeholder(if offline { 200. } else { 260. });
        };
        let mut panel = col().gap(px(12.)).child(saved.map(|(level, message)| {
            col()
                .p(px(12.))
                .rounded(px(8.))
                .bg(tint(level))
                .child(body(message).text_color(tone(level)))
        }));
        panel = panel.child(match values {
            Ok(values) => intervals(values),
            Err(message) => col()
                .test_id("config-error")
                .rounded(px(8.))
                .bg(DANGER_BG)
                .p(px(12.))
                .child(danger("检查配置无法载入").font_weight(FontWeight::SEMIBOLD))
                .child(body(message).text_color(DANGER).selectable(true)),
        });
        if let Some((path, timeout)) = collector {
            panel = panel
                .child(field("smartctl", path))
                .child(field("读取超时", timeout));
        }
        if !offline && let Some(wake) = wake {
            panel = panel
                .child(field(
                    "计划唤起",
                    format!("按配置每 {wake} 分钟一次，实际间隔以系统任务为准。"),
                ))
                .child(muted(
                    "新间隔从每块盘下次采集后生效。可用“立即检查”提前计算下次到期时间。",
                ));
        }
        panel
    });
    region(
        ui,
        "config-values",
        "正在读取检查设置…",
        |l| matches!(l, Loading::Page | Loading::Refresh | Loading::Config),
        col().child(values),
    )
}

pub(super) fn editor(ui: Ui, form: FrequencyForm) -> View {
    let values = signal(form.values.clone());
    let saving = form.saving;
    let error = signal(form.error.clone());
    // Keep the draft across background updates and changes in window width.
    // Only update the local controls on keystrokes so the input retains focus.
    let changed = move || {
        error.set(None);
        ui.session
            .with(|app| app.dispatch(Command::DraftFrequency(values.get())));
    };
    let mut panel = card()
        .w(px(526.))
        .p(px(24.))
        .gap(px(16.))
        .child(title("修改检查频率"))
        .child(muted(
            "适用于当前数据目录中的所有硬盘。每项填写 1 至 10080 分钟。",
        ))
        .when(form.protected, |v| {
            v.child(muted(
                "系统数据目录受保护。保存时 Windows 将按需仅授权配套 CLI 更新这三项设置。",
            ))
        });
    for (i, (label, help, id)) in [
        ("常规检查", "正常状态下的检查间隔", "normal-minutes"),
        ("观察期", "发现异常后更频繁地复查", "watch-minutes"),
        ("失败重试", "读取失败或跳过休眠后再尝试", "retry-minutes"),
    ]
    .into_iter()
    .enumerate()
    {
        panel = panel.child(
            row()
                .gap(px(12.))
                .child(
                    col()
                        .gap(px(3.))
                        .flex_1()
                        .child(body(label).font_weight(FontWeight::SEMIBOLD))
                        .child(muted(help)),
                )
                .child(
                    input()
                        .test_id(id)
                        .label(label)
                        .value(move || values.get()[i].clone())
                        .auto_correct(false)
                        .readonly(saving)
                        .on_change(move |s: &str| {
                            values.update(|v| v[i] = s.to_owned());
                            changed();
                        })
                        .border_1()
                        .border_color(LINE)
                        .rounded(px(8.))
                        .bg(BACK)
                        .focus(|v| v.border_color(ACCENT))
                        .text_color(INK)
                        .text_size(px(16.))
                        .w(px(108.))
                        .h(px(38.))
                        .px(px(12.)),
                )
                .child(muted("分钟")),
        );
    }
    panel
        .child(dynamic(move || {
            let (level, message) = error
                .get()
                .map_or_else(|| form.hint(&values.get()), |e| (Level::Error, e));
            col().p(px(12.)).rounded(px(8.)).bg(tint(level)).child(
                scroll()
                    .max_h(px(105.))
                    .child(muted(message).text_color(tone(level))),
            )
        }))
        .child(
            row()
                .child(regular("恢复默认").disabled(saving).on_press(move || {
                    values.set(FrequencyForm::defaults());
                    changed();
                }))
                .child(spacer())
                .child(ui.action("取消", Command::Cancel, !saving))
                .child(dynamic(move || {
                    let draft = values.get();
                    let valid = FrequencyForm::parse(&draft).is_ok();
                    ui.primary(
                        if saving {
                            "保存中…"
                        } else {
                            "保存频率"
                        },
                        Command::SaveFrequency(draft),
                        valid && !saving,
                    )
                })),
        )
}
