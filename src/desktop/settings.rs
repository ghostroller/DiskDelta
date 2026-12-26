use super::{Ui, style::*};
use diskdelta::app::{Command, Level, Settings, Task as Operation};
use nsh_core::prelude::*;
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

pub(super) fn settings(ui: Ui, data: Settings, offline: bool, dir: PathBuf) -> View {
    let command = |task: Operation| ui.action(task.label(), Command::Run(task), data.available);
    let mut schedule = card()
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
        .child(field("数据目录", dir.display().to_string()))
        .child(data.cli.map(|p| field("配套 CLI", p)));
    if !offline {
        schedule = schedule
            .child(divider())
            .child(
                line()
                    .child(command(Operation::Status))
                    .child(ui.primary("安装计划", Command::Run(Operation::Install), data.available))
                    .child(spacer())
                    .child(
                        command(Operation::Uninstall)
                            .hover(|v| v.bg(DANGER_BG).border_color(DANGER)),
                    ),
            )
            .child(muted(data.permission));
    }
    let config = card().child(title("检查设置"));
    let mut config = match data.values {
        Ok(values) => config.child(intervals(values)),
        Err(message) => config.child(
            col()
                .test_id("config-error")
                .rounded(px(8.))
                .bg(DANGER_BG)
                .p(px(12.))
                .child(danger("检查配置无法载入").font_weight(FontWeight::SEMIBOLD))
                .child(body(message).text_color(DANGER).selectable(true)),
        ),
    };
    if let Some((path, timeout)) = data.collector {
        config = config
            .child(field("smartctl", path))
            .child(field("读取超时", timeout));
    }
    let mut page = col().gap(px(16.)).child(schedule).child(config.child(muted(
        "设置来自所选目录的 config.toml。修改后点“刷新”重新载入。",
    )));
    if !offline {
        let mut diagnostics = card().child(
            line()
                .child(title("依赖与通知"))
                .child(spacer())
                .when_some(data.queue.as_ref().ok(), |v, count| {
                    v.child(tag(format!("待投递通知 {count} 条"), data.queue_level))
                }),
        );
        if let Err(e) = data.queue {
            diagnostics =
                diagnostics.child(body(e).text_color(tone(data.queue_level)).selectable(true));
        }
        page = page.child(diagnostics.child(
            line().child(command(Operation::Doctor)).child(ui.action(
                "补发通知",
                Command::Run(Operation::Flush),
                data.can_flush,
            )),
        ));
    } else if let Err(e) = data.queue {
        page = page.child(body(e).text_color(tone(data.queue_level)).selectable(true));
    }
    page
}
